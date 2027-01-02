use super::{files, service};
use crate::Result;
use passgo_core::config::ServerConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub const BASE: &str = "/opt/passgo-vps";
pub const CONFIG: &str = "/etc/passgo-server";
pub const DATA: &str = "/var/lib/passgo-server";
const OWNER: &[u8] = b"passgo-vps-v1\n";
const PROFILE_FILES: &[&str] = &[
    "server.toml",
    "server.pem",
    "server-key.pem",
    "device-token.hex",
    "device.toml",
    "connection.toml",
    "subscription-token.hex",
    "SHA256SUMS",
];
const LAUNCHER: &[u8] = include_bytes!("../../../../scripts/vps/launcher.sh");
const SERVER: &[u8] = include_bytes!("../../../../scripts/vps/server.sh");

pub struct Package {
    pub revision: String,
    entries: BTreeMap<String, String>,
}

pub struct Manager {
    pub platform: service::Platform,
    pub base: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    pub shortcut: PathBuf,
    pub unit: PathBuf,
    pub(super) lock_path: PathBuf,
}
impl Manager {
    pub fn new(root: &Path) -> Self {
        Self {
            platform: service::Platform::default(),
            base: root.join(&BASE[1..]),
            config: root.join(&CONFIG[1..]),
            data: root.join(&DATA[1..]),
            shortcut: root.join("usr/local/bin/pg"),
            unit: root.join("etc/systemd/system").join(service::UNIT),
            lock_path: root.join("run/lock/passgo-vps.lock"),
        }
    }
    pub fn installed(&self) -> Result<bool> {
        for path in [
            &self.base,
            &self.config,
            &self.data,
            &self.shortcut,
            &self.unit,
        ] {
            for ancestor in path.ancestors() {
                if ancestor.is_symlink() {
                    return Err("managed paths must not contain symlinks".into());
                }
            }
        }
        let marker = self.base.join(".owner");
        Ok(marker.try_exists()? && files::read(&marker, 64)? == OWNER)
    }
    pub fn binary(&self) -> Result<PathBuf> {
        let id = files::pointer(&self.base.join("current"))?.ok_or("install a package first")?;
        Ok(self.base.join("releases").join(id).join("passgo"))
    }
    pub fn active(&self) -> Result<Option<PathBuf>> {
        Ok(files::pointer(&self.config.join("current"))?
            .map(|id| self.config.join("profiles").join(id)))
    }
    pub fn document(profile: &Path) -> Result<ServerConfig> {
        ServerConfig::decode(&files::read(&profile.join("server.toml"), 1024 * 1024)?)
            .map_err(|_| "server.toml 无法解析，请核对字段和格式".into())
    }
    pub fn check(profile: &Path) -> Result<ServerConfig> {
        files::read(&profile.join("server.toml"), 1024 * 1024)?;
        let config = ServerConfig::load(&profile.join("server.toml"))?;
        passgo_core::policy::Policy::new(config.egress.clone())?;
        passgo_transport::tls::server(
            &files::read(&config.certificate, 16384)?,
            &files::read(&config.private_key, 16384)?,
            b"h2",
        )?;
        Ok(config)
    }
    fn account(&self, installed: bool) -> Result<()> {
        let account = self
            .platform
            .run(Command::new("getent").args(["passwd", "passgo-server"]), 10)?;
        if account.status.success() {
            let line = String::from_utf8(account.stdout)?;
            let fields: Vec<_> = line.trim().split(':').collect();
            if !installed
                || fields.len() != 7
                || fields[2] == "0"
                || Path::new(fields[5]) != self.data
            {
                return Err("pre-existing passgo-server account refused".into());
            }
        } else {
            let group = self
                .platform
                .run(Command::new("getent").args(["group", "passgo-server"]), 10)?;
            if group.status.success() {
                return Err("pre-existing service group refused".into());
            }
            self.platform.checked(
                Command::new("useradd")
                    .args(["--system", "--user-group", "--no-create-home", "--home-dir"])
                    .arg(&self.data)
                    .args(["--shell", "/usr/sbin/nologin", "passgo-server"]),
                30,
            )?;
        }
        Ok(())
    }
    fn permissions(path: &Path, executable: bool) -> Result<()> {
        if path.is_symlink() {
            return Err("symlink refused".into());
        }
        if path.is_dir() {
            files::mode(path, if executable { 0o755 } else { 0o750 })?;
            for item in fs::read_dir(path)? {
                Self::permissions(&item?.path(), executable)?;
            }
        } else {
            files::read(path, files::MAX_BYTES)?;
            let mode = if executable {
                if path.file_name().is_some_and(|n| n == "passgo") {
                    0o755
                } else {
                    0o644
                }
            } else if path
                .file_name()
                .is_some_and(|n| n == "device-token.hex" || n == "subscription-token.hex")
            {
                0o600
            } else {
                0o640
            };
            files::mode(path, mode)?;
        }
        Ok(())
    }
    fn profile_permissions(&self, path: &Path) -> Result<()> {
        Self::permissions(path, false)?;
        self.platform.checked(
            Command::new("chown")
                .args(["-R", "root:passgo-server", "--"])
                .arg(path),
            30,
        )
    }
    fn check_as_service(&self, binary: &Path, profile: &Path) -> Result<()> {
        self.platform.checked(
            Command::new("runuser")
                .args(["-u", "passgo-server", "--"])
                .arg(binary)
                .args(["check", "server", "--config"])
                .arg(profile.join("server.toml")),
            30,
        )
    }
    pub fn verify_package(package: &Path) -> Result<Package> {
        let entries = files::verify(package)?;
        for required in [
            "passgo",
            "BUILD.json",
            "install-vps.sh",
            "vps/launcher.sh",
            "vps/server.sh",
            "vps/passgo-server.service",
        ] {
            if !entries.contains_key(required) {
                return Err("incomplete VPS package".into());
            }
        }
        let meta: serde_json::Value =
            serde_json::from_slice(&files::read(&package.join("BUILD.json"), 4096)?)?;
        let revision = meta["commit"].as_str().ok_or("source revision missing")?;
        if meta["schema"] != 1
            || meta["arch"].as_str() != Some(std::env::consts::ARCH)
            || !files::hex_id(revision)
            || revision.len() != 40
        {
            return Err("package architecture/schema/revision mismatch".into());
        }
        if files::read(&package.join("vps/launcher.sh"), 4096)? != LAUNCHER
            || files::read(&package.join("vps/server.sh"), 4096)? != SERVER
            || files::text(&package.join("vps/passgo-server.service"), 8192)? != service::UNIT_BODY
        {
            return Err("package assets differ from this executable".into());
        }
        Ok(Package {
            revision: revision.to_string(),
            entries,
        })
    }
    pub fn install(&self, package: &Path) -> Result<()> {
        let package = package.canonicalize()?;
        let Package { revision, entries } = Self::verify_package(&package)?;
        let installed = self.installed()?;
        let state = self.platform.info()?;
        let had_unit = service::ownership(&self.unit, installed, &state)?;
        super::logs::validate(self)?;
        if !installed
            && [&self.base, &self.config, &self.data]
                .iter()
                .any(|p| p.exists())
        {
            return Err("existing directories require manual inspection".into());
        }
        if self.shortcut.try_exists()?
            && (!installed || files::read(&self.shortcut, 4096)? != LAUNCHER)
        {
            return Err("pg shortcut collision".into());
        }
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            let other = dir.join("pg");
            if other.try_exists()? && other != self.shortcut {
                return Err("another pg command exists on PATH".into());
            }
        }
        if !installed {
            let existing = self
                .platform
                .run(Command::new("getent").args(["passwd", "passgo-server"]), 10)?;
            if existing.status.code() != Some(2) {
                return Err("existing/unknown service account requires inspection".into());
            }
            fs::create_dir_all(&self.base)?;
            files::mode(&self.base, 0o755)?;
            // Establish recoverable ownership before useradd or subsequent writes.
            files::atomic(&self.base.join(".owner"), OWNER, 0o600)?;
        }
        self.account(true)?;
        for path in [
            self.base.join("releases"),
            self.config.join("profiles"),
            self.data.clone(),
            self.shortcut.parent().ok_or("parent")?.to_path_buf(),
        ] {
            fs::create_dir_all(&path)?;
        }
        files::mode(&self.base, 0o755)?;
        files::mode(&self.base.join("releases"), 0o755)?;
        files::mode(&self.data, 0o750)?;
        self.platform.checked(
            Command::new("chown")
                .arg("passgo-server:passgo-server")
                .arg(&self.data),
            15,
        )?;
        self.profile_permissions(&self.config)?;
        files::atomic(&self.base.join(".owner"), OWNER, 0o600)?;
        let release = self.base.join("releases").join(&revision);
        if !release.try_exists()? {
            files::copy(&package, &release)?;
        }
        if files::verify(&release)? != entries {
            return Err("same source revision has different contents".into());
        }
        Self::permissions(&release, true)?;
        let previous = files::pointer(&self.base.join("current"))?;
        if let Some(profile) = self.active()? {
            self.check_as_service(&release.join("passgo"), &profile)?;
        }
        let active = state.get("ActiveState").is_some_and(|s| s == "active");
        let published = (|| -> Result<()> {
            files::atomic(&self.base.join("server"), SERVER, 0o755)?;
            files::atomic(&self.shortcut, LAUNCHER, 0o755)?;
            files::atomic(&self.unit, service::UNIT_BODY.as_bytes(), 0o644)?;
            files::atomic(&self.base.join("current"), revision.as_bytes(), 0o644)?;
            self.reload_service()?;
            super::logs::remove(self)?;
            if active {
                self.restart()?;
            }
            Ok(())
        })();
        if let Err(error) = published {
            if active
                && had_unit
                && let Some(old) = &previous
            {
                return match self.recover_install(old, &revision) {
                    Ok(()) => Err(format!(
                        "upgrade failed; previous installation confirmed running: {error}"
                    )
                    .into()),
                    Err(recovery) => Err(format!(
                        "upgrade failed ({error}); recovery UNKNOWN ({recovery}), inspect status/logs"
                    )
                    .into()),
                };
            }
            return Err(
                format!("installation result UNKNOWN; inspect status/logs: {error}").into(),
            );
        }
        if let Some(old) = previous
            && old != revision
        {
            files::atomic(&self.base.join("previous"), old.as_bytes(), 0o644)?;
        }
        self.prune(&self.base, "releases")?;
        if let Err(error) = super::network_settings::install(self) {
            return Err(format!("程序文件已部署；Linux 网络维护尚未确认：{error}").into());
        }
        println!("程序安装已确认；输入 sudo pg 打开菜单查看版本。");
        Ok(())
    }
    fn reload_service(&self) -> Result<()> {
        self.platform
            .checked(Command::new("systemctl").arg("daemon-reload"), 30)
    }
    fn recover_install(&self, previous: &str, attempted: &str) -> Result<()> {
        // Do not overwrite an external unit, override or concurrent program switch.
        service::ownership(&self.unit, self.installed()?, &self.platform.info()?)?;
        let current = files::pointer(&self.base.join("current"))?;
        if !matches!(current.as_deref(), Some(id) if id == previous || id == attempted) {
            return Err("program pointer changed during installation".into());
        }
        files::atomic(&self.base.join("current"), previous.as_bytes(), 0o644)?;
        self.reload_service()?;
        if !service::ownership(&self.unit, self.installed()?, &self.platform.info()?)?
            || files::pointer(&self.base.join("current"))?.as_deref() != Some(previous)
        {
            return Err("restored installation changed before recovery".into());
        }
        self.launch("restart")
    }
    pub async fn update_rules(&self) -> Result<()> {
        // The existing command owns download limits, provenance and atomic rules.
        // Keep a single CLI runtime; chown makes the resulting cache readable by
        // the dedicated server account without a second configuration parser.
        crate::rules::run(crate::rules::Rules::Update {
            cache_dir: self.data.join("rules"),
            pinned: false,
            upstream: false,
            proxy: None,
        })
        .await?;
        self.platform.checked(
            Command::new("chown")
                .args(["-R", "passgo-server:passgo-server", "--"])
                .arg(self.data.join("rules")),
            30,
        )
    }
    pub fn draft(&self, empty: bool) -> Result<PathBuf> {
        let draft = self.config.join("draft");
        if draft.try_exists()? {
            return Err("已有未保存的配置副本，请继续编辑或明确丢弃".into());
        }
        if !empty && let Some(active) = self.active()? {
            files::copy(&active, &draft)?;
        } else {
            fs::create_dir(&draft)?;
            files::mode(&draft, 0o700)?;
        }
        let before = files::pointer(&self.config.join("current"))?.unwrap_or_default();
        files::atomic(&self.config.join("draft-base"), before.as_bytes(), 0o600)?;
        Ok(draft)
    }
    pub fn discard(&self) -> Result<()> {
        let draft = self.config.join("draft");
        let _guard = draft.try_exists()?.then(|| self.draft_lock()).transpose()?;
        self.remove_draft()
    }
    fn remove_draft(&self) -> Result<()> {
        let draft = self.config.join("draft");
        if draft.try_exists()? {
            self.allowed_profile(&draft)?;
            for item in fs::read_dir(&draft)? {
                fs::remove_file(item?.path())?;
            }
            fs::remove_dir(draft)?;
        }
        let base = self.config.join("draft-base");
        if base.try_exists()? {
            fs::remove_file(base)?;
        }
        Ok(())
    }
    fn allowed_profile(&self, path: &Path) -> Result<()> {
        if path.is_symlink() {
            return Err("profile symlink refused".into());
        }
        for file in fs::read_dir(path)? {
            let file = file?;
            if !PROFILE_FILES.contains(&file.file_name().to_str().ok_or("invalid file name")?) {
                return Err("unexpected profile file".into());
            }
            files::read(&file.path(), 1024 * 1024)?;
        }
        Ok(())
    }
    pub fn changes(&self) -> Result<()> {
        let draft = self.config.join("draft");
        if !draft.try_exists()? {
            println!("当前没有草稿。");
            return Ok(());
        }
        self.allowed_profile(&draft)?;
        let before = files::text(&self.config.join("draft-base"), 80)?;
        if before != files::pointer(&self.config.join("current"))?.unwrap_or_default() {
            println!("草稿基线和当前配置不同。请核对后重新编辑，直接保存会被拒绝。");
        }
        let current = self
            .active()?
            .as_deref()
            .map(files::inventory)
            .transpose()?
            .unwrap_or_default();
        let candidate = files::inventory(&draft)?;
        let mut changed = false;
        for &name in PROFILE_FILES {
            let state = match (current.get(name), candidate.get(name)) {
                (Some(a), Some(b)) if a != b => "修改",
                (Some(_), None) => "移除",
                (None, Some(_)) => "新增",
                _ => continue,
            };
            changed = true;
            println!("{state} · {name}");
        }
        if !changed {
            println!("草稿与已保存文件内容一致。");
        }
        println!("仅列出文件变化。保存前会校验完整配置，加载仍需重启。");
        Ok(())
    }
    pub fn save(&self) -> Result<()> {
        let draft = self.config.join("draft");
        self.allowed_profile(&draft)?;
        let _editing = self.draft_lock()?;
        let before = files::text(&self.config.join("draft-base"), 80)?;
        if before != files::pointer(&self.config.join("current"))?.unwrap_or_default() {
            return Err("配置冲突；未保存的配置副本保留".into());
        }
        let mut config = Self::document(&draft)?;
        super::subscription::refresh(&draft, &mut config)?;
        if config.certificate != Path::new("server.pem")
            || config.private_key != Path::new("server-key.pem")
            || config.egress.rule_cache.as_deref() != Some(self.data.join("rules").as_path())
        {
            return Err(
                "证书须在未保存的配置副本目录中，规则库须使用受管路径；备份不能遗漏外部依赖".into(),
            );
        }
        Self::check(&draft)?;
        super::connection::read(&draft)?;
        files::manifest(&draft)?;
        let revision = hex::encode(rand::random::<[u8; 16]>());
        let destination = self.config.join("profiles").join(&revision);
        files::copy(&draft, &destination)?;
        self.profile_permissions(&destination)?;
        self.check_as_service(&self.binary()?, &destination)?;
        if before != files::pointer(&self.config.join("current"))?.unwrap_or_default() {
            return Err("校验期间配置改变；未保存的配置副本保留".into());
        }
        if !before.is_empty() {
            files::atomic(&self.config.join("previous"), before.as_bytes(), 0o640)?;
        }
        if let Err(error) = files::atomic(&self.config.join("current"), revision.as_bytes(), 0o640)
        {
            let state = match files::pointer(&self.config.join("current")) {
                Ok(Some(id)) if id == revision => "新配置指针已切换，持久化未确认",
                Ok(id) if id.as_deref().unwrap_or_default() == before => "当前配置未切换",
                _ => "当前配置指针未知",
            };
            return Err(format!("{state}，请只读核对，不要重复提交。{error}").into());
        }
        println!("配置已保存，重启后加载。当前连接未中断。");
        self.profile_permissions(&self.config)
            .map_err(|e| format!("配置已保存，权限整理失败。{e}"))?;
        self.remove_draft()
            .map_err(|e| format!("配置已保存，草稿清理未完成。{e}"))?;
        self.prune(&self.config, "profiles")
            .map_err(|e| format!("配置已保存，草稿已清理，旧配置整理失败。{e}"))?;
        Ok(())
    }
    pub fn ready(&self) -> Result<bool> {
        let state = self.platform.info()?;
        if state.get("ActiveState").is_none_or(|s| s != "active") {
            return Ok(false);
        }
        let pid: u32 = state.get("MainPID").ok_or("PID unknown")?.parse()?;
        if pid == 0 {
            return Ok(false);
        }
        let before = service::identity(pid)?;
        let profile = self.active()?.ok_or("configuration missing")?;
        files::verify(&profile)?;
        let config = ServerConfig::load(&profile.join("server.toml"))?;
        let expected: BTreeSet<_> = config
            .listen
            .iter()
            .flat_map(|a| [(true, *a), (false, *a)])
            .collect();
        let cmd = files::read(
            &Path::new("/proc").join(pid.to_string()).join("cmdline"),
            8192,
        )?;
        let args: Vec<&[u8]> = cmd.split(|b| *b == 0).collect();
        let binary = self.binary()?;
        let path = profile.join("server.toml");
        let wanted = [
            binary.as_os_str().as_encoded_bytes(),
            b"server",
            b"--config",
            path.as_os_str().as_encoded_bytes(),
            b"",
        ];
        Ok(args == wanted
            && expected.is_subset(&service::listeners(pid)?)
            && service::identity(pid)? == before)
    }
    fn require_unit(&self) -> Result<()> {
        if !service::ownership(&self.unit, self.installed()?, &self.platform.info()?)? {
            return Err("没有可确认的受管服务，请先检查安装".into());
        }
        Ok(())
    }
    pub fn start(&self) -> Result<()> {
        self.require_unit()?;
        self.launch("start")
    }
    pub fn restart(&self) -> Result<()> {
        self.require_unit()?;
        self.launch("restart")
    }
    pub fn apply_saved(&self) -> Result<()> {
        self.restart().map_err(|e| {
            format!("配置已保存，重启或加载结果未确认。请查看服务状态及日志。{e}").into()
        })
    }
    fn launch(&self, action: &str) -> Result<()> {
        let profile = self.active()?.ok_or("先完成配置")?;
        Self::check(&profile)?;
        self.check_as_service(&self.binary()?, &profile)?;
        self.platform.action(action)?;
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if self.ready().unwrap_or(false) {
                println!("核心已加载所选配置，本机 TCP/UDP 监听已确认。开机自启设置保持不变。");
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err("未确认加载所选配置，请查看服务与诊断。如果服务仍在运行，启动不会替代重启。".into())
    }
    pub fn autostart(&self, enabled: bool) -> Result<()> {
        self.require_unit()?;
        let (action, expected) = if enabled {
            ("enable", "enabled")
        } else {
            ("disable", "disabled")
        };
        self.platform.action(action)?;
        let state = self.platform.info()?;
        if state.get("UnitFileState").is_none_or(|v| v != expected) {
            return Err("开机自启设置未获确认，请只读检查服务状态".into());
        }
        println!(
            "开机自启已{}，本次运行状态保持不变。",
            if enabled { "开启" } else { "关闭" }
        );
        Ok(())
    }
    pub fn stop(&self) -> Result<()> {
        self.require_unit()?;
        self.platform.action("stop")?;
        let state = self.platform.info()?;
        if state.get("MainPID").is_none_or(|p| p != "0")
            || state
                .get("ActiveState")
                .is_none_or(|s| !matches!(s.as_str(), "inactive" | "failed"))
        {
            return Err("停止结果未知；请只读核对".into());
        }
        println!("核心已停止，开机自启设置保持不变。");
        Ok(())
    }
    pub fn backup(&self, output: &Path) -> Result<()> {
        if !output.is_absolute() || output.ancestors().any(Path::is_symlink) {
            return Err("选择新的绝对备份路径，不含符号链接".into());
        }
        files::copy(&self.active()?.ok_or("尚未配置")?, output)?;
        println!(
            "备份包含设备令牌及 TLS 私钥，请保密；程序和规则库不在备份内，恢复前须安装并更新规则。"
        );
        Ok(())
    }
    pub fn restore(&self, source: &Path) -> Result<()> {
        self.allowed_profile(source)?;
        files::verify(source)?;
        let before = files::pointer(&self.config.join("current"))?.unwrap_or_default();
        files::copy(source, &self.config.join("draft"))?;
        files::atomic(&self.config.join("draft-base"), before.as_bytes(), 0o600)?;
        self.save()
    }
    pub fn rollback(&self, program: bool) -> Result<()> {
        let root = if program { &self.base } else { &self.config };
        let previous = files::pointer(&root.join("previous"))?.ok_or("没有上一版本")?;
        let current = files::pointer(&root.join("current"))?.ok_or("当前版本未知")?;
        if program {
            if !self.installed()? {
                return Err("没有受管安装".into());
            }
            service::ownership(&self.unit, true, &self.platform.info()?)?;
            files::read(&self.unit, 8192)?;
            let release = root.join("releases").join(&previous);
            if Self::verify_package(&release)?.revision != previous {
                return Err("rollback package revision differs from its directory".into());
            }
            if let Some(profile) = self.active()? {
                self.check_as_service(&release.join("passgo"), &profile)?;
            }
            service::ownership(&self.unit, self.installed()?, &self.platform.info()?)?;
            files::read(&self.unit, 8192)?;
            let switched = (|| -> Result<()> {
                files::atomic(&root.join("current"), previous.as_bytes(), 0o644)?;
                files::atomic(&root.join("previous"), current.as_bytes(), 0o644)?;
                self.reload_service()
            })();
            if let Err(error) = switched {
                return Err(format!(
                    "program rollback result UNKNOWN; inspect status/logs: {error}"
                )
                .into());
            }
        } else {
            Self::check(&root.join("profiles").join(&previous))?;
            files::atomic(&root.join("current"), previous.as_bytes(), 0o640)?;
            files::atomic(&root.join("previous"), current.as_bytes(), 0o640)?;
            self.profile_permissions(&self.config)?;
        }
        println!("文件已回退；需要重启。");
        Ok(())
    }
    fn prune(&self, folder: &Path, sub: &str) -> Result<()> {
        let mut keep: BTreeSet<_> = [
            files::pointer(&folder.join("current"))?,
            files::pointer(&folder.join("previous"))?,
        ]
        .into_iter()
        .flatten()
        .collect();
        let state = self.platform.info()?;
        let pid: u32 = state.get("MainPID").ok_or("PID unknown")?.parse()?;
        let storage = folder.join(sub);
        if pid != 0 {
            let cmd = files::read(
                &Path::new("/proc").join(pid.to_string()).join("cmdline"),
                8192,
            )?;
            for arg in cmd.split(|b| *b == 0) {
                if let Ok(value) = std::str::from_utf8(arg) {
                    let path = Path::new(value);
                    if let Some(parent) = path.parent()
                        && parent.parent() == Some(storage.as_path())
                        && let Some(id) = parent.file_name().and_then(|n| n.to_str())
                    {
                        keep.insert(id.to_string());
                    }
                }
            }
        }
        for entry in fs::read_dir(&storage)? {
            let entry = entry?;
            let id = entry.file_name().to_string_lossy().to_string();
            if !keep.contains(&id)
                && files::hex_id(&id)
                && entry.file_type()?.is_dir()
                && files::verify(&entry.path()).is_ok()
            {
                files::remove_verified(&entry.path())?;
            }
        }
        Ok(())
    }
    pub fn uninstall(&self) -> Result<()> {
        if !self.installed()? {
            return Err("没有受管安装".into());
        }
        if files::read(&self.shortcut, 4096)? != LAUNCHER {
            return Err("pg 已被修改，拒绝删除".into());
        }
        super::remove_certificate_timer(self)?;
        super::logs::remove(self)?;
        self.stop()?;
        self.autostart(false)
            .map_err(|e| format!("核心已停止，关闭开机自启失败。{e}"))?;
        super::network_settings::uninstall(self)?;
        fs::remove_file(&self.shortcut)?;
        fs::remove_file(&self.unit)?;
        self.platform
            .checked(Command::new("systemctl").arg("daemon-reload"), 30)?;
        println!(
            "服务已卸载；配置、密钥、规则和最近程序保留在 /etc/passgo-server、/var/lib/passgo-server、/opt/passgo-vps。"
        );
        Ok(())
    }
}
