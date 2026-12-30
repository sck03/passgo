//! Owned Linux tuning transaction. Kernel access and durable writes are injected.
//! Runtime originals are snapshots, not copies of the administrator's sysctl files.
use crate::Result;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub const CONGESTION: &str = "net.ipv4.tcp_congestion_control";
pub const AVAILABLE: &str = "net.ipv4.tcp_available_congestion_control";
pub const MTU_PROBING: &str = "net.ipv4.tcp_mtu_probing";
const HEADER: &str = "passgo-vps-network-v1\n";
const CONFIG_HEADER: &str = "# PassGo VPS network v1\n";
const DISABLED: &str = "# PassGo VPS network v1\n# Inactive; recovery pending.\n";
const MAX_FILE: u64 = 4096;
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

pub trait Kernel {
    fn read(&self, key: &str) -> Result<String>;
    fn write(&self, key: &str, value: &str) -> Result<()>;
    /// Load only the distribution's existing tcp_bbr module, with a bounded timeout.
    fn load_bbr(&self) -> Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Confirmed,
    Degraded,
    Unknown,
}

pub struct Report {
    pub outcome: Outcome,
    pub messages: Vec<String>,
}
impl Report {
    fn new(outcome: Outcome, message: impl Into<String>) -> Self {
        Self {
            outcome,
            messages: vec![message.into()],
        }
    }
    fn error(outcome: Outcome, error: impl std::fmt::Display) -> Self {
        Self::new(outcome, error.to_string())
    }
}

pub enum Request<'a> {
    Recommended,
    Congestion(&'a str),
    MtuProbing(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Applying,
    Applied,
    Released,
}
#[derive(Clone)]
struct Entry {
    before: String,
    target: String,
    // During an update either target can be live if the process is interrupted.
    previous: Option<String>,
}
struct Snapshot {
    phase: Phase,
    entries: BTreeMap<String, Entry>,
}
impl Snapshot {
    fn released() -> Self {
        Self {
            phase: Phase::Released,
            entries: BTreeMap::new(),
        }
    }
    fn encode(&self) -> String {
        let mut text = format!(
            "{HEADER}{}\n",
            match self.phase {
                Phase::Applying => "applying",
                Phase::Applied => "applied",
                Phase::Released => "released",
            }
        );
        for (key, entry) in &self.entries {
            text.push_str(&format!("{key}\t{}\t{}", entry.before, entry.target));
            if let Some(previous) = &entry.previous {
                text.push_str(&format!("\t{previous}"));
            }
            text.push('\n');
        }
        text
    }
    fn parse(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes)?;
        let mut lines = text.strip_prefix(HEADER).ok_or("网络快照版本无效")?.lines();
        let phase = match lines.next() {
            Some("applying") => Phase::Applying,
            Some("applied") => Phase::Applied,
            Some("released") => Phase::Released,
            _ => return Err("网络快照阶段无效".into()),
        };
        let mut entries = BTreeMap::new();
        for line in lines {
            let fields: Vec<_> = line.split('\t').collect();
            if !(3..=4).contains(&fields.len()) || entries.len() == 2 {
                return Err("网络快照条目无效".into());
            }
            let key = fields[0];
            for value in &fields[1..] {
                validate_value(key, value)?;
            }
            let entry = Entry {
                before: fields[1].into(),
                target: fields[2].into(),
                previous: fields.get(3).map(|value| (*value).into()),
            };
            if (phase != Phase::Applying && entry.previous.is_some())
                || entries.insert(key.into(), entry).is_some()
            {
                return Err("网络快照有重复或不匹配的条目".into());
            }
        }
        if (phase == Phase::Released) != entries.is_empty() {
            return Err("网络快照为空或停用状态无效".into());
        }
        Ok(Self { phase, entries })
    }
    fn config(&self, previous: bool) -> String {
        let mut text = CONFIG_HEADER.to_string();
        for (key, entry) in &self.entries {
            let value = if previous {
                entry.previous.as_deref()
            } else {
                Some(entry.target.as_str()).filter(|value| *value != entry.before)
            };
            if let Some(value) = value {
                text.push_str(&format!("{key} = {value}\n"));
            }
        }
        text
    }
    fn owns_config(&self, bytes: &[u8]) -> bool {
        bytes == DISABLED.as_bytes()
            || bytes == self.config(false).as_bytes()
            || (self.phase == Phase::Applying && bytes == self.config(true).as_bytes())
    }
}

pub type AtomicWrite<'a> = dyn Fn(&Path, &[u8], u32) -> Result<()> + 'a;
pub struct Managed<'a> {
    pub state: &'a Path,
    pub config: &'a Path,
    pub atomic: &'a AtomicWrite<'a>,
}
impl Managed<'_> {
    fn load(&self) -> Result<(Option<Vec<u8>>, Option<Snapshot>)> {
        safe_path(self.state)?;
        safe_path(self.config)?;
        let bytes = optional_file(self.state)?;
        let snapshot = bytes.as_deref().map(Snapshot::parse).transpose()?;
        Ok((bytes, snapshot))
    }
    pub fn status(&self, kernel: &dyn Kernel) -> Vec<String> {
        let cc = current(kernel, CONGESTION);
        let mtu = current(kernel, MTU_PROBING);
        let available = available(kernel);
        let display = |value: &Result<String>| {
            value
                .as_deref()
                .unwrap_or("未确认（读取失败或不支持）")
                .to_string()
        };
        let mut lines = vec![
            format!("当前 TCP 拥塞控制：{}", display(&cc)),
            format!(
                "内核支持算法：{}",
                available.map_or_else(|_| "未确认".into(), |values| values.join(" "))
            ),
            format!(
                "TCP MTU 探测：{}（0 关闭 / 1 黑洞检测后启用 / 2 总是探测）",
                display(&mtu)
            ),
        ];
        let ownership = (|| -> Result<&str> {
            let (_, snapshot) = self.load()?;
            let config = optional_file(self.config)?;
            match snapshot {
                None if config.is_none() => Ok("未启用受管设置"),
                None => Ok("冲突：同名持久文件无原值快照，保留原文件"),
                Some(snapshot) if snapshot.phase == Phase::Released && config.is_none() => {
                    Ok("已停用；升级不会重新覆盖，菜单可显式启用")
                }
                Some(snapshot) if snapshot.phase == Phase::Applying => {
                    Ok("UNKNOWN：有未完成事务，需先恢复受管原值")
                }
                Some(snapshot) => {
                    if config.as_deref() != Some(snapshot.config(false).as_bytes())
                        || snapshot.entries.iter().any(|(key, entry)| {
                            let value = if key == CONGESTION { &cc } else { &mtu };
                            value.as_deref().ok() != Some(entry.target.as_str())
                        })
                    {
                        Ok("冲突或未确认：运行参数/持久文件已变，保留人工修改")
                    } else {
                        Ok("受管：运行值与独立持久文件已核对")
                    }
                }
            }
        })();
        lines.push(format!(
            "管理状态：{}",
            ownership.unwrap_or("UNKNOWN：快照/路径不可验证，保留恢复证据")
        ));
        lines
    }

    /// Automatic install preserves already-managed choices and an explicit opt-out.
    pub fn apply(&self, kernel: &dyn Kernel, request: Request<'_>, automatic: bool) -> Report {
        let (old_bytes, snapshot) = match self.load() {
            Ok(value) => value,
            Err(error) => return Report::error(Outcome::Unknown, error),
        };
        if let Some(snapshot) = &snapshot {
            if snapshot.phase == Phase::Applying {
                let mut report = self.restore(kernel, false);
                if report.outcome != Outcome::Unknown {
                    report.outcome = Outcome::Degraded;
                }
                report
                    .messages
                    .insert(0, "发现未完成事务；本次仅恢复，不重复应用。".into());
                return report;
            }
            if snapshot.phase == Phase::Released && automatic {
                return Report::new(
                    Outcome::Confirmed,
                    "网络设置已停用；保留人工选择。可在 pg 参数菜单显式应用推荐。",
                );
            }
            if snapshot.phase == Phase::Applied {
                match self.consistent(kernel, snapshot) {
                    Ok(true) if automatic => {
                        return Report::new(
                            Outcome::Confirmed,
                            "保留已有受管网络设置和首次原值；升级没有改写算法。",
                        );
                    }
                    Ok(true) => {}
                    _ => {
                        let mut report = self.restore(kernel, false);
                        if report.outcome != Outcome::Unknown {
                            report.outcome = Outcome::Degraded;
                        }
                        report.messages.insert(
                            0,
                            "检测到人工修改或无法确认的状态；本次停用自动管理，不覆盖冲突。".into(),
                        );
                        return report;
                    }
                }
            }
        }
        let existing_config = match optional_file(self.config) {
            Ok(value) => value,
            Err(error) => return Report::error(Outcome::Degraded, error),
        };
        if existing_config.is_some() && snapshot.as_ref().is_none_or(|s| s.phase == Phase::Released)
        {
            return Report::new(
                Outcome::Degraded,
                "同名 sysctl 持久文件不是本模块所有；没有覆盖或更改运行参数。",
            );
        }
        let mut notes = Vec::new();
        let desired = match self.plan(kernel, request, &mut notes) {
            Ok(value) => value,
            Err(error) => return Report::error(Outcome::Degraded, error),
        };
        let mut entries = snapshot.map_or_else(BTreeMap::new, |s| s.entries);
        for entry in entries.values_mut() {
            entry.previous = Some(entry.target.clone());
        }
        for (key, target) in desired {
            let before = match current(kernel, &key) {
                Ok(value) => value,
                Err(error) => {
                    notes.push(format!("{key} 不支持或无法读取：{error}"));
                    continue;
                }
            };
            if let Some(entry) = entries.get_mut(&key) {
                entry.target = target;
            } else if before != target {
                entries.insert(
                    key,
                    Entry {
                        before,
                        target,
                        previous: None,
                    },
                );
            }
        }
        if entries.is_empty() {
            let mut report = Report::new(
                if notes.is_empty() {
                    Outcome::Confirmed
                } else {
                    Outcome::Degraded
                },
                "没有需要更改的网络参数；已有 BBR/MTU 探测设置保持原样，未纳管。",
            );
            report.messages.extend(notes);
            return report;
        }
        let pending = Snapshot {
            phase: Phase::Applying,
            entries,
        };
        let pending_bytes = pending.encode();
        if let Err(error) = self.replace(
            self.state,
            old_bytes.as_deref(),
            pending_bytes.as_bytes(),
            0o600,
        ) {
            return Report::error(
                Outcome::Unknown,
                format!("原值快照持久化未确认；未开始修改运行参数：{error}"),
            );
        }
        let apply = (|| -> Result<()> {
            if let Some(bytes) = &existing_config {
                self.replace(self.config, Some(bytes), DISABLED.as_bytes(), 0o644)?;
            }
            for (key, entry) in &pending.entries {
                let expected = entry.previous.as_deref().unwrap_or(&entry.before);
                let value = current(kernel, key)?;
                if value != expected {
                    return Err(format!("{key} 在应用前发生变化，拒绝覆盖").into());
                }
                if value != entry.target {
                    write_verified(kernel, key, &entry.target)?;
                }
            }
            let applied = Snapshot {
                phase: Phase::Applied,
                entries: pending
                    .entries
                    .iter()
                    .filter(|(_, e)| e.before != e.target)
                    .map(|(key, e)| {
                        (
                            key.clone(),
                            Entry {
                                before: e.before.clone(),
                                target: e.target.clone(),
                                previous: None,
                            },
                        )
                    })
                    .collect(),
            };
            let expected = existing_config.as_ref().map(|_| DISABLED.as_bytes());
            if applied.entries.is_empty() {
                if let Some(bytes) = expected {
                    self.remove(self.config, bytes)?;
                }
                self.replace(
                    self.state,
                    Some(pending_bytes.as_bytes()),
                    Snapshot::released().encode().as_bytes(),
                    0o600,
                )?;
            } else {
                self.replace(
                    self.config,
                    expected,
                    applied.config(false).as_bytes(),
                    0o644,
                )?;
                self.replace(
                    self.state,
                    Some(pending_bytes.as_bytes()),
                    applied.encode().as_bytes(),
                    0o600,
                )?;
            }
            Ok(())
        })();
        if let Err(error) = apply {
            let mut report = self.restore(kernel, false);
            if report.outcome != Outcome::Unknown {
                report.outcome = Outcome::Degraded;
            }
            report
                .messages
                .insert(0, format!("网络设置未应用完成：{error}。已尝试条件回退。"));
            report.messages.extend(notes);
            return report;
        }
        let mut report = Report::new(
            if notes.is_empty() {
                Outcome::Confirmed
            } else {
                Outcome::Degraded
            },
            "请求值已写入并读回；仅独立 PassGo sysctl 文件持久化，其他持久配置未改动。",
        );
        report.messages.extend(notes);
        report
            .messages
            .push("重启时其他 sysctl 文件可能覆盖这些值；重启后的最终值需重新查看。".into());
        report
    }

    fn consistent(&self, kernel: &dyn Kernel, snapshot: &Snapshot) -> Result<bool> {
        if optional_file(self.config)?.as_deref() != Some(snapshot.config(false).as_bytes()) {
            return Ok(false);
        }
        for (key, entry) in &snapshot.entries {
            if current(kernel, key)? != entry.target {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn plan(
        &self,
        kernel: &dyn Kernel,
        request: Request<'_>,
        notes: &mut Vec<String>,
    ) -> Result<BTreeMap<String, String>> {
        let mut desired = BTreeMap::new();
        match request {
            Request::Recommended => {
                match current(kernel, CONGESTION) {
                    Ok(value) if matches!(value.as_str(), "bbr" | "bbr2" | "bbr3") => {}
                    Ok(_) => match supported(kernel, "bbr", true) {
                        Ok(()) => {
                            desired.insert(CONGESTION.into(), "bbr".into());
                        }
                        Err(error) => notes.push(format!("TCP BBR 未启用：{error}；保留原算法。")),
                    },
                    Err(error) => notes.push(format!("TCP 拥塞控制未确认：{error}")),
                }
                match current(kernel, MTU_PROBING) {
                    Ok(value) if value == "0" => {
                        desired.insert(MTU_PROBING.into(), "1".into());
                    }
                    Ok(_) => {}
                    Err(error) => notes.push(format!("MTU 探测未确认：{error}")),
                }
            }
            Request::Congestion(value) => {
                validate_value(CONGESTION, value)?;
                supported(kernel, value, value == "bbr")?;
                desired.insert(CONGESTION.into(), value.into());
            }
            Request::MtuProbing(value) => {
                validate_value(MTU_PROBING, value)?;
                desired.insert(MTU_PROBING.into(), value.into());
            }
        }
        Ok(desired)
    }

    /// Restore only values still matching this transaction; never reload all sysctls.
    pub fn restore(&self, kernel: &dyn Kernel, uninstall: bool) -> Report {
        let (bytes, snapshot) = match self.load() {
            Ok(value) => value,
            Err(error) => return Report::error(Outcome::Unknown, error),
        };
        let Some(mut snapshot) = snapshot else {
            return match optional_file(self.config) {
                Ok(None) => Report::new(Outcome::Confirmed, "没有受管网络原值需要恢复。"),
                Ok(Some(_)) => Report::new(
                    Outcome::Degraded,
                    "同名持久文件没有受管快照；保留文件及运行参数。",
                ),
                Err(error) => Report::error(Outcome::Unknown, error),
            };
        };
        let bytes = bytes.expect("snapshot has encoded bytes");
        if snapshot.phase == Phase::Released {
            if uninstall && let Err(error) = self.remove(self.state, &bytes) {
                return Report::error(Outcome::Unknown, error);
            }
            return Report::new(Outcome::Confirmed, "网络管理已停用；没有更改运行参数。");
        }
        snapshot.phase = Phase::Applying;
        let pending = snapshot.encode();
        if let Err(error) = self.replace(self.state, Some(&bytes), pending.as_bytes(), 0o600) {
            return Report::error(
                Outcome::Unknown,
                format!("恢复记录无法持久化；原值证据保留：{error}"),
            );
        }
        let mut report = Report::new(
            Outcome::Confirmed,
            "撤销受管网络设置；仅恢复仍等于模块所设值的运行参数。",
        );
        let config = match optional_file(self.config) {
            Ok(value) => value,
            Err(error) => return Report::error(Outcome::Unknown, error),
        };
        let owned = config
            .as_deref()
            .is_some_and(|value| snapshot.owns_config(value));
        if owned {
            if let Err(error) =
                self.replace(self.config, config.as_deref(), DISABLED.as_bytes(), 0o644)
            {
                return Report::error(
                    Outcome::Unknown,
                    format!("持久设置停用未确认，保留原值快照：{error}"),
                );
            }
        } else if config.is_some() {
            report.outcome = Outcome::Degraded;
            report
                .messages
                .push("持久文件已被人工修改；保留该文件，未声称恢复用户的持久配置。".into());
        }
        for (key, entry) in snapshot.entries.iter().rev() {
            let result = (|| -> Result<()> {
                let value = current(kernel, key)?;
                if value == entry.before {
                    return Ok(());
                }
                if value == entry.target || entry.previous.as_deref() == Some(value.as_str()) {
                    write_verified(kernel, key, &entry.before)?;
                    report
                        .messages
                        .push(format!("{key} 运行值恢复为 {}。", entry.before));
                } else {
                    report.messages.push(format!(
                        "{key} 当前为 {value}，属于后续修改；保留，不恢复为 {}。",
                        entry.before
                    ));
                }
                Ok(())
            })();
            if let Err(error) = result {
                report.outcome = Outcome::Unknown;
                report.messages.push(format!("{key} 回退未确认：{error}"));
            }
        }
        if report.outcome == Outcome::Unknown {
            report
                .messages
                .push("回退未完整确认；原值快照/恢复证据保留，请排查后重试恢复。".into());
            return report;
        }
        let cleanup = (|| -> Result<()> {
            if owned {
                self.remove(self.config, DISABLED.as_bytes())?;
            }
            if uninstall {
                self.remove(self.state, pending.as_bytes())?;
            } else {
                self.replace(
                    self.state,
                    Some(pending.as_bytes()),
                    Snapshot::released().encode().as_bytes(),
                    0o600,
                )?;
            }
            Ok(())
        })();
        if let Err(error) = cleanup {
            report.outcome = Outcome::Unknown;
            report
                .messages
                .push(format!("恢复后的受管文件清理未确认；快照证据保留：{error}"));
        } else {
            report.messages.push("自有持久文件已删除；原值快照已清除（菜单恢复保留停用标记）。其他 sysctl 文件始终保留，未重新加载。".into());
        }
        report
    }

    fn replace(&self, path: &Path, expected: Option<&[u8]>, bytes: &[u8], mode: u32) -> Result<()> {
        safe_path(path)?;
        if optional_file(path)?.as_deref() != expected {
            return Err("受管网络文件在操作期间改变，拒绝覆盖".into());
        }
        let parent = path.parent().ok_or("network path parent missing")?;
        fs::create_dir_all(parent)?;
        safe_path(path)?;
        if expected.is_some() {
            return (self.atomic)(path, bytes, mode);
        }
        // An exclusive hard link publishes a new file atomically without replacing
        // an administrator's concurrently-created file of the same name.
        let temporary = parent.join(format!(
            ".passgo-network-{}-{}",
            std::process::id(),
            TEMPORARY.fetch_add(1, Ordering::Relaxed)
        ));
        let guard = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        drop(guard);
        let result = (|| -> Result<()> {
            (self.atomic)(&temporary, bytes, mode)?;
            fs::hard_link(&temporary, path)?;
            sync_parent(parent)
        })();
        let _ = fs::remove_file(temporary);
        result
    }
    fn remove(&self, path: &Path, expected: &[u8]) -> Result<()> {
        safe_path(path)?;
        if optional_file(path)?.as_deref() != Some(expected) {
            return Err("受管网络文件在清理前改变，拒绝删除".into());
        }
        fs::remove_file(path)?;
        sync_parent(path.parent().ok_or("network path parent missing")?)
    }
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
fn validate_value(key: &str, value: &str) -> Result<()> {
    if match key {
        CONGESTION => token(value),
        MTU_PROBING => matches!(value, "0" | "1" | "2"),
        _ => false,
    } {
        Ok(())
    } else {
        Err("网络参数/值无效；TCP 算法须为内核支持名称，MTU 探测只能为 0/1/2".into())
    }
}
fn current(kernel: &dyn Kernel, key: &str) -> Result<String> {
    let value = kernel.read(key)?.trim().to_string();
    validate_value(key, &value)?;
    Ok(value)
}
fn available(kernel: &dyn Kernel) -> Result<Vec<String>> {
    let text = kernel.read(AVAILABLE)?;
    if text.len() > MAX_FILE as usize {
        return Err("内核算法列表超限".into());
    }
    let values: Vec<_> = text.split_whitespace().map(str::to_string).collect();
    if values.is_empty() || values.len() > 64 || values.iter().any(|value| !token(value)) {
        return Err("内核算法列表无效".into());
    }
    Ok(values)
}
fn supported(kernel: &dyn Kernel, algorithm: &str, load: bool) -> Result<()> {
    if available(kernel)?.iter().any(|value| value == algorithm) {
        return Ok(());
    }
    if load {
        kernel.load_bbr()?;
        if available(kernel)?.iter().any(|value| value == algorithm) {
            return Ok(());
        }
    }
    Err(format!("内核不支持 {algorithm}；未安装内核或替换模块").into())
}
fn write_verified(kernel: &dyn Kernel, key: &str, value: &str) -> Result<()> {
    validate_value(key, value)?;
    kernel.write(key, value)?;
    if current(kernel, key)? != value {
        return Err("sysctl 写后读回不匹配".into());
    }
    Ok(())
}
fn safe_path(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("网络受管路径含符号链接，拒绝操作".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn optional_file(path: &Path) -> Result<Option<Vec<u8>>> {
    safe_path(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file() || metadata.len() > MAX_FILE {
        return Err("网络受管文件不是普通文件或过大".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("网络受管文件读取超限".into());
    }
    Ok(Some(bytes))
}
fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
