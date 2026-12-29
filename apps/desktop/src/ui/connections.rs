use super::*;
use passgo_control::{Command, FlowView};
fn detail(flow: &FlowView, reason: &str) -> Div {
    let mut lines = vec![
        format!("{} · {} / {}", flow.node, flow.protocol, flow.carrier),
        format!(
            "配置版本 {} · 网络版本 {}",
            flow.configuration_generation, flow.network_generation
        ),
        format!(
            "入口端口 {} · 到节点 {} · 到目标 {}",
            flow.node_port.map_or("未知".into(), |n| n.to_string()),
            flow.node_family,
            flow.target_family
        ),
        format!("交付 {} · 配置 {}", flow.mode, flow.profile),
        format!(
            "窗口 {} B · 包长 {} B",
            flow.negotiated_window
                .map_or("未知".into(), |n| n.to_string()),
            flow.negotiated_payload
                .map_or("未知".into(), |n| n.to_string())
        ),
        format!(
            "下行 {} / {} · 端口 {}",
            if flow.download_carrier.is_empty() {
                "未观测"
            } else {
                &flow.download_carrier
            },
            if flow.download_family.is_empty() {
                "未观测"
            } else {
                &flow.download_family
            },
            flow.download_port.map_or("未知".into(), |n| n.to_string())
        ),
        format!(
            "上传 {} · 下载 {}",
            crate::dashboard::quantity(flow.application_upload_bytes as f64),
            crate::dashboard::quantity(flow.application_download_bytes as f64)
        ),
        format!("选路原因：{reason}"),
    ];
    if let Some(q) = &flow.download_quality {
        lines.push(format!(
            "下行 QUIC RTT {} ms · 已发 {} · 丢失 {} · 载荷 MTU {} B",
            q.rtt_ms, q.sent_packets, q.lost_packets, q.datagram_mtu
        ));
    }
    if let Some(d) = &flow.datagrams {
        lines.push(format!(
            "UDP 提交 {} · 匹配接收 {} · 激活前丢弃 {}",
            d.sent,
            d.received,
            d.inactive_dropped.map_or("未知".into(), |n| n.to_string())
        ));
        lines.push(format!(
            "队列丢弃 {} · 超长 {} · 发送失败 {} · 应用丢弃 {}",
            d.queue_dropped, d.too_large, d.send_failed, d.application_dropped
        ));
        lines.push(format!(
            "发送等待 {} μs；提交与匹配接收不代表端到端交付。",
            d.send_wait_micros
        ));
    }
    v_flex()
        .gap_2()
        .children(lines.into_iter().map(|line| div().text_sm().child(line)))
}
pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let filter = view.input_filter.read(cx).value().to_lowercase();
    let s = view.snapshot.as_ref();
    let wide = view.content_width >= 760.;
    let rows = v_flex().children(
        s.into_iter()
            .flat_map(|s| s.flows.iter())
            .filter(|flow| {
                filter.is_empty()
                    || [&flow.node, &flow.protocol, &flow.selection_reason]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&filter))
            })
            .map(|flow| {
                let flow_id = flow.id;
                h_flex()
                    .when(!wide, |row| row.flex_col().items_start())
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .child(
                        Button::new(id("flow-detail", flow_id))
                            .ghost()
                            .label(format!("#{} · {}", flow_id, flow.node))
                            .min_w_0()
                            .flex_1()
                            .selected(view.selected_flow == Some(flow_id))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_flow = Some(flow_id);
                                cx.notify();
                            })),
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
        card(
            view.dark,
            format!("连接 #{}", flow.id),
            v_flex()
                .gap_3()
                .child(detail(
                    flow,
                    s.and_then(|s| s.selection_reasons.get(&flow.selection_reason))
                        .unwrap_or(&flow.selection_reason),
                ))
                .child(dashboard::action(
                    view,
                    "close-selected-flow",
                    "关闭此连接",
                    dashboard::expected(view, |s| Command::CloseFlow {
                        expected_instance: s.instance.clone(),
                        expected_generation: s.generation,
                        flow_id: flow.id,
                    }),
                    cx,
                )),
        )
        .when(wide, |panel| panel.w(px(300.)).flex_shrink_0())
    });
    let next = s.and_then(|s| s.flows_next).and_then(|after| {
        dashboard::expected(view, |s| Command::FlowPage {
            expected_instance: s.instance.clone(),
            expected_generation: s.generation,
            after: Some(after),
        })
    });
    v_flex()
        .gap_3()
        .child(Input::new(&view.input_filter))
        .child(
            div()
                .text_sm()
                .child(s.map_or("活动连接：未知".into(), |s| {
                    format!(
                        "活动总数 {} · 本页 {} · 筛选仅作用于本页",
                        s.flows_total,
                        s.flows.len()
                    )
                })),
        )
        .child(
            h_flex()
                .when(!wide, |body| body.flex_col())
                .items_start()
                .gap_3()
                .child(
                    card(view.dark, "活动连接 · 点击查看详情", rows)
                        .flex_1()
                        .min_w_0(),
                )
                .children(details),
        )
        .child(
            h_flex()
                .gap_2()
                .child(dashboard::action(
                    view,
                    "first-page",
                    "首页",
                    dashboard::expected(view, |s| Command::FlowPage {
                        expected_instance: s.instance.clone(),
                        expected_generation: s.generation,
                        after: None,
                    }),
                    cx,
                ))
                .child(dashboard::action(view, "next-page", "下一页", next, cx)),
        )
        .into_any_element()
}
