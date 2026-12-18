#![allow(clippy::unwrap_used)]
use super::*;
use std::{
    collections::BTreeMap,
    fs,
    net::{TcpListener, UdpSocket},
    os::unix::{fs::symlink, process::ExitStatusExt},
    process::{ExitStatus, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

struct Fixture {
    root: PathBuf,
    manager: Manager,
    events: Arc<Mutex<Vec<String>>>,
    active: Arc<AtomicBool>,
    fail_restart: Arc<AtomicBool>,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "passgo-vps-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        fs::create_dir(&root).unwrap();
        let mut manager = Manager::new(&root);
        fs::create_dir_all(manager.unit.parent().unwrap()).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let account = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(false));
        let fail_restart = Arc::new(AtomicBool::new(false));
        let (history, exists, live, failure) = (
            events.clone(),
            account.clone(),
            active.clone(),
            fail_restart.clone(),
        );
        let data = manager.data.to_string_lossy().to_string();
        manager.platform.runner = Box::new(move |command, _| {
            let program = command.get_program().to_string_lossy();
            let args: Vec<_> = command
                .get_args()
                .map(|a| a.to_string_lossy().to_string())
                .collect();
            history
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            let mut code = 0;
            let mut text = String::new();
            if program == "getent" {
                if args[0] == "passwd" && exists.load(Ordering::SeqCst) {
                    text = format!("passgo-server:x:991:991::{data}:/usr/sbin/nologin\n");
                } else {
                    code = 2;
                }
            } else if program == "useradd" {
                exists.store(true, Ordering::SeqCst);
            } else if program == "systemctl" && args[0] == "show" {
                text = format!(
                    "ActiveState={}\nSubState=dead\nMainPID=0\nFragmentPath=\nDropInPaths=\n",
                    if live.load(Ordering::SeqCst) {
                        "active"
                    } else {
                        "inactive"
                    }
                );
            } else if program == "systemctl"
                && args[0] == "restart"
                && failure.load(Ordering::SeqCst)
            {
                code = 1;
            } else if program == "systemctl" && args[0] == "stop" {
                live.store(false, Ordering::SeqCst);
            }
            Ok(Output {
                status: ExitStatus::from_raw(code << 8),
                stdout: text.into_bytes(),
                stderr: Vec::new(),
            })
        });
        Self {
            root,
            manager,
            events,
            active,
            fail_restart,
        }
    }
    fn package(&self, character: char) -> PathBuf {
        let revision = character.to_string().repeat(40);
        let package = self.root.join(&revision);
        fs::create_dir(&package).unwrap();
        fs::create_dir(package.join("vps")).unwrap();
        fs::write(package.join("passgo"), b"fixture executable").unwrap();
        fs::write(
            package.join("BUILD.json"),
            serde_json::to_vec(
                &serde_json::json!({"schema":1,"commit":revision,"arch":std::env::consts::ARCH}),
            )
            .unwrap(),
        )
        .unwrap();
        fs::write(package.join("install-vps.sh"), b"fixture installer").unwrap();
        fs::write(
            package.join("vps/launcher.sh"),
            include_bytes!("../../../../scripts/vps/launcher.sh"),
        )
        .unwrap();
        fs::write(
            package.join("vps/server.sh"),
            include_bytes!("../../../../scripts/vps/server.sh"),
        )
        .unwrap();
        fs::write(
            package.join("vps/passgo-server.service"),
            service::UNIT_BODY,
        )
        .unwrap();
        let license = package.join("licenses/third-party/toml-0.9.12+spec-1.1.0");
        fs::create_dir_all(&license).unwrap();
        fs::write(license.join("LICENSE-APACHE"), b"fixture license").unwrap();
        files::manifest(&package).unwrap();
        package
    }
    fn profile(&self) -> PathBuf {
        let id = "f".repeat(32);
        let path = self.manager.config.join("profiles").join(&id);
        fs::create_dir(&path).unwrap();
        crate::tools::certificate(&path, vec!["localhost".into()]).unwrap();
        crate::tools::keygen(&path).unwrap();
        let config = format!(
            "listen=['127.0.0.1:24443']\ncertificate='server.pem'\nprivate_key='server-key.pem'\n{}",
            files::text(&path.join("device.toml"), 4096).unwrap()
        );
        fs::write(path.join("server.toml"), config).unwrap();
        files::manifest(&path).unwrap();
        files::atomic(&self.manager.config.join("current"), id.as_bytes(), 0o640).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn reject_checksum_tampering_traversal_duplicate_and_symlink() {
    let fixture = Fixture::new();
    let package = fixture.package('a');
    files::verify(&package).unwrap();
    assert_eq!(
        Manager::verify_package(&package).unwrap().revision,
        "a".repeat(40)
    );
    assert!(fixture.events.lock().unwrap().is_empty());
    fs::write(package.join("extra"), b"extra").unwrap();
    assert!(files::verify(&package).is_err());
    fs::remove_file(package.join("extra")).unwrap();
    for name in [
        "../outside",
        "/absolute",
        "a/./b",
        "a//b",
        "passgo\nmalicious",
    ] {
        fs::write(
            package.join("SHA256SUMS"),
            format!("{}  {name}\n", "0".repeat(64)),
        )
        .unwrap();
        assert!(files::verify(&package).is_err());
    }
    fs::write(
        package.join("SHA256SUMS"),
        format!("{0}  passgo\n{0}  passgo\n", "0".repeat(64)),
    )
    .unwrap();
    assert!(files::verify(&package).is_err());
    files::manifest(&package).unwrap();
    symlink(package.join("passgo"), package.join("link")).unwrap();
    assert!(files::verify(&package).is_err());
}
#[test]
fn atomic_permissions_survive_private_umask() {
    use std::os::unix::fs::PermissionsExt;
    const CHILD: &str = "PASSGO_ADMIN_UMASK_CHILD";
    if std::env::var_os(CHILD).is_none() {
        // umask is process-global. Isolate it from the parallel test runner.
        let status = Command::new("/bin/sh")
            .args(["-c", "umask 077; exec \"$1\" --exact server_admin::tests::atomic_permissions_survive_private_umask --nocapture", "passgo-umask-test"])
            .arg(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let fixture = Fixture::new();
    for mode in [0o755, 0o644, 0o640, 0o600] {
        let file = fixture.root.join(format!("mode-{mode:o}"));
        for content in [b"first".as_slice(), b"replacement".as_slice()] {
            files::atomic(&file, content, mode).unwrap();
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                mode
            );
            assert_eq!(files::read(&file, 64).unwrap(), content);
        }
    }
    fixture.manager.install(&fixture.package('a')).unwrap();
    for path in [
        fixture.manager.shortcut.clone(),
        fixture.manager.base.join("server"),
    ] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
#[test]
fn install_does_not_start_unconfigured_server_and_keeps_only_two_releases() {
    let fixture = Fixture::new();
    for id in ['a', 'b', 'c'] {
        fixture.manager.install(&fixture.package(id)).unwrap();
    }
    assert_eq!(
        files::pointer(&fixture.manager.base.join("current")).unwrap(),
        Some("c".repeat(40))
    );
    assert!(
        !fixture
            .manager
            .base
            .join("releases")
            .join("a".repeat(40))
            .exists()
    );
    assert!(
        fixture
            .manager
            .base
            .join("releases")
            .join("b".repeat(40))
            .exists()
    );
    assert!(
        !fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.contains("restart"))
    );
}
#[test]
fn preserve_foreign_shortcut_and_systemd_overrides() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.manager.shortcut.parent().unwrap()).unwrap();
    fs::write(&fixture.manager.shortcut, b"existing pager").unwrap();
    assert!(fixture.manager.install(&fixture.package('a')).is_err());
    assert_eq!(
        fs::read(&fixture.manager.shortcut).unwrap(),
        b"existing pager"
    );
    let mut state = BTreeMap::new();
    state.insert(
        "FragmentPath".into(),
        "/lib/systemd/system/passgo-server.service".into(),
    );
    assert!(service::ownership(&fixture.manager.unit, true, &state).is_err());
    state.insert(
        "FragmentPath".into(),
        fixture.manager.unit.to_string_lossy().to_string(),
    );
    state.insert("DropInPaths".into(), "/override.conf".into());
    assert!(service::ownership(&fixture.manager.unit, true, &state).is_err());
}
#[test]
fn failed_upgrade_restores_pointer_and_reports_failed_recovery() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    fixture.profile();
    fixture.active.store(true, Ordering::SeqCst);
    fixture.fail_restart.store(true, Ordering::SeqCst);
    let result = fixture
        .manager
        .install(&fixture.package('b'))
        .unwrap_err()
        .to_string();
    assert!(result.contains("UNKNOWN"));
    assert_eq!(
        files::pointer(&fixture.manager.base.join("current")).unwrap(),
        Some("a".repeat(40))
    );
    assert_eq!(
        fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.contains("systemctl restart"))
            .count(),
        2
    );
}
#[test]
fn invalid_config_and_stale_draft_cannot_replace_active_profile() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    Manager::check(&profile).unwrap();
    let draft = fixture.manager.draft(false).unwrap();
    fs::write(draft.join("server.toml"), b"invalid draft").unwrap();
    assert!(fixture.manager.save().is_err());
    assert!(draft.exists());
    assert_eq!(fixture.manager.active().unwrap(), Some(profile.clone()));
    files::atomic(
        &fixture.manager.config.join("draft-base"),
        b"other revision",
        0o600,
    )
    .unwrap();
    assert!(fixture.manager.save().is_err());
    assert_eq!(fixture.manager.active().unwrap(), Some(profile));
}
#[test]
fn private_backup_integrity_and_uninstall_preserve_credentials() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let profile = fixture.profile();
    let backup = fixture.root.join("private-backup");
    fixture.manager.backup(&backup).unwrap();
    files::verify(&backup).unwrap();
    assert_eq!(
        files::read(&backup.join("device-token.hex"), 128).unwrap(),
        files::read(&profile.join("device-token.hex"), 128).unwrap()
    );
    fs::remove_file(backup.join("server.pem")).unwrap();
    assert!(fixture.manager.restore(&backup).is_err());
    fixture.manager.uninstall().unwrap();
    assert!(!fixture.manager.shortcut.exists());
    assert!(!fixture.manager.unit.exists());
    assert!(profile.join("server-key.pem").exists());
    assert!(fixture.manager.binary().unwrap().exists());
    assert!(
        !fixture
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("userdel"))
    );
}

#[test]
fn common_settings_keep_identity_and_active_profile_until_confirmed_commit() {
    let fixture = Fixture::new();
    fixture.manager.install(&fixture.package('a')).unwrap();
    let active = fixture.profile();
    let old_file = files::read(&active.join("server.toml"), 1024 * 1024).unwrap();
    let old_token = files::read(&active.join("device-token.hex"), 128).unwrap();
    let draft = fixture.manager.draft(false).unwrap();
    let mut config: passgo_core::config::ServerConfig =
        toml::from_str(&String::from_utf8(old_file.clone()).unwrap()).unwrap();
    let device_ids: Vec<_> = config
        .devices
        .iter()
        .map(|d| (d.id.clone(), d.token_sha256.clone()))
        .collect();
    config.listen = super::settings::listeners(24443, 8443, true).unwrap();
    config.upload_bytes_per_second = 2 * 1024 * 1024;
    super::settings::write_candidate(&draft.join("server.toml"), &config).unwrap();
    let candidate: passgo_core::config::ServerConfig =
        toml::from_str(&files::text(&draft.join("server.toml"), 1024 * 1024).unwrap()).unwrap();
    assert_eq!(
        candidate
            .devices
            .iter()
            .map(|d| (d.id.clone(), d.token_sha256.clone()))
            .collect::<Vec<_>>(),
        device_ids
    );
    assert_eq!(candidate.listen.len(), 4);
    assert_eq!(fixture.manager.active().unwrap(), Some(active.clone()));
    assert_eq!(
        files::read(&active.join("server.toml"), 1024 * 1024).unwrap(),
        old_file
    );
    assert_eq!(
        files::read(&draft.join("device-token.hex"), 128).unwrap(),
        old_token
    );
    // A failed validation cannot publish even this candidate or destroy its draft.
    assert!(fixture.manager.save().is_err());
    assert_eq!(fixture.manager.active().unwrap(), Some(active));
    assert!(draft.exists());
}
#[test]
fn actual_process_and_tcp_udp_listener_identity() {
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let pid = std::process::id();
    let before = service::identity(pid).unwrap();
    let sockets = service::listeners(pid).unwrap();
    assert!(sockets.contains(&(true, tcp.local_addr().unwrap())));
    assert!(sockets.contains(&(false, udp.local_addr().unwrap())));
    assert_eq!(before, service::identity(pid).unwrap());
}
