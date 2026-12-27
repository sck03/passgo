use super::*;
use crate::{app::Desktop, dashboard::quantity};
use gpui_kit::component::chart::AreaChart;
use passgo_control::{Command, Snapshot};
pub fn action(
    view: &Desktop,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    command: Option<Command>,
    cx: &mut Context<Desktop>,
) -> Button {
    Button::new(id)
        .label(label)
        .disabled(view.pending || view.uncertain || command.is_none())
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(command) = &command {
                this.control(command.clone(), cx);
            }
        }))
}
pub fn expected(view: &Desktop, make: impl FnOnce(&Snapshot) -> Command) -> Option<Command> {
    view.snapshot.as_ref().map(make)
}
fn metric(dark: bool, label: &'static str, value: String, total: Option<String>) -> Div {
    let p = crate::palette::colors(dark);
    v_flex()
        .min_w_0()
        .gap_2()
        .child(div().text_sm().text_color(rgb(p.muted)).child(label))
        .child(div().text_2xl().font_semibold().child(value))
        .children(total.map(|total| div().text_sm().text_color(rgb(p.muted)).child(total)))
}
pub fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let p = crate::palette::colors(view.dark);
    let s = view.snapshot.as_ref();
    let running = s.is_some_and(|s| s.running);
    let status = if s.is_none() {
        "尚未连接核心"
    } else if running {
        "核心已确认运行"
    } else {
        "核心已停止"
    };
    let modes = h_flex().gap_1().children(
        [("rule", "规则"), ("global", "全局"), ("direct", "直连")].map(|(value, label)| {
            action(
                view,
                id("mode", value),
                label,
                expected(view, |s| Command::OutboundMode {
                    expected_instance: s.instance.clone(),
                    expected_generation: s.generation,
                    mode: value.into(),
                }),
                cx,
            )
            .selected(s.is_some_and(|s| s.outbound_mode == value))
        }),
    );
    let system = action(
        view,
        "system-proxy",
        s.and_then(|s| s.system_proxy)
            .map_or("系统代理待核对", |enabled| {
                if enabled {
                    "恢复系统代理"
                } else {
                    "启用系统代理"
                }
            }),
        s.filter(|s| s.system_proxy.is_some())
            .map(|s| Command::SystemProxy {
                expected_instance: s.instance.clone(),
                expected_generation: s.generation,
                enabled: !s.system_proxy.unwrap_or(false),
            }),
        cx,
    );
    let hero = card(
        view.dark,
        "运行状态",
        h_flex()
            .when(view.content_width < 680., |row| {
                row.flex_col().items_start()
            })
            .justify_between()
            .items_center()
            .gap_6()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_2xl()
                            .font_semibold()
                            .text_color(rgb(if running { p.positive } else { p.muted }))
                            .child(status),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child(s.map_or_else(
                                || "导入配置后可启动独立核心".into(),
                                |s| {
                                    format!(
                                        "节点策略 {} · 协议策略 {}",
                                        s.node_strategy, s.protocol_strategy
                                    )
                                },
                            )),
                    ),
            )
            .child(
                v_flex().gap_3().child(modes).child(
                    h_flex().gap_2().child(system).child(
                        Button::new("connect")
                            .primary()
                            .icon(if running {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .label(if running {
                                "停止核心"
                            } else {
                                "启动核心"
                            })
                            .disabled(view.pending || view.uncertain)
                            .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                    ),
                ),
            ),
    );
    let rate = view.traffic.samples.back();
    let metrics = v_flex()
        .w(px(180.))
        .flex_shrink_0()
        .gap_5()
        .pl_4()
        .border_l_1()
        .border_color(rgb(p.border))
        .child(metric(
            view.dark,
            "下载速度",
            rate.map_or("待采样".into(), |r| format!("{}/s", quantity(r[1]))),
            s.map(|s| format!("累计 {}", quantity(s.application_download_bytes as f64))),
        ))
        .child(metric(
            view.dark,
            "上传速度",
            rate.map_or("待采样".into(), |r| format!("{}/s", quantity(r[0]))),
            s.map(|s| format!("累计 {}", quantity(s.application_upload_bytes as f64))),
        ));
    let samples = view
        .traffic
        .samples
        .iter()
        .copied()
        .enumerate()
        .collect::<Vec<_>>();
    let chart = if samples.len() < 2 {
        div()
            .h(px(210.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(p.muted))
            .child("等待有效业务采样")
            .into_any_element()
    } else {
        div()
            .h(px(210.))
            .w_full()
            .child(
                AreaChart::new(samples)
                    .x(|point: &(usize, [f64; 2])| point.0.to_string())
                    .y(|point| point.1[1])
                    .linear()
                    .name("下载")
                    .stroke(rgb(p.accent))
                    .fill(rgb(p.chart_fill))
                    .y(|point| point.1[0])
                    .linear()
                    .name("上传")
                    .stroke(rgb(p.upload))
                    .fill(rgb(p.surface))
                    .interactive(false)
                    .x_axis(false)
                    .y_tick_format(quantity),
            )
            .into_any_element()
    };
    let nodes = s.map(|s| s.nodes.iter()).into_iter().flatten();
    let node_cards = h_flex()
        .flex_wrap()
        .gap_2()
        .children(nodes.take(4).map(|name| {
            action(
                view,
                id("node", name),
                name.clone(),
                expected(view, |s| Command::SelectNode {
                    expected_instance: s.instance.clone(),
                    expected_generation: s.generation,
                    name: name.clone(),
                    strategy: "manual".into(),
                }),
                cx,
            )
            .selected(
                s.is_some_and(|s| s.node_strategy == "manual" && s.nodes.first() == Some(name)),
            )
        }));
    let diagnostic = v_flex()
        .gap_3()
        .child(div().text_sm().child(s.map_or_else(
            || "连接核心后可读取资源与路径详情".into(),
            |s| {
                format!(
                    "DNS {} · TUN {} · {} 个命名组",
                    if s.dns_configured {
                        "已配置"
                    } else {
                        "未配置"
                    },
                    if s.tun_configured {
                        "已配置"
                    } else {
                        "未配置"
                    },
                    s.proxy_groups.len()
                )
            },
        )))
        .child(action(
            view,
            "diagnostic",
            "读取诊断",
            expected(view, |s| Command::Diagnostics {
                expected_instance: s.instance.clone(),
                expected_generation: s.generation,
            }),
            cx,
        ));
    v_flex()
        .gap_4()
        .child(hero)
        .child(card(
            view.dark,
            "实时应用流量",
            h_flex()
                .when(view.content_width < 680., |row| row.flex_col())
                .items_start()
                .gap_4()
                .child(div().flex_1().min_w_0().child(chart))
                .child(metrics),
        ))
        .child(
            h_flex()
                .when(view.content_width < 680., |row| row.flex_col())
                .items_start()
                .gap_4()
                .child(card(view.dark, "节点选择", node_cards).flex_1().min_w_0())
                .child(card(view.dark, "运行信息", diagnostic).flex_1().min_w_0()),
        )
        .into_any_element()
}
