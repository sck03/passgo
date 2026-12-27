use super::*;
use crate::app::Desktop;
use passgo_control::Command;
pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let filter = view.input_filter.read(cx).value().to_lowercase();
    let s = view.snapshot.as_ref();
    let rows = s
        .map(|s| s.flows.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|flow| {
            format!("{} {} {}", flow.node, flow.protocol, flow.selection_reason)
                .to_lowercase()
                .contains(&filter)
        })
        .take(32)
        .map(|flow| {
            v_flex()
                .items_center()
                .gap_3()
                .p_3()
                .border_b_1()
                .child(div().w_10().child(flow.id.to_string()))
                .child(div().flex_1().min_w_0().child(format!(
                    "{} · {} / {}",
                    flow.node, flow.protocol, flow.carrier
                )))
                .child(div().text_sm().opacity(0.7).child(
                    format!("{} → {} · {} · {} · 窗口 {} · 包长 {}",
                    flow.node_family, flow.target_family, flow.mode, flow.profile,
                    flow.negotiated_window.map_or("未知".into(), |n| n.to_string()),
                    flow.negotiated_payload.map_or("未知".into(), |n| n.to_string())),
                ))
                .child(div().text_sm().opacity(0.7).child(format!(
                        "下行 {} / {} · {} · 上传 {} · 下载 {}",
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
                        flow.download_quality
                            .as_ref()
                            .map_or("QUIC质量未知".into(), |q| format!(
                                "RTT {} ms，已发 {}，丢失 {}",
                                q.rtt_ms, q.sent_packets, q.lost_packets
                            )),
                        crate::dashboard::quantity(flow.application_upload_bytes as f64),
                        crate::dashboard::quantity(flow.application_download_bytes as f64)
                    )))
                .child(div().text_sm().child(flow.selection_reason.clone()))
                .child(dashboard::action(
                    view,
                    ("close", flow.id),
                    "关闭",
                    dashboard::expected(view, |s| Command::CloseFlow {
                        expected_instance: s.instance.clone(),
                        expected_generation: s.generation,
                        flow_id: flow.id,
                    }),
                    cx,
                ))
        })
        .collect::<Vec<_>>();
    let next = s.and_then(|s| s.flows_next).and_then(|after| {
        dashboard::expected(view, |s| Command::FlowPage {
            expected_instance: s.instance.clone(),
            expected_generation: s.generation,
            after: Some(after),
        })
    });
    v_flex()
        .gap_4()
        .child(Input::new(&view.input_filter))
        .child(card(view.dark, "活动连接", v_flex().children(rows)))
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
