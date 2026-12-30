//! Pure presentation of reason-coded local diagnostics. No I/O or runtime state.
//! Raw records remain available separately for troubleshooting and correlation.

fn field<'a>(message: &'a str, key: &str) -> Option<&'a str> {
    message.split_whitespace().find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name == key).then_some(value)
    })
}

pub fn stage_label(stage: &str) -> &'static str {
    match stage {
        "process" => "创建核心进程",
        "environment" => "检查运行环境",
        "runtime-build" => "创建运行环境",
        "config-path" => "查找配置文件",
        "config-load" => "读取并检查配置",
        "gateway-policy" => "检查网关与 DNS 设置",
        "listener-bind" | "server-bind" => "绑定监听端口",
        "proxy-listener" => "运行本机代理入口",
        "dns-listener" => "运行 DNS 服务",
        "control-listener" => "运行本机控制服务",
        "tun-start" => "启动虚拟网卡",
        "runtime" | "tasks-started" => "运行核心服务",
        _ => "初始化服务",
    }
}

fn failure_hint(message: &str) -> &'static str {
    match field(message, "kind") {
        Some("AddrInUse") => "端口已被占用，请关闭冲突程序或修改监听端口",
        Some("PermissionDenied") => "权限不足，请检查文件访问权限和系统 VPN 授权",
        Some("NotFound") => "所需文件或设备不存在，请检查配置和安装文件",
        Some("AddrNotAvailable") => "监听地址当前不可用，请检查网卡和绑定地址",
        Some("OutOfMemory") => "可用内存不足，请减少资源占用后重试",
        Some("TimedOut") => "操作超时，请检查系统和网络状态",
        Some("InvalidData" | "InvalidInput") => "配置或数据无效，请检查对应设置",
        _ => match field(message, "reason") {
            Some("config" | "config_field") => "配置检查未通过，请检查对应设置后重新启动",
            Some("rules_invalid") => "规则数据无效，请更新规则文件后重试",
            Some("tls_certificate_or_key_invalid") => "证书或私钥无效，请检查证书配置",
            Some("cancelled") => "操作已取消",
            _ => "服务未能完成运行，请展开技术详情查看错误阶段和错误码",
        },
    }
}

/// Bounded, value-free everyday summary. Unknown diagnostics keep their raw
/// record in the caller's detail view; never reflect arbitrary parameters here.
pub fn summary(message: &str) -> String {
    let code = message.split_whitespace().next().unwrap_or("");
    match code {
        "STARTUP_STAGE" => format!("正在{}", stage_label(field(message, "stage").unwrap_or(""))),
        "STARTUP_FAILED" => format!(
            "核心启动或运行失败 · {}：{}",
            stage_label(
                field(message, "task")
                    .or_else(|| field(message, "stage"))
                    .unwrap_or("")
            ),
            failure_hint(message)
        ),
        "DAEMON_STARTED" => "核心任务已启动，正在等待就绪确认".into(),
        "DAEMON_READY" => "核心已就绪，正在监听连接".into(),
        "DAEMON_STOPPED" => "核心已正常停止".into(),
        "NETWORK_MONITOR_READY" => "网络变化监视已就绪".into(),
        "NETWORK_CHANGED" => "检测到网络变化，核心已更新网络状态".into(),
        "CONFIGURATION_APPLIED" => "配置已应用".into(),
        "LIFECYCLE_CHANGED" => "核心运行状态已更新".into(),
        "PLATFORM_CONFIRMED" => "系统网络接管已确认".into(),
        "MEMORY_CACHE_RELEASED" => "可回收缓存已释放".into(),
        "MEMORY_PRESSURE_NORMAL" => "内存压力已恢复正常".into(),
        "MEMORY_PRESSURE_APPLIED" => "内存紧张，核心已收紧资源使用".into(),
        "SUBSCRIPTION_APPLIED" => "订阅已更新并应用".into(),
        "RULES_UPDATED" => "规则已更新".into(),
        "DNS_CACHE_CLEARED" => "DNS 缓存已清理".into(),
        "DNS_CAPACITY" => "DNS 缓存容量不足，请查看资源设置".into(),
        "DNS_UNAVAILABLE" | "DNS" | "OPEN_DNS" => "域名解析失败，请检查 DNS 设置和网络状态".into(),
        "DNS_CANCELLED" => "域名解析已取消".into(),
        "OPEN_FAKE_IP_MISSING" => "虚拟地址已失效，请重新打开连接或刷新应用的 DNS 缓存".into(),
        "DENIED" | "OPEN_DENIED" => "连接已被访问策略拒绝".into(),
        "DEVICE_LIMIT" | "GLOBAL_LIMIT" | "OPEN_DEVICE_LIMIT" | "OPEN_GLOBAL_LIMIT" | "LIMIT"
        | "OPEN_LIMIT" => "资源或管理限额已达到，本次连接未建立".into(),
        "QUEUE_LIMIT" | "OPEN_QUEUE_LIMIT" => "等待队列已满，本次连接未建立".into(),
        "QUEUE_TIMEOUT" | "OPEN_QUEUE_TIMEOUT" => "等待资源超时，本次连接未建立".into(),
        "UDP_QUEUE_DROP" | "UDP_APP_DROP" => "数据报处理不及，已丢弃超出队列容量的数据包".into(),
        "UDP_TOO_LARGE" | "UDP_PAYLOAD_EXCEEDED" => "数据报超过当前路径支持的大小，已丢弃".into(),
        "UDP_SEND_FAILED" => "数据报发送失败，请检查网络和目标服务".into(),
        "UDP_PATH" => "数据报通道状态已更新".into(),
        "DOWNLOAD_STARTED" => "开始下载更新数据".into(),
        "DOWNLOAD_PROGRESS" => "正在下载更新数据".into(),
        "DOWNLOAD_COMPLETE" => "更新数据下载完成".into(),
        "DOWNLOAD_RETRY" => "下载暂未完成，正在按下载策略重试".into(),
        "DOWNLOAD_FAILED" => "更新数据下载失败，请检查网络和来源设置".into(),
        "ANCHOR_REATTACHED" => "原连接已按协议恢复".into(),
        "LOG_CAPACITY" => "日志处理不及，部分重复记录已省略".into(),
        "OPENED" => "连接已建立".into(),
        "COMPLETED" => "连接已完成".into(),
        "CANCELLED" | "CANCEL_REQUESTED" | "OPEN_CANCELLED" => "连接已取消".into(),
        "OPEN_AUTH" | "AUTH" => "身份验证未通过，请检查设备凭据和服务器授权".into(),
        "OPEN_TLS" | "TLS" => "安全连接验证失败，请检查证书和系统时间".into(),
        "OPEN_TRANSPORT_CLOSED" | "TRANSPORT_CLOSED" => {
            "连接通道已关闭，请检查网络和服务器状态".into()
        }
        "OPEN_CAPABILITY" | "CAPABILITY" => "当前节点不支持所需的连接方式，请检查节点配置".into(),
        "OPEN_DIAL" | "DIAL" => match field(message, "cause") {
            Some("connection-refused") => "目标拒绝连接，请检查目标服务是否启动".into(),
            Some("network-unreachable" | "host-unreachable") => {
                "目标网络不可达，请检查网络连接和路由设置".into()
            }
            Some("permission-denied") => "系统拒绝网络访问，请检查应用权限和防火墙设置".into(),
            _ => "无法连接目标，请检查网络或目标服务".into(),
        },
        "TIMEOUT" | "OPEN_TIMEOUT" => "连接超时，请检查网络和目标服务".into(),
        _ if code.starts_with("ANCHOR_RECOVERY_") => "连接恢复未完成，请查看技术详情".into(),
        _ => "程序诊断信息，请查看技术详情".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_failures_show_stage_and_action_without_reflecting_values() {
        let text = summary(
            "STARTUP_FAILED stage=runtime task=control-listener reason=io kind=AddrInUse os_code=98",
        );
        assert!(text.contains("本机控制服务"));
        assert!(text.contains("端口已被占用"));
        assert!(!text.contains("os_code"));
        let text = summary(
            "STARTUP_FAILED stage=config-load reason=config_field field=nodes detail=https://user:secret@private.invalid",
        );
        assert!(text.contains("配置检查未通过"));
        assert!(!text.contains("secret"));
        assert_eq!(
            summary("NEW_CODE value=secret"),
            "程序诊断信息，请查看技术详情"
        );
        assert!(
            summary("OPEN_DIAL cause=connection-refused os_error=10061").contains("目标拒绝连接")
        );
        assert!(summary("OPEN_TLS cause=TLS detail=secret").contains("证书"));
    }
}
