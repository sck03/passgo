use super::*;
use passgo_control::{Command, FlowView};
fn endpoint(value: &passgo_control::FlowEndpointView) -> String {
    if value.host.contains(':') {
        format!("[{}]:{}", value.host, value.port)
    } else {
        format!("{}:{}", value.host, value.port)
    }
}
fn target(flow: &FlowView) -> String {
    flow.endpoints
        .as_ref()
        .map_or_else(|| "目标未提供".into(), |value| endpoint(&value.target))
}
fn source(flow: &FlowView) -> String {
    flow.endpoints
        .as_ref()
        .and_then(|value| value.source.as_ref())
        .map_or_else(|| "来源未提供".into(), endpoint)
}
fn matches(flow: &FlowView, filter: &str) -> bool {
    filter.is_empty()
        || [
            target(flow),
            source(flow),
            flow.node.clone(),
            flow.protocol.clone(),
            flow.selection_reason.clone(),
        ]
        .iter()
        .any(|text| text.to_lowercase().contains(filter))
        || flow.endpoints.as_ref().is_some_and(|value| {
            value
                .connected_peer
                .as_ref()
                .is_some_and(|peer| peer.to_lowercase().contains(filter))
        })
}
fn detail(flow: &FlowView, reason: &str) -> Div {
    let mut lines = vec![
        format!("目标 {}", target(flow)),
        format!("来源 {}", source(flow)),
        format!("{} · {} / {}", flow.node, flow.protocol, flow.carrier),
        format!(
            "配置版本 {} · 网络版本 {}",
            flow.configuration_generation, flow.network_generation
        ),
        format!("到目标 {} · 交付 {}", flow.target_family, flow.mode),
        format!(
            "上传 {} · 下载 {}",
            crate::dashboard::quantity(flow.application_upload_bytes as f64),
            crate::dashboard::quantity(flow.application_download_bytes as f64)
        ),
        format!("选路原因：{reason}"),
    ];
    if let Some(port) = flow.node_port {
        lines.push(format!("到节点 {} · 入口端口 {port}", flow.node_family));
    }
    if !flow.profile.is_empty() {
        lines.push(format!("传输配置 {}", flow.profile));
    }
    if let Some(window) = flow.negotiated_window {
        lines.push(format!("协商窗口 {window} B"));
    }
    if let Some(payload) = flow.negotiated_payload {
        lines.push(format!("协商载荷 {payload} B"));
    }
    if !flow.download_carrier.is_empty() || flow.download_port.is_some() {
        lines.push(format!(
            "下行 {} / {} · 端口 {}",
            flow.download_carrier,
            flow.download_family,
            flow.download_port.map_or("未知".into(), |n| n.to_string())
        ));
    }
    if let Some(value) = &flow.endpoints {
        lines.insert(
            2,
            format!(
                "{} · {}",
                value.network.to_uppercase(),
                value.ingress.as_deref().unwrap_or("入口未提供")
            ),
        );
        if let Some(peer) = &value.connected_peer {
            lines.insert(3, format!("实际连接 IP {peer}"));
        }
    }
    if let Some(q) = &flow.download_quality {
        lines.push(format!(
            "下行 QUIC RTT {} ms · 已发 {} · 丢失 {} · 载荷 MTU {} B",
            q.rtt_ms, q.sent_packets, q.lost_packets, q.datagram_mtu
        ));
    }
    packet_details(flow, &mut lines);
    v_flex()
        .gap_2()
        .children(lines.into_iter().map(|line| div().text_sm().child(line)))
}
fn packet_details(flow: &FlowView, lines: &mut Vec<String>) {
    if let Some(u) = &flow.udp {
        lines.push(format!(
            "UDP 业务包 · 提交 {} · 回包入队 {} · 回包丢弃 {}（含公平份额 {}）· 旧路径丢弃 {}",
            u.sent, u.received, u.dropped, u.fair_share_dropped, u.stale_dropped
        ));
        lines.push(format!(
            "出站等待 {} 次 · 出站 / 回包占用 {} / {} B · 峰值 {} / {} B",
            u.send_waits,
            u.send_queue_bytes,
            u.reply_queue_bytes,
            u.send_peak_bytes,
            u.reply_peak_bytes
        ));
    } else if flow
        .endpoints
        .as_ref()
        .is_some_and(|e| e.network.eq_ignore_ascii_case("udp"))
    {
        lines.push("UDP 业务包统计未采集".into());
    }
    if flow.carrier.eq_ignore_ascii_case("h2") {
        if flow.mode == "stream-dgram" {
            lines.push("H2 流内封装".into());
        }
        return;
    }
    let Some(d) = &flow.datagrams else {
        if flow.carrier.eq_ignore_ascii_case("h3") {
            lines.push("H3 传输记录未采集".into());
        }
        return;
    };
    lines.push(format!(
        "H3 传输记录 · 提交 {} · 匹配 {} · 激活前丢弃 {} · 排队丢弃 {}",
        d.sent, d.received, d.inactive_dropped, d.queue_dropped
    ));
    lines.push(format!(
        "超长 {} · 发送失败 {} · 等待 {} μs",
        d.too_large, d.send_failed, d.send_wait_micros
    ));
    let t = &d.detail;
    lines.push(format!(
        "入队 {} · 字节不足 {} · 公平份额 {} · 请求关闭 {} · 修复存储不足 {}",
        t.enqueued, t.byte_dropped, t.fair_dropped, t.closed_dropped, t.repair_dropped
    ));
    lines.push(format!(
        "占用 {} B · 峰值 {} B · 最长排队 {} μs",
        t.queued_bytes, t.peak_bytes, t.max_queue_micros
    ));
    if t.repair_peak_bytes > 0 || t.needs > 0 || t.repair_bytes > 0 {
        lines.push(format!(
            "NEED {} 次 / {} B · 修复占用 {} B · 峰值 {} B",
            t.needs, t.need_bytes, t.repair_bytes, t.repair_peak_bytes
        ));
    }
}

pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let filter = view.input_filter.read(cx).value().to_lowercase();
    let s = view.snapshot.as_ref();
    // Keep room for the detail panel and a readable list at the current DPI.
    let wide = view.content_width >= 840.;
    let compact_rows =
        view.content_width < 680. || (view.selected_flow.is_some() && view.content_width < 1020.);
    let mut matched = 0;
    let rows = v_flex().children(
        s.into_iter()
            .flat_map(|s| s.flows.iter())
            .filter(|flow| (!view.flow_stale || flow.endpoints.is_some()) && matches(flow, &filter))
            .map(|flow| {
                matched += 1;
                let flow_id = flow.id;
                h_flex()
                    .when(compact_rows, |row| row.flex_col().items_start())
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .child(
                        Button::new(id("flow-detail", flow_id))
                            .ghost()
                            .label(format!("#{} · {}", flow_id, target(flow)))
                            .tooltip(target(flow))
                            .min_w_0()
                            .flex_1()
                            .selected(view.selected_flow == Some(flow_id))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_flow = Some(flow_id);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .min_w_0()
                            .text_ellipsis()
                            .child(source(flow)),
                    )
                    .child(div().text_sm().child(format!(
                        "{} / {} · {}",
                        flow.protocol, flow.carrier, flow.mode
                    )))
                    .child(div().text_sm().child(format!(
                        "↑ {}  ↓ {}",
                        crate::dashboard::quantity(flow.application_upload_bytes as f64),
                        crate::dashboard::quantity(flow.application_download_bytes as f64)
                    )))
            }),
    );
    let selected = view
        .selected_flow
        .and_then(|id| s?.flows.iter().find(|flow| flow.id == id));
    let details = selected.map(|flow| {
        let close = s.filter(|_| !view.flow_stale).map(|s| Command::CloseFlow {
            expected_instance: s.instance.clone(),
            expected_generation: s.generation,
            flow_id: flow.id,
        });
        let content = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("leave-flow")
                            .ghost()
                            .label(if wide { "收起详情" } else { "返回列表" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected_flow = None;
                                cx.notify();
                            })),
                    )
                    .child(dashboard::action(
                        view,
                        "close-selected-flow",
                        "关闭此连接",
                        close,
                        cx,
                    )),
            )
            .child(detail(
                flow,
                s.and_then(|s| s.selection_reasons.get(&flow.selection_reason))
                    .unwrap_or(&flow.selection_reason),
            ));
        card(view.dark, format!("连接 #{}", flow.id), content)
            .when(wide, |panel| {
                panel.w(px(308.)).flex_shrink_0().max_h(px(432.))
            })
            .id("flow-details")
            .overflow_y_scroll()
    });
    let page = |after| {
        dashboard::expected(view, |s| Command::FlowPage {
            expected_instance: s.instance.clone(),
            expected_generation: s.generation,
            after,
        })
    };
    let next = s
        .filter(|_| !view.flow_stale)
        .and_then(|s| s.flows_next)
        .and_then(|after| page(Some(after)));
    let toolbar = h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(dashboard::action(
            view,
            "first-page",
            "首页",
            page(None),
            cx,
        ))
        .child(dashboard::action(view, "next-page", "下一页", next, cx))
        .child(dashboard::action(
            view,
            "check-page",
            "重新核对",
            Some(Command::Snapshot),
            cx,
        ))
        .child(
            div()
                .text_sm()
                .child(s.map_or("活动连接待确认".into(), |s| {
                    if view.flow_stale {
                        "详情待核对 · 暂停行操作".into()
                    } else if s.flows.is_empty() && s.flows_after.is_some() {
                        "本页已空，可返回首页".into()
                    } else {
                        format!(
                            "本页 {} 条 · 匹配 {matched} 条 · 共 {} 条",
                            s.flows.len(),
                            s.flows_total
                        )
                    }
                })),
        );
    let show_list = wide || details.is_none();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_3()
        .child(toolbar)
        .when(show_list, |body| body.child(Input::new(&view.input_filter)))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .when(!wide, |body| body.flex_col())
                .items_start()
                .gap_3()
                .when(show_list, |body| {
                    body.child(
                        card(view.dark, "活动连接 · 点击查看详情", rows)
                            .when(wide, |list| list.flex_1())
                            .min_w_0(),
                    )
                })
                .children(details),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{matches, target};
    use passgo_control::FlowView;
    #[test]
    fn endpoints_format_ipv6_and_filter_the_actual_local_metadata() {
        let mut flow = FlowView {
            endpoints: Some(passgo_control::FlowEndpointsView {
                target: passgo_control::FlowEndpointView {
                    host: "2001:db8::1".into(),
                    port: 443,
                },
                source: Some(passgo_control::FlowEndpointView {
                    host: "192.0.2.7".into(),
                    port: 12345,
                }),
                connected_peer: Some("[2001:db8::1]:443".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(target(&flow), "[2001:db8::1]:443");
        assert!(matches(&flow, "192.0.2.7"));
        assert!(matches(&flow, "2001:db8::1"));
        assert!(!matches(&flow, "unrelated.invalid"));
        flow.endpoints = None;
        assert!(!matches(&flow, "2001:db8::1"));
    }
}
