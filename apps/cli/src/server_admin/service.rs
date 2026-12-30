//! Linux service adapter. No route, firewall, DNS or unrelated service writes.
use super::files;
use crate::Result;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::{IpAddr, SocketAddr},
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

pub const UNIT: &str = "passgo-server.service";
pub const UNIT_BODY: &str = include_str!("../../../../scripts/vps/passgo-server.service");
// The exact r195 unit is accepted only for installation and verified rollback.
const LEGACY_UNIT_SHA256: &str = "adac66e0e7afce74557638d5d28ff1f208f9bbaac05c96cfea64333a48be47a5";

type Runner = dyn Fn(&mut Command, u64) -> Result<Output> + Send + Sync;
pub struct Platform {
    pub runner: Box<Runner>,
}
impl Default for Platform {
    fn default() -> Self {
        Self {
            runner: Box::new(run),
        }
    }
}
impl Platform {
    pub fn run(&self, command: &mut Command, seconds: u64) -> Result<Output> {
        (self.runner)(command, seconds)
    }
    pub fn checked(&self, command: &mut Command, seconds: u64) -> Result<()> {
        if !self.run(command, seconds)?.status.success() {
            return Err("system command failed; inspect local service logs".into());
        }
        Ok(())
    }
    pub fn info(&self) -> Result<BTreeMap<String, String>> {
        let result = self.run(
            Command::new("systemctl").args([
                "show",
                UNIT,
                "--property=ActiveState,SubState,MainPID,FragmentPath,DropInPaths,Result,UnitFileState,InvocationID",
            ]),
            15,
        )?;
        if !result.status.success() {
            return Err("systemd status unknown".into());
        }
        Ok(String::from_utf8(result.stdout)?
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect())
    }
    pub fn action(&self, action: &str) -> Result<()> {
        self.checked(Command::new("systemctl").args([action, UNIT]), 45)
    }
}

pub fn run(command: &mut Command, seconds: u64) -> Result<Output> {
    // CLI tools used here have bounded status output. Drain through files rather
    // than pipes, which could deadlock while waiting for a child to exit.
    let root = std::env::temp_dir();
    let path = root.join(format!(
        "passgo-admin-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    let result = (|| {
        let mut child = command
            .env("LC_ALL", "C")
            .env("SYSTEMD_COLORS", "0")
            .env("SYSTEMD_PAGER", "")
            .stdin(Stdio::null())
            .stdout(file.try_clone()?)
            .stderr(Stdio::null())
            .spawn()?;
        let end = Instant::now() + Duration::from_secs(seconds);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= end || file.metadata()?.len() > 65536 {
                let _ = child.kill();
                let _ = child.wait();
                return Err(
                    "system command timed out or exceeded output limit; state may be unknown"
                        .into(),
                );
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        Ok(Output {
            status,
            stdout: files::read(&path, 65536)?,
            stderr: Vec::new(),
        })
    })();
    drop(file);
    let _ = fs::remove_file(path);
    result
}
pub fn info() -> Result<BTreeMap<String, String>> {
    Platform::default().info()
}
pub fn failure_hint(
    platform: &Platform,
    state: &BTreeMap<String, String>,
) -> Result<Option<String>> {
    let Some(invocation) = state.get("InvocationID").filter(|id| {
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id.bytes().any(|b| b != b'0')
    }) else {
        return Ok(None);
    };
    let output = platform.run(
        Command::new("journalctl")
            .args(["--unit", UNIT, "--lines=40", "--no-pager", "--output=cat"])
            .arg(format!("_SYSTEMD_INVOCATION_ID={invocation}")),
        3,
    )?;
    if !output.status.success() {
        return Err("启动日志读取失败".into());
    }
    let text = String::from_utf8(output.stdout)?;
    let Some(message) = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("passgo: "))
    else {
        return Ok(None);
    };
    // Only show known, fixed startup explanations. Raw journal text stays in the explicit log view.
    Ok(Some(
        crate::daemon::SERVER_STARTUP_HINTS
            .iter()
            .find(|hint| **hint == message)
            .copied()
            .unwrap_or("启动原因尚未识别。选择 7 查看本机日志中的具体错误，再选择 3 检查配置。")
            .to_string(),
    ))
}
pub fn startup_failed(state: &BTreeMap<String, String>) -> bool {
    state.get("SubState").is_some_and(|s| s == "auto-restart")
        || state.get("ActiveState").is_some_and(|s| s == "failed")
}
pub fn description(state: &BTreeMap<String, String>) -> &'static str {
    let active = state.get("ActiveState").map(String::as_str);
    let sub = state.get("SubState").map(String::as_str);
    match (active, sub) {
        (_, Some("auto-restart")) => "启动失败，正在自动重试",
        (Some("failed"), _) => "启动失败",
        (Some("active"), _) => "运行中（是否加载当前配置见下方）",
        (Some("activating"), _) => "正在启动",
        (Some("deactivating"), _) => "正在停止",
        (Some("inactive"), _) => "已停止",
        _ => "状态未知，请重新读取",
    }
}
pub fn ownership(unit: &Path, installed: bool, state: &BTreeMap<String, String>) -> Result<()> {
    ownership_with(unit, installed, state, false).map(|_| ())
}
pub fn ownership_for_install(
    unit: &Path,
    installed: bool,
    state: &BTreeMap<String, String>,
) -> Result<Option<String>> {
    ownership_with(unit, installed, state, true)
}
pub fn known_unit(body: &str) -> bool {
    body == UNIT_BODY || hex::encode(Sha256::digest(body.as_bytes())) == LEGACY_UNIT_SHA256
}
fn ownership_with(
    unit: &Path,
    installed: bool,
    state: &BTreeMap<String, String>,
    allow_legacy: bool,
) -> Result<Option<String>> {
    let fragment = state
        .get("FragmentPath")
        .map(String::as_str)
        .unwrap_or_default();
    let body = unit
        .try_exists()?
        .then(|| files::text(unit, 8192))
        .transpose()?;
    if state.get("DropInPaths").is_some_and(|s| !s.is_empty())
        || (!fragment.is_empty() && Path::new(fragment) != unit)
        || body.as_deref().is_some_and(|body| {
            !installed || (body != UNIT_BODY && !(allow_legacy && known_unit(body)))
        })
    {
        return Err("existing service/override is not owned by this installer".into());
    }
    Ok(body)
}
pub fn identity(pid: u32) -> Result<(u32, String, String)> {
    let stat = files::text(&Path::new("/proc").join(pid.to_string()).join("stat"), 8192)?;
    let rest = stat.rsplit_once(')').ok_or("invalid proc stat")?.1;
    let started = rest
        .split_whitespace()
        .nth(19)
        .ok_or("missing start time")?
        .to_string();
    Ok((
        pid,
        started,
        files::text(Path::new("/proc/sys/kernel/random/boot_id"), 128)?,
    ))
}
pub fn listeners(pid: u32) -> Result<BTreeSet<(bool, SocketAddr)>> {
    let root = Path::new("/proc").join(pid.to_string());
    let mut sockets = BTreeSet::new();
    for (i, fd) in fs::read_dir(root.join("fd"))?.enumerate() {
        if i > 4096 {
            return Err("process file descriptor limit".into());
        }
        if let Ok(link) = fs::read_link(fd?.path()) {
            let text = link.to_string_lossy();
            if let Some(socket) = text
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
            {
                sockets.insert(socket.to_string());
            }
        }
    }
    let mut result = BTreeSet::new();
    for kind in ["tcp", "tcp6", "udp", "udp6"] {
        let path = root.join("net").join(kind);
        if !path.try_exists()? {
            continue;
        }
        for row in files::text(&path, 4 * 1024 * 1024)?.lines().skip(1) {
            let fields: Vec<_> = row.split_whitespace().collect();
            if fields.len() < 10
                || !sockets.contains(fields[9])
                || (kind.starts_with("tcp") && fields[3] != "0A")
            {
                continue;
            }
            let (address, port) = fields[1].split_once(':').ok_or("invalid proc address")?;
            let mut address = hex::decode(address)?;
            if cfg!(target_endian = "little") {
                for word in address.as_chunks_mut::<4>().0 {
                    word.reverse();
                }
            }
            let ip = match address.len() {
                4 => IpAddr::from(<[u8; 4]>::try_from(address.as_slice())?),
                16 => IpAddr::from(<[u8; 16]>::try_from(address.as_slice())?),
                _ => return Err("invalid proc IP".into()),
            };
            result.insert((
                kind.starts_with("tcp"),
                SocketAddr::new(ip, u16::from_str_radix(port, 16)?),
            ));
        }
    }
    Ok(result)
}
