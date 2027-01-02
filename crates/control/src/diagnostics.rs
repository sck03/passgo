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

fn setup_stage(message: &str) -> &'static str {
    match field(message, "stage") {
        Some("pool-wait") => "等待连接池",
        Some("reuse") => "复用连接",
        Some("tls-config") => "准备证书",
        Some("resolve") => "解析节点地址",
        Some("handshake") => "安全握手",
        Some("http-setup") => "建立 HTTP 承载",
        Some("capabilities") => "首次协商节点能力",
        Some("capabilities-refresh") => "刷新节点能力",
        _ => "准备节点连接",
    }
}

// Opening failures have an OPEN_ prefix. The compact event ring may omit
// stage, route and socket details even when the process log includes them.
fn transfer_failure(message: &str) -> &'static str {
    let cause = field(message, "cause");
    match (field(message, "kind"), cause) {
        (Some("UDP"), Some("connection-refused")) => "UDP 数据转发失败，目标拒绝接收",
        (Some("UDP"), _) => "UDP 数据转发失败",
        (Some("TCP"), Some("connection-reset")) => "TCP 连接在传输中被重置",
        (Some("TCP"), Some("broken-pipe")) => "写入 TCP 数据时连接已关闭，未完成传输",
        (_, Some("connection-reset")) => "连接在传输中被重置",
        (_, Some("broken-pipe")) => "写入数据时连接已关闭，未完成传输",
        (_, Some("connection-aborted")) => "连接在传输中被中止",
        (_, Some("timeout")) => "传输超时",
        (_, None | Some("DIAL")) if field(message, "route") == Some("PROXY") => {
            "代理连接在收发数据时中断，请用请求编号核对 VPS 日志"
        }
        _ => "传输中断，请查看技术详情",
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
        "SETUP_TIMEOUT" => format!("{}超时", setup_stage(message)),
        "SETUP_UNAVAILABLE" => format!("节点连接不可用，失败阶段为{}", setup_stage(message)),
        "DIAL" | "FORWARD_IO" | "TRANSPORT_IO" | "TRANSPORT_FAILED" => {
            transfer_failure(message).into()
        }
        "FLOW_AFTER_SETUP" => match field(message, "outcome") {
            Some("opened") => "准备曾失败，连接随后已建立",
            Some("completed") => "准备曾失败，连接已正常结束",
            Some("cancelled") => "准备曾失败，连接已取消",
            _ => "准备曾失败，结果未知",
        }
        .into(),
        "OPEN_DIAL" => match (field(message, "stage"), field(message, "cause")) {
            (Some("download-bind"), _) => "下行通道绑定失败，请查看技术详情".into(),
            (Some("node-connect"), _) => "连接代理节点失败，请检查节点和网络状态".into(),
            (_, Some("connection-refused")) => "目标拒绝连接，请检查目标服务是否启动".into(),
            (_, Some("network-unreachable" | "host-unreachable")) => {
                "目标网络不可达，请检查网络连接和路由设置".into()
            }
            (_, Some("permission-denied")) => "系统拒绝网络访问，请检查应用权限和防火墙设置".into(),
            (Some("target-open"), _) => "服务端连接目标失败，请用请求编号核对 VPS 日志".into(),
            _ => "无法连接目标，请检查网络或目标服务".into(),
        },
        "EXPIRED" | "OPEN_EXPIRED" => match (field(message, "stage"), field(message, "cause")) {
            (Some("cancel" | "cancelled"), _)
            | (_, Some("cancelled" | "canceled" | "CANCELLED")) => "请求已取消".into(),
            (Some("recovery" | "attach" | "resume"), _) => "连接恢复期限已过".into(),
            (Some("probe" | "url-test" | "urltest"), _) => "探测期限已过".into(),
            (
                Some(
                    "target-open" | "direct-connect" | "node-connect" | "handshake" | "open"
                    | "download-bind",
                ),
                _,
            ) => "建立连接的期限已过".into(),
            _ if code == "OPEN_EXPIRED" => "建立连接的期限已过".into(),
            _ => "请求期限已过，请查看技术详情".into(),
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
    fn expired_uses_the_reported_stage_and_never_guesses_recovery() {
        for (message, expected) in [
            ("EXPIRED", "请求期限"),
            ("EXPIRED stage=forward", "请求期限"),
            ("EXPIRED stage=recovery", "恢复期限"),
            ("EXPIRED stage=recovery cause=cancelled", "已取消"),
            ("EXPIRED stage=probe", "探测期限"),
            ("OPEN_EXPIRED", "建立连接"),
        ] {
            assert!(summary(message).contains(expected), "{message}");
        }
    }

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

    #[test]
    fn transfer_errors_do_not_imply_an_open_failure_or_an_unreported_reset() {
        for (message, expected) in [
            (
                "DIAL side=server kind=TCP stage=forward cause=connection-reset os_error=104",
                "TCP 连接在传输中被重置",
            ),
            (
                "DIAL cause=broken-pipe kind=TCP stage=forward route=PROXY",
                "写入 TCP 数据时连接已关闭",
            ),
            (
                "DIAL cause=connection-refused stage=forward kind=UDP",
                "UDP 数据转发失败",
            ),
            (
                "DIAL stage=forward route=PROXY kind=TCP trace=private",
                "请求编号",
            ),
            ("DIAL", "传输中断"),
        ] {
            let text = summary(message);
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains("无法连接目标") && !text.contains("private"));
            if !message.contains("cause=connection-reset") {
                assert!(!text.contains("重置"));
            }
        }
        assert!(summary("OPEN_DIAL cause=DIAL stage=target-open").contains("服务端连接目标失败"));
        assert!(summary("OPEN_DIAL stage=download-bind").contains("下行通道"));
    }

    #[test]
    fn setup_summaries_distinguish_pool_wait_and_both_capability_stages() {
        for (stage, label) in [
            ("pool-wait", "等待连接池"),
            ("reuse", "复用连接"),
            ("capabilities", "首次协商"),
            ("capabilities-refresh", "刷新节点能力"),
        ] {
            let text = summary(&format!(
                "SETUP_TIMEOUT carrier=H2 stage={stage} trace=private"
            ));
            assert!(text.contains(label) && text.contains("超时"), "{text}");
            assert!(!text.contains("private"));
        }
        let text = summary("SETUP_UNAVAILABLE stage=http-setup");
        assert!(text.contains("HTTP") && text.contains("不可用"));
        assert!(!text.contains("超时"));
        assert_eq!(summary("SETUP_TIMEOUT stage=private"), "准备节点连接超时");
    }
}
