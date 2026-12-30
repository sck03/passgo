//! Host execution harness: real tuning engine and terminal adapter, injected OS only.
#![allow(clippy::unwrap_used)]
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Output},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[path = "../../apps/cli/src/server_admin/network.rs"]
mod network;
#[path = "../../apps/cli/src/server_admin/network_settings.rs"]
mod network_settings;

mod files {
    use super::*;
    pub fn atomic(path: &Path, bytes: &[u8], _mode: u32) -> Result<()> {
        fs::write(path, bytes)?;
        Ok(())
    }
}
mod service {
    use super::*;
    type Runner = dyn Fn(&mut Command, u64) -> Result<Output> + Send + Sync;
    pub struct Platform {
        pub runner: Box<Runner>,
    }
    impl Platform {
        pub fn run(&self, command: &mut Command, seconds: u64) -> Result<Output> {
            (self.runner)(command, seconds)
        }
    }
}
struct Manager {
    base: PathBuf,
    config: PathBuf,
    platform: service::Platform,
}
thread_local! {
    static INPUT: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}
fn prompt(_label: &str) -> Result<String> {
    INPUT.with(|input| {
        input
            .borrow_mut()
            .pop_front()
            .ok_or_else(|| "fixture input exhausted".into())
    })
}
fn confirm(word: &str, _label: &str) -> Result<bool> {
    Ok(prompt("")?.eq_ignore_ascii_case(word))
}
fn input(values: &[&str]) {
    INPUT.with(|input| *input.borrow_mut() = values.iter().map(|value| (*value).into()).collect());
}

struct Kernel {
    values: BTreeMap<String, String>,
    commands: Vec<Vec<String>>,
    module: bool,
    writes: usize,
    fail_before: BTreeSet<usize>,
    fail_after: BTreeSet<usize>,
}
struct Fixture {
    root: PathBuf,
    parent: PathBuf,
    manager: Manager,
    kernel: Arc<Mutex<Kernel>>,
}
static NEXT: AtomicU64 = AtomicU64::new(0);
fn status(code: u32) -> ExitStatus {
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(code)
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw((code as i32) << 8)
    }
}
impl Fixture {
    fn new() -> Self {
        let parent = PathBuf::from(std::env::var_os("PASSGO_NETWORK_TEST_ROOT").unwrap())
            .canonicalize()
            .unwrap();
        let root = parent.join(format!(
            "adapter-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let kernel = Arc::new(Mutex::new(Kernel {
            values: BTreeMap::from([
                (network::CONGESTION.into(), "cubic".into()),
                (network::AVAILABLE.into(), "reno cubic bbr".into()),
                (network::MTU_PROBING.into(), "0".into()),
            ]),
            commands: Vec::new(),
            module: false,
            writes: 0,
            fail_before: BTreeSet::new(),
            fail_after: BTreeSet::new(),
        }));
        let mocked = kernel.clone();
        let platform = service::Platform {
            runner: Box::new(move |command, seconds| {
                assert_eq!(seconds, 5);
                let program = command.get_program().to_str().unwrap();
                let args: Vec<_> = command
                    .get_args()
                    .map(|value| value.to_str().unwrap().to_string())
                    .collect();
                let mut kernel = mocked.lock().unwrap();
                kernel.commands.push(
                    std::iter::once(program.to_string())
                        .chain(args.clone())
                        .collect(),
                );
                let mut code = 0;
                let mut text = String::new();
                match (program, args.first().map(String::as_str)) {
                    ("sysctl", Some("-n")) => {
                        assert_eq!(args.len(), 2);
                        text = kernel.values.get(&args[1]).unwrap().clone();
                    }
                    ("sysctl", Some("-q")) => {
                        assert_eq!(args.len(), 3);
                        assert_eq!(args[1], "-w");
                        let (key, value) = args[2].split_once('=').unwrap();
                        assert!(matches!(key, network::CONGESTION | network::MTU_PROBING));
                        kernel.writes += 1;
                        let count = kernel.writes;
                        if kernel.fail_before.remove(&count) {
                            code = 1;
                        } else {
                            kernel.values.insert(key.into(), value.into());
                            if kernel.fail_after.remove(&count) {
                                code = 1;
                            }
                        }
                    }
                    ("modprobe", Some("tcp_bbr")) => {
                        assert_eq!(args.len(), 1);
                        if kernel.module {
                            kernel
                                .values
                                .insert(network::AVAILABLE.into(), "reno cubic bbr".into());
                        } else {
                            code = 1;
                        }
                    }
                    _ => panic!("unexpected OS operation: {program} {args:?}"),
                }
                Ok(Output {
                    status: status(code),
                    stdout: text.into_bytes(),
                    stderr: Vec::new(),
                })
            }),
        };
        Self {
            manager: Manager {
                base: root.join("opt/passgo-vps"),
                config: root.join("etc/passgo-server"),
                platform,
            },
            root,
            parent,
            kernel,
        }
    }
    fn value(&self, key: &str) -> String {
        self.kernel.lock().unwrap().values[key].clone()
    }
    fn config(&self) -> PathBuf {
        self.root.join("etc/sysctl.d/90-passgo-vps.conf")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        assert!(self.root.starts_with(&self.parent));
        assert!(!self.root.is_symlink());
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn adapter_install_and_uninstall_only_use_allowed_five_second_commands() {
    let f = Fixture::new();
    network_settings::install(&f.manager).unwrap();
    assert_eq!(f.value(network::CONGESTION), "bbr");
    assert_eq!(f.value(network::MTU_PROBING), "1");
    assert!(f.config().is_file());
    network_settings::uninstall(&f.manager).unwrap();
    assert_eq!(f.value(network::CONGESTION), "cubic");
    assert_eq!(f.value(network::MTU_PROBING), "0");
    assert!(!f.config().exists());
    assert!(!f.manager.base.join("network.state").exists());
}

#[test]
fn actual_terminal_form_modifies_both_settings_and_restores_initial_values() {
    let f = Fixture::new();
    input(&["2", "reno", "APPLY", "3", "2", "APPLY", "4", "RESTORE", "0"]);
    network_settings::run(&f.manager).unwrap();
    assert_eq!(f.value(network::CONGESTION), "cubic");
    assert_eq!(f.value(network::MTU_PROBING), "0");
    assert!(!f.config().exists());
    assert!(
        fs::read_to_string(f.manager.base.join("network.state"))
            .unwrap()
            .contains("released")
    );
    INPUT.with(|input| assert!(input.borrow().is_empty()));
}

#[test]
fn actual_terminal_rejects_unsupported_algorithm_without_writes() {
    let f = Fixture::new();
    input(&["2", "vegas", "APPLY", "0"]);
    network_settings::run(&f.manager).unwrap();
    assert_eq!(f.value(network::CONGESTION), "cubic");
    assert_eq!(f.kernel.lock().unwrap().writes, 0);
    assert!(!f.config().exists());
}

#[test]
fn module_support_or_permission_failure_degrades_without_blocking_install() {
    for supported in [false, true] {
        let f = Fixture::new();
        {
            let mut kernel = f.kernel.lock().unwrap();
            kernel
                .values
                .insert(network::AVAILABLE.into(), "reno cubic".into());
            kernel.module = supported;
        }
        network_settings::install(&f.manager).unwrap();
        assert_eq!(
            f.value(network::CONGESTION),
            if supported { "bbr" } else { "cubic" }
        );
        assert_eq!(f.value(network::MTU_PROBING), "1");
        assert!(
            f.kernel
                .lock()
                .unwrap()
                .commands
                .iter()
                .any(|args| args == &["modprobe", "tcp_bbr"])
        );
    }
}

#[test]
fn adapter_upgrade_preserves_existing_h3_config_bytes() {
    let f = Fixture::new();
    fs::create_dir_all(&f.manager.config).unwrap();
    let path = f.manager.config.join("server.toml");
    let text = b"[resources]\ncongestion = 'new-reno'\n";
    fs::write(&path, text).unwrap();
    network_settings::install(&f.manager).unwrap();
    network_settings::install(&f.manager).unwrap();
    assert_eq!(fs::read(path).unwrap(), text);
}

#[test]
fn unknown_rollback_is_an_adapter_error_and_retains_state() {
    let f = Fixture::new();
    {
        let mut kernel = f.kernel.lock().unwrap();
        kernel.fail_after.insert(1);
        kernel.fail_before.insert(2);
    }
    assert!(network_settings::install(&f.manager).is_err());
    assert!(
        fs::read_to_string(f.manager.base.join("network.state"))
            .unwrap()
            .contains("applying")
    );
}

#[test]
fn network_menu_is_available_before_server_profile_configuration() {
    let f = Fixture::new();
    input(&["0"]);
    network_settings::run(&f.manager).unwrap();
    assert!(!f.manager.config.exists());
    assert_eq!(f.kernel.lock().unwrap().writes, 0);
}

#[test]
fn declined_terminal_apply_does_not_load_modules_or_create_state() {
    let f = Fixture::new();
    input(&["1", "NO", "0"]);
    network_settings::run(&f.manager).unwrap();
    assert_eq!(f.kernel.lock().unwrap().writes, 0);
    assert!(!f.manager.base.exists());
}
