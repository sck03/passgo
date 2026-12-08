//! Linux service adapter. No route, firewall, DNS or unrelated service writes.
use super::files;
use crate::Result;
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
                "--property=ActiveState,SubState,MainPID,FragmentPath,DropInPaths",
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
pub fn ownership(unit: &Path, installed: bool, state: &BTreeMap<String, String>) -> Result<()> {
    let fragment = state
        .get("FragmentPath")
        .map(String::as_str)
        .unwrap_or_default();
    if state.get("DropInPaths").is_some_and(|s| !s.is_empty())
        || (!fragment.is_empty() && Path::new(fragment) != unit)
        || (unit.try_exists()? && (!installed || files::text(unit, 8192)? != UNIT_BODY))
    {
        return Err("existing service/override is not owned by this installer".into());
    }
    Ok(())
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
