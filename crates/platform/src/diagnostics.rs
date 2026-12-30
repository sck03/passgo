//! Bounded process diagnostics survive failed starts and released engine handles.
//! Only fixed catalogue text and numeric OS codes cross the platform boundary.
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const CAPACITY: usize = 32768;
const MAX_RECORDS: usize = 64;
const MAX_ATTEMPTS: usize = 8;

#[derive(Clone)]
struct Event {
    attempt: u64,
    sequence: u64,
    at_ms: u64,
    code: u32,
    os_code: i32,
    reason: &'static str,
}
struct Journal {
    next: u64,
    sequence: u64,
    attempts: VecDeque<u64>,
    events: VecDeque<Event>,
}
impl Journal {
    fn new() -> Self {
        Self {
            next: millis(),
            sequence: 0,
            attempts: VecDeque::new(),
            events: VecDeque::new(),
        }
    }
    fn begin(&mut self) -> u64 {
        self.next = self.next.saturating_add(1);
        let attempt = self.next;
        if self.attempts.len() == MAX_ATTEMPTS {
            self.attempts.pop_front();
        }
        self.attempts.push_back(attempt);
        self.record(attempt, 1, 0, "");
        attempt
    }
    fn record(&mut self, attempt: u64, code: u32, os_code: i32, reason: &'static str) -> bool {
        if !self.attempts.contains(&attempt) || catalogue(code).is_none() {
            return false;
        }
        self.sequence = self.sequence.saturating_add(1);
        if self.events.len() == MAX_RECORDS {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            attempt,
            sequence: self.sequence,
            at_ms: millis(),
            code,
            os_code,
            reason,
        });
        true
    }
    fn snapshot(&self) -> Vec<u8> {
        let records: Vec<_> = self.events.iter().map(|event| {
            let (code, stage, level, summary) = catalogue(event.code).expect("validated diagnostic code");
            let summary = reason_summary(event.reason).unwrap_or(summary);
            serde_json::json!({"attempt":event.attempt,"sequence":event.sequence,"at_ms":event.at_ms,
                "code":code,"stage":stage,"level":level,"summary":summary,
                "os_code":event.os_code,"reason":event.reason})
        }).collect();
        serde_json::to_vec(&serde_json::json!({"version":1,"attempt":self.attempts.back().copied().unwrap_or(0),"records":records}))
            .expect("fixed diagnostic schema")
    }
}
fn millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis().min(i64::MAX as u128 - 1) as u64)
}
static JOURNAL: LazyLock<Mutex<Journal>> = LazyLock::new(|| Mutex::new(Journal::new()));
pub(super) fn begin() -> u64 {
    JOURNAL.lock().unwrap_or_else(|p| p.into_inner()).begin()
}
pub(super) fn valid(attempt: u64) -> bool {
    JOURNAL
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .attempts
        .contains(&attempt)
}
pub(super) fn record(attempt: u64, code: u32, os_code: i32) -> bool {
    JOURNAL
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record(attempt, code, os_code, "")
}
pub(super) fn failure(attempt: u64, code: u32, error: &passgo_core::Error) {
    let (os_code, reason) = match error {
        passgo_core::Error::Io(error) | passgo_core::Error::Dial(error) => (
            error.raw_os_error().unwrap_or(0),
            match error.kind() {
                std::io::ErrorKind::NotFound => "FILE_NOT_FOUND",
                std::io::ErrorKind::PermissionDenied => "PERMISSION_DENIED",
                std::io::ErrorKind::AddrInUse => "ADDRESS_IN_USE",
                std::io::ErrorKind::AddrNotAvailable => "ADDRESS_UNAVAILABLE",
                std::io::ErrorKind::InvalidData => "DATA_INVALID",
                std::io::ErrorKind::OutOfMemory => "OUT_OF_MEMORY",
                std::io::ErrorKind::TimedOut => "TIMED_OUT",
                _ => "IO",
            },
        ),
        passgo_core::Error::Config(reason)
            if reason.len() <= 64
                && reason
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') =>
        {
            (0, *reason)
        }
        passgo_core::Error::Config(_) | passgo_core::Error::ConfigField { .. } => {
            (0, "CONFIG_INVALID")
        }
        passgo_core::Error::Rules(_) => (0, "RULES_INVALID"),
        passgo_core::Error::Transport(_) => (0, "TRANSPORT_FAILED"),
        passgo_core::Error::Protocol(_) => (0, "PROTOCOL_FAILED"),
        passgo_core::Error::Cancelled => (0, "CANCELLED"),
    };
    JOURNAL
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record(attempt, code, os_code, reason);
}
pub(super) fn snapshot() -> Vec<u8> {
    JOURNAL.lock().unwrap_or_else(|p| p.into_inner()).snapshot()
}

fn reason_summary(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "FILE_NOT_FOUND" => "启动所需文件不存在，请检查已保存配置及其引用文件",
        "PERMISSION_DENIED" => "设备拒绝访问，请检查文件、端口或 VPN 权限",
        "ADDRESS_IN_USE" => "监听端口已被占用，请关闭冲突程序或调整监听端口",
        "ADDRESS_UNAVAILABLE" => "监听地址在本机不可用，请检查地址与网络设置",
        "DATA_INVALID" => "启动数据格式无效，请重新检查配置及依赖文件",
        "OUT_OF_MEMORY" => "设备可用内存不足，请释放资源后重试",
        "TIMED_OUT" => "启动步骤等待超时，请检查设备与系统服务状态",
        "CONFIG_INVALID" => "配置字段无效，请检查配置格式、字段取值与依赖文件",
        "RULES_INVALID" => "规则数据无法加载，请检查规则文件格式及完整性",
        "CANCELLED" => "本次操作已取消",
        _ => return None,
    })
}

// Public numeric event IDs are shared with passgo.h. Unknown IDs are rejected.
fn catalogue(id: u32) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    Some(match id {
        1 => (
            "START_REQUESTED",
            "prepare",
            "info",
            "收到连接请求，开始启动检查",
        ),
        2 => (
            "CREDENTIALS_FAILED",
            "credentials",
            "error",
            "无法读取节点凭据，请检查安全存储或重新保存凭据",
        ),
        3 => (
            "INPUT_INVALID",
            "prepare",
            "error",
            "启动参数无效，请重新选择配置",
        ),
        4 => (
            "CORE_BUSY",
            "prepare",
            "warning",
            "上一个核心仍在运行或释放资源，请稍后重试",
        ),
        5 => ("CONFIG_LOADING", "config", "info", "正在读取并检查配置"),
        6 => (
            "CONFIG_FAILED",
            "config",
            "error",
            "配置读取或检查失败，请检查配置格式、依赖文件及访问权限",
        ),
        7 => (
            "TUN_REQUIRED",
            "config",
            "error",
            "移动 VPN 需要启用 TUN，请检查入站与 TUN 配置",
        ),
        8 => (
            "IPV6_REQUIRED",
            "config",
            "error",
            "VPN 缺少 IPv6 设置，请补全双栈 TUN 配置",
        ),
        9 => (
            "DNS_REQUIRED",
            "config",
            "error",
            "VPN 需要启用 DNS 接管并配置 DNS 服务",
        ),
        10 => (
            "DNS_SETTINGS_FAILED",
            "config",
            "error",
            "无法生成 VPN DNS 设置，请检查双栈地址范围",
        ),
        11 => (
            "RUNTIME_BUILDING",
            "runtime",
            "info",
            "正在准备核心运行环境",
        ),
        12 => (
            "RUNTIME_FAILED",
            "runtime",
            "error",
            "无法创建核心运行环境，请检查设备资源",
        ),
        13 => ("CORE_BUILDING", "core", "info", "正在加载核心、身份与规则"),
        14 => (
            "CORE_FAILED",
            "core",
            "error",
            "核心初始化失败，请检查凭据、证书、规则及配置文件",
        ),
        15 => (
            "CONFIG_CHANGED",
            "config",
            "error",
            "启动期间配置已变化，请核对保存的配置后重新连接",
        ),
        16 => (
            "PACKET_PORT_FAILED",
            "packet",
            "error",
            "无法创建核心包通道，请检查 TUN 设置和资源预算",
        ),
        17 => (
            "LISTENERS_BINDING",
            "listener",
            "info",
            "正在准备本机代理入口",
        ),
        18 => (
            "LISTENER_BIND_FAILED",
            "listener",
            "error",
            "本机代理入口绑定失败，请检查端口占用和访问权限",
        ),
        19 => ("CORE_READY", "core", "info", "核心已就绪，正在建立系统 VPN"),
        20 => (
            "VPN_CONFIGURING",
            "vpn",
            "info",
            "正在应用系统 VPN 地址、路由与 DNS",
        ),
        21 => (
            "VPN_SETTINGS_FAILED",
            "vpn",
            "error",
            "系统 VPN 设置失败，请检查 VPN 授权及应用接管范围",
        ),
        22 => (
            "VPN_PERMISSION_DENIED",
            "vpn",
            "error",
            "VPN 授权未通过或已撤销，请重新授权",
        ),
        23 => ("VPN_READY", "vpn", "info", "VPN 已启动，包通道已就绪"),
        24 => (
            "PACKET_INPUT_FAILED",
            "packet-input",
            "error",
            "VPN 读取或核心包入口异常，连接已停止",
        ),
        25 => (
            "PACKET_OUTPUT_FAILED",
            "packet-output",
            "error",
            "VPN 写入或核心包出口异常，连接已停止",
        ),
        26 => (
            "CORE_PACKET_FAILED",
            "packet",
            "error",
            "核心包处理任务异常退出，连接已停止",
        ),
        27 => (
            "CORE_LISTENER_FAILED",
            "listener",
            "error",
            "本机代理服务异常退出，连接已停止",
        ),
        28 => (
            "STOP_REQUESTED",
            "stop",
            "info",
            "正在关闭 VPN 并释放核心资源",
        ),
        29 => ("STOPPED", "stop", "info", "VPN 已关闭，核心资源已释放"),
        30 => (
            "STOP_DRAINING",
            "stop",
            "warning",
            "VPN 已关闭，核心仍在等待在途任务释放资源",
        ),
        31 => (
            "STOP_FAILED",
            "stop",
            "warning",
            "VPN 已关闭，核心停止结果待核对",
        ),
        32 => (
            "VPN_RELEASE_FAILED",
            "stop",
            "warning",
            "VPN 或网络监听释放结果待核对",
        ),
        33 => ("START_CANCELLED", "stop", "info", "本次连接已取消"),
        34 => (
            "START_PANIC",
            "core",
            "error",
            "核心启动发生内部异常，请查看技术信息并报告问题",
        ),
        35 => (
            "VPN_LAUNCH_FAILED",
            "vpn",
            "error",
            "系统未能启动 VPN，请检查系统授权、签名与配置权限",
        ),
        36 => (
            "VPN_SETTINGS_READING",
            "vpn",
            "info",
            "正在读取系统 VPN 设置",
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn journal_is_bounded_and_rejects_unknown_or_expired_attempts() {
        let mut journal = Journal::new();
        let first = journal.begin();
        assert!(!journal.record(first, u32::MAX, 0, ""));
        for _ in 0..MAX_RECORDS * 3 {
            assert!(journal.record(first, 14, i32::MIN, "CONFIG_INVALID"));
        }
        assert_eq!(journal.events.len(), MAX_RECORDS);
        assert!(journal.snapshot().len() < CAPACITY);
        for _ in 0..MAX_ATTEMPTS {
            journal.begin();
        }
        assert!(!journal.record(first, 24, 0, ""));
        assert!(!journal.record(0, 24, 0, ""));
        let value: serde_json::Value =
            serde_json::from_slice(&journal.snapshot()).expect("diagnostics");
        assert_eq!(value["version"], 1);
        assert_eq!(value["attempt"], journal.next);
    }
    #[test]
    fn every_catalogue_event_fits_the_public_buffer_at_maximum_history() {
        const REASON: &str = "XXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX";
        for code in 1..=36 {
            let mut journal = Journal::new();
            let attempt = journal.begin();
            journal.sequence = u64::MAX;
            for _ in 0..MAX_RECORDS {
                assert!(journal.record(attempt, code, i32::MIN, REASON));
            }
            assert!(
                journal.snapshot().len() < CAPACITY,
                "catalogue event {code}"
            );
        }
    }
}
