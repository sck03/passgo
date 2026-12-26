use passgo_control::Snapshot;
fn quota(n: usize) -> String {
    if n == 0 {
        "未设置".into()
    } else {
        n.to_string()
    }
}
pub(super) fn describe(s: &Snapshot) -> String {
    let backpressure = s.backpressure.as_ref().map_or_else(
        || "背压累计尚未主动读取；打开诊断可读取当前计数。".into(),
        |p| format!("背压采样时间：{}\n上次主动读取的背压累计：预算等待 {} μs；承载提交 {} μs；TCP 窗口 {} μs；本地待写 {} μs；实际写入 {} B；待写高水位 {} B。累计等待可能重叠，不能相加。",
            p.sampled_at.as_deref().unwrap_or("未知"), p.budget_wait_micros,
            p.transport_send_wait_micros, p.tcp_window_blocked_micros,
            p.tcp_write_pending_micros, p.tcp_socket_written_bytes, p.tcp_pending_peak_bytes));
    let r = &s.resources;
    let backpressure = format!(
        "{backpressure}\n背压采样时的进程驻留内存：{}（独立于受控预留）",
        s.backpressure
            .as_ref()
            .and_then(|p| p.resident_bytes)
            .map_or_else(|| "未知".into(), |n| format!("{n} B"))
    );
    let remote = r.remote.as_ref().map_or_else(|| "远端容量尚未采样".into(), |v| {
        let c = &v.capacity;
        format!("远端 {} / {}，业务 {} 条（配额 {}），当前身份 {} 条（配额 {}），缓冲预留 {} / {} B，其中承载 {} B，开流中 {}，TCP {}，UDP {}，脱离 {}（{} ms 前采样）",
            v.node, v.carrier, c.global_used, quota(c.global_limit), c.device_used, quota(c.device_limit.unwrap_or_default()),
            c.buffer_used, c.buffer_limit, c.connection_buffer_used, c.opening, c.tcp, c.udp, c.detached, v.age_ms)
    });
    let resources = format!(
        "资源占用：业务 {} 条（含建连，可选配额 {}），测速 {}/{}，配置操作 {}/{}；上行排队 {} 项\n{}\n本机 UDP 入口丢弃 {} 包 / {} B（队列满 {}，队列关闭 {}，关联缓冲不足 {}，DNS 名额 {}）",
        r.flows_used,
        quota(r.flows_limit),
        r.measurements_used,
        r.measurements_limit,
        r.commands_used,
        r.commands_limit,
        s.budget.pending_jobs,
        r.limits,
        r.udp_ingress.packets,
        r.udp_ingress.bytes,
        r.udp_ingress.queue_full,
        r.udp_ingress.queue_closed,
        r.udp_ingress.flow_limit,
        r.udp_ingress.dns_limit
    );
    let resources = format!(
        "{resources}\n业务缓冲预留 {} / {} B（独立于 RSS）\n等待连接 {}/{}；底层承载 {} 条（含建立中），单条复用 {}\n{remote}\n缓冲缓存 {} / {} B；使用中 {} B；缓存保留 {}（独立于 RSS）\n包入口拒绝分类：{:?}\n{}",
        r.flow_buffer_used,
        r.flow_buffer_limit,
        r.pending_used,
        r.pending_limit,
        r.connections_used,
        r.streams_per_connection
            .map_or_else(|| "协商额度".into(), |n| format!("{n} 条业务")),
        r.memory
            .cached_bytes
            .map_or_else(|| "未知".into(), |bytes| format!("{bytes} B")),
        r.memory.cache_limit_bytes,
        r.memory.in_use_bytes,
        r.memory
            .retention_suppressed
            .map_or("未知", |active| if active { "暂缓" } else { "允许" }),
        r.udp_ingress.packet_rejections,
        r.capabilities
            .values()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    let paths = s
        .paths
        .iter()
        .map(|p| {
            format!(
                "{} / {}：{} · 对端协议 [{}] · 原生 UDP {} · 修复 {} · 续接 {} · {}\n原生载荷上限 {:?} B；可靠载包本地上限 {:?} B（关联以协商值为准）；{}\n{}",
                p.node,
                p.carrier,
                p.reason,
                p.protocols.join(" / "),
                p.native_udp
                    .map_or("未验证", |v| if v { "可用" } else { "不支持" }),
                p.folio_repair
                    .map_or("未验证", |v| if v { "可用" } else { "不支持" }),
                p.anchor_resume
                    .map_or("未验证", |v| if v { "支持" } else { "不支持" }),
                p.verified_seconds_ago
                    .map_or_else(|| "尚未测量".into(), |age| format!("{age} 秒前")),
                p.native_payload, p.reliable_payload, p.udp_reason,
                p.quality.as_ref().map_or_else(|| "QUIC 路径测量未取得".into(), |q| format!("QUIC RTT {} ms，累计丢失/发送 {}/{}，UDP 载荷 MTU {} B；不等于业务数据报丢包率", q.rtt_ms, q.lost_packets, q.sent_packets, q.datagram_mtu))
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let cooldowns = s
        .cooldowns
        .iter()
        .map(|c| {
            format!(
                "{}：冷却 {} 个作用域，等待确认 {}，最长 {} ms · {}",
                c.layer,
                c.cooling_scopes,
                c.awaiting_confirmation_scopes,
                c.max_retry_after_ms,
                c.reason
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let measurements = s.url_test.as_ref().map_or_else(
        || "测速不可用：请先在节点与网络配置中启用 URLTest 并设置测试地址".into(),
        |v| {
            format!(
                "按需测量：间隔 {} 秒，容差 {} ms；仅影响新连接，空闲不测量。显示 {}/{}。\n{}",
                v.interval_secs,
                v.tolerance_ms,
                v.samples.len(),
                v.total,
                v.samples
                    .iter()
                    .map(|p| format!(
                        "{} / {} / {}：{:?} ms · {:?} ms 前 · {} · {} · 来源：{}",
                        p.node,
                        p.protocol,
                        p.carrier,
                        p.delay_ms,
                        p.age_ms,
                        if p.fresh {
                            "有效"
                        } else {
                            "过期/未完成"
                        },
                        p.reason,
                        p.source
                    ))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        },
    );
    let choices = s
        .flows
        .iter()
        .map(|f| {
            format!(
                "#{} {} / {} · {}",
                f.id,
                f.node,
                f.protocol,
                passgo_control::selection_explanation(&f.selection_reason)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let paths = format!(
        "{resources}\n\n{backpressure}\n\n{}\n\n{paths}\n\n活动流选择依据（只影响新流）：\n{choices}",
        s.selection_policy
    );
    let catalogue = s
        .protocol_catalog
        .iter()
        .map(|protocol| format!("{}：{}", protocol.label, protocol.description))
        .collect::<Vec<_>>()
        .join("\n");
    let paths = format!("{paths}\n\n协议能力说明：\n{catalogue}");
    let fake = s.fake_ip.as_ref().map_or_else(
        || "未启用".into(),
        |v| format!("{:?}/{} · {}", v.used, v.capacity, v.state),
    );
    let paths =
        format!("{paths}\n\n选择器（按业务作用域统计，不表示节点整体不可用）：\n{cooldowns}");
    let payloads = s
        .flows
        .iter()
        .filter_map(|f| {
            f.negotiated_payload
                .map(|n| format!("#{} {}：实际协商载荷 {} B", f.id, f.mode, n))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let datagrams = s
        .flows
        .iter()
        .filter_map(|flow| {
            flow.datagrams.as_ref().map(|d| {
                format!(
                    "#{} 原生提交 {} / 匹配 {} / 激活前丢弃 {} / 队列丢弃 {} / 应用丢弃 {} / 超限 {} / 发送失败 {}",
                    flow.id,
                    d.sent,
                    d.received,
                    d.inactive_dropped.map_or_else(||"未知".into(),|n|n.to_string()),
                    d.queue_dropped,
                    d.application_dropped,
                    d.too_large,
                    d.send_failed
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n");
    let paths = format!(
        "{paths}\n\n{measurements}\nFakeIP：{fake}\n\n本路径数据报（提交不代表交付，未测链路丢包率）：\n{payloads}\n{datagrams}"
    );
    let events = s
        .events
        .iter()
        .rev()
        .take(8)
        .map(|e| format!("#{} {}", e.id, e.reason))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "核心：{} · 配置 {} · 网络 {}\n活动连接 {} 条；待预算任务 {} / 256\n应用上传 {} B · 应用下载 {} B\n预算计费 {} B；共享上限 {}\n提交给承载：数据 {} B · 控制 {} B · 补洞 {} B · 校验 {} B · 恢复控制 {} B\n预算前过期 UDP {}；可选发送未确认 {}\nWAN：未测量；重传及封装字节不能由以上数字推断。\n接管：{}\n\n{}\n\n最近事件：\n{}",
        s.status,
        s.generation,
        s.network_generation,
        s.flows_total,
        s.budget.pending_jobs,
        s.application_upload_bytes,
        s.application_download_bytes,
        s.upload_bytes,
        if s.upload_bytes_per_second == 0 {
            "未设置固定限速".into()
        } else {
            format!("{} B/s", s.upload_bytes_per_second)
        },
        s.budget.encoded_data_bytes,
        s.budget.control_bytes,
        s.budget.repair_bytes,
        s.budget.redundancy_bytes,
        s.budget.recovery_control_bytes,
        s.budget.udp_expired_before_send,
        s.budget.optional_send_unconfirmed,
        if s.egress_managed {
            "套接字隔离已设置；实际路由/DNS 与恢复状态须由网络管理器核实"
        } else {
            "本地入口模式；未由宿主网络管理器接管"
        },
        paths,
        events
    )
}
