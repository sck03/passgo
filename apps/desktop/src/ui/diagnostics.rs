//! Render the core's bounded observations without probing or inferring routes.
use super::*;
pub fn render(view: &Desktop) -> Div {
    let Some(s) = &view.snapshot else {
        return div().child("尚未连接核心");
    };
    let r = &s.resources;
    let b = &s.budget;
    let mut lines = vec![
        format!(
            "网络变化监视 {} · 大流有效上限 {}",
            if s.network_monitor_active {
                "已启用"
            } else {
                "未启用"
            },
            if s.bulk_bytes_per_second == 0 {
                "未限速".into()
            } else {
                format!("{} B/s", s.bulk_bytes_per_second)
            }
        ),
        format!(
            "业务 {} · 承载 {} · 建立中 {} / {}",
            r.flows_used, r.connections_used, r.pending_used, r.pending_limit
        ),
        format!(
            "受控预留 {} / {} B · 测量 {} / {} · 控制 {} / {}",
            r.flow_buffer_used,
            r.flow_buffer_limit,
            r.measurements_used,
            r.measurements_limit,
            r.commands_used,
            r.commands_limit
        ),
        format!(
            "缓冲缓存 {} B · 使用中 {} B · 缓存上界 {} B",
            r.memory
                .cached_bytes
                .map_or("未知".into(), |n| n.to_string()),
            r.memory.in_use_bytes,
            r.memory.cache_limit_bytes
        ),
        format!(
            "编码数据 {} · 控制 {} · 修复 {} · 冗余 {} · 恢复控制 {} B",
            b.encoded_data_bytes,
            b.control_bytes,
            b.repair_bytes,
            b.redundancy_bytes,
            b.recovery_control_bytes
        ),
        format!(
            "发送前过期 UDP {} · 可选发送未确认 {} · 等待任务 {} · WAN 字节 {}",
            b.udp_expired_before_send,
            b.optional_send_unconfirmed,
            b.pending_jobs,
            b.wan_bytes.map_or("未测量".into(), |n| n.to_string())
        ),
        format!(
            "UDP 入口队列满 {} · 已关闭 {} · 关联限制 {} · DNS 限制 {}",
            r.udp_ingress.queue_full,
            r.udp_ingress.queue_closed,
            r.udp_ingress.flow_limit,
            r.udp_ingress.dns_limit
        ),
        format!(
            "入口丢弃合计 {} 次 · {} B · 空闲缓存保留 {}",
            r.udp_ingress.packets,
            r.udp_ingress.bytes,
            match r.memory.retention_suppressed {
                None => "未采样",
                Some(true) => "已暂停",
                Some(false) => "允许",
            }
        ),
        r.limits.clone(),
    ];
    for (reason, count) in &r.udp_ingress.packet_rejections {
        lines.push(format!(
            "入口解析拒绝 · {reason} {count} 次（传输层可能未知）"
        ));
    }
    if let Some(remote) = &r.remote {
        lines.push(format!(
            "上次远端采样 {} / {} · 读取时已过去 {} ms · 预留 {} / {} B · 其中承载 {} B",
            remote.node,
            remote.carrier,
            remote.age_ms,
            remote.capacity.buffer_used,
            remote.capacity.buffer_limit,
            remote.capacity.connection_buffer_used
        ));
        let c = &remote.capacity;
        lines.push(format!(
            "远端本设备 {} / {} · 建立中 {} · TCP {} · UDP {} · 分离 {}",
            c.device_used,
            c.device_limit.map_or("共享".into(), |v| v.to_string()),
            c.opening,
            c.tcp,
            c.udp,
            c.detached
        ));
        let pending = |count| {
            if count == 0 {
                "不排队".into()
            } else {
                format!("{count}")
            }
        };
        lines.push(format!(
            "远端待处理 · 全局 {} / {} · 本设备 {} / {}",
            c.pending_used,
            pending(c.pending_limit),
            c.device_pending_used,
            pending(c.device_pending_limit)
        ));
    }
    if let Some(f) = &s.fake_ip {
        lines.push(format!(
            "Fake-IP {} · 已用 {} / {}",
            f.state,
            f.used.map_or("未知".into(), |n| n.to_string()),
            f.capacity
        ));
    }
    if let Some(p) = &s.backpressure {
        lines.push(format!(
            "主动采样 {} · 驻留 {} B",
            p.sampled_at.as_deref().unwrap_or("未知"),
            p.resident_bytes.map_or("未知".into(), |n| n.to_string())
        ));
        lines.push(format!(
            "累计等待 μs：预算 {} · 提交 {} · TCP 窗口 {} · socket 写入 {}",
            p.budget_wait_micros,
            p.transport_send_wait_micros,
            p.tcp_window_blocked_micros,
            p.tcp_write_pending_micros
        ));
        lines.push(format!(
            "socket 已写 {} B · 待写峰值 {} B；并发等待可能重叠。",
            p.tcp_socket_written_bytes, p.tcp_pending_peak_bytes
        ));
    }
    lines.extend(s.paths.iter().map(|path| {
        format!(
            "{} / {} · {} · 端口 {} · 原生容量 {} · 可靠容量 {} · {} · {}",
            path.node,
            path.carrier,
            path.node_family,
            path.node_port.map_or("未知".into(), |n| n.to_string()),
            path.native_payload
                .map_or("未验证".into(), |n| n.to_string()),
            path.reliable_payload
                .map_or("未验证".into(), |n| n.to_string()),
            path.reason,
            path.udp_reason
        )
    }));
    lines.extend(s.cooldowns.iter().map(|c| {
        format!(
            "冷却 {} · {} · 作用域 {} · 待确认 {} · 最长 {} ms",
            c.layer,
            c.reason,
            c.cooling_scopes,
            c.awaiting_confirmation_scopes,
            c.max_retry_after_ms
        )
    }));
    lines.extend(
        r.capabilities
            .iter()
            .map(|(key, value)| format!("{key}：{value}")),
    );
    v_flex().gap_2().children(
        lines
            .into_iter()
            .filter(|line| !line.is_empty())
            .map(|line| div().text_sm().child(line)),
    )
}
