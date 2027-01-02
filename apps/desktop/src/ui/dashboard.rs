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
        .disabled(
            view.pending
                || command.is_none()
                || (view.uncertain && !matches!(command, Some(Command::Snapshot))),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(command) = &command {
                this.control(command.clone(), cx);
            }
        }))
}
pub fn expected(view: &Desktop, make: impl FnOnce(&Snapshot) -> Command) -> Option<Command> {
    view.snapshot.as_ref().map(make)
}
pub(super) fn strategy<'a>(snapshot: &'a Snapshot, key: &'a str) -> &'a str {
    snapshot
        .strategy_catalog
        .iter()
        .find(|entry| entry.key == key)
        .map_or(key, |entry| &entry.label)
}

fn route_sample(s: &Snapshot) -> String {
    if s.flows_total == 0 {
        return "暂无活动连接".into();
    }
    s.flows.first().map_or_else(
        || "出口待核对".into(),
        |flow| format!("连接 #{} · {} · {}", flow.id, flow.node, flow.carrier),
    )
}
fn metric(dark: bool, label: &'static str, value: String, total: Option<String>) -> Div {
    let p = crate::palette::colors(dark);
    v_flex()
        .min_w_0()
        .gap_2()
        .child(div().text_sm().text_color(rgb(p.muted)).child(label))
        .child(div().text_xl().font_semibold().child(value))
        .children(total.map(|total| div().text_sm().text_color(rgb(p.muted)).child(total)))
}
pub fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let p = crate::palette::colors(view.dark);
    let s = view.snapshot.as_ref();
    let setup = s.is_none() && view.path.as_os_str().is_empty();
    let narrow = view.content_width < 620.;
    let running = s.is_some_and(|s| s.running);
    let status = if view.uncertain {
        "核心状态待核对"
    } else if s.is_none() {
        "尚未连接核心"
    } else if running {
        "核心已确认运行"
    } else {
        "核心已停止"
    };
    let modes = h_flex().flex_wrap().gap_1().children(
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
        s.filter(|s| s.system_proxy.is_some_and(|active| active || s.running))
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
            .when(narrow, |row| row.flex_col().items_start())
            .justify_between()
            .when(!narrow, |row| row.items_center())
            .gap_3()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_2xl()
                            .font_semibold()
                            .text_color(rgb(if running && !view.uncertain {
                                p.positive
                            } else {
                                p.muted
                            }))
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
                                        "已加载配置 {} · 节点 {} · 协议 {}",
                                        s.generation,
                                        strategy(s, &s.node_strategy),
                                        strategy(s, &s.protocol_strategy)
                                    )
                                },
                            )),
                    ),
            )
            .child(
                v_flex().gap_3().child(modes).child(
                    h_flex().flex_wrap().gap_2().child(system).child(
                        Button::new("connect")
                            .primary()
                            .icon(if running {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .label(if setup {
                                "选择配置"
                            } else if running {
                                "停止核心"
                            } else {
                                "启动核心"
                            })
                            .disabled(view.pending || view.uncertain)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if setup {
                                    this.choose(false, cx);
                                } else {
                                    this.connect(cx);
                                }
                            })),
                    ),
                ),
            ),
    );
    let rate = view
        .traffic
        .samples
        .back()
        .filter(|_| running && !view.uncertain);
    let metrics = h_flex()
        .w_full()
        .gap_4()
        .justify_between()
        .flex_wrap()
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
        ))
        .child(metric(
            view.dark,
            "活动连接",
            s.map_or_else(|| "待确认".into(), |s| s.flows_total.to_string()),
            None,
        ));
    let chart = (rate.is_some() && view.traffic.samples.len() >= 2 && view.traffic.has_traffic())
        .then(|| {
            let samples = view
                .traffic
                .samples
                .iter()
                .copied()
                .enumerate()
                .collect::<Vec<_>>();
            div()
                .h(px(
                    (view.viewport_height * 0.18).clamp(88., if narrow { 118. } else { 164. })
                ))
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
        });
    let nodes = s.into_iter().flat_map(|s| s.nodes.iter());
    let manual = s.is_some_and(|s| {
        s.strategy_catalog
            .iter()
            .any(|entry| entry.key == "manual" && entry.unavailable.is_none())
    });
    let choices =
        h_flex()
            .flex_wrap()
            .gap_2()
            .children(nodes.take(if narrow { 2 } else { 4 }).map(|name| {
                action(
                    view,
                    id("node", name),
                    name.clone(),
                    s.filter(|_| manual).map(|s| Command::SelectNode {
                        expected_instance: s.instance.clone(),
                        expected_generation: s.generation,
                        name: name.clone(),
                        strategy: "manual".into(),
                    }),
                    cx,
                )
                .max_w_full()
                .min_w_0()
                .tooltip(format!("固定新连接的首选节点为 {name}"))
                .selected(
                    s.is_some_and(|s| s.node_strategy == "manual" && s.nodes.first() == Some(name)),
                )
            }));
    let empty = s.is_none_or(|s| s.nodes.is_empty());
    let node_cards = v_flex()
        .flex_1()
        .gap_3()
        .justify_between()
        .children(s.and_then(|s| {
            let group = s.proxy_groups.first()?;
            let selected = group
                .selected_index
                .and_then(|index| s.nodes.get(index as usize));
            let value = selected.map_or_else(
                || strategy(s, &group.strategy).to_owned(),
                |node| format!("已选 {node}"),
            );
            Some(
                div()
                    .text_sm()
                    .text_ellipsis()
                    .child(format!("{} · {value}", group.name)),
            )
        }))
        .when_else(
            empty,
            |body| {
                body.child(div().text_sm().text_color(rgb(p.muted)).child(if setup {
                    "导入配置后可在这里选择节点"
                } else {
                    "连接核心后可选择节点"
                }))
            },
            |body| body.child(choices),
        )
        .child(
            Button::new("all-nodes")
                .label(if empty {
                    "导入配置"
                } else {
                    "管理全部节点"
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.navigate(if empty { Page::Profiles } else { Page::Proxies }, cx)
                })),
        );
    let diagnostic = v_flex()
        .flex_1()
        .justify_between()
        .gap_3()
        .children(s.map(|s| div().text_sm().text_ellipsis().child(route_sample(s))))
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
        .child(
            Button::new("diagnostic")
                .label("运行诊断")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.diagnostics_open = true;
                    if let Some(command) = expected(this, |s| Command::Diagnostics {
                        expected_instance: s.instance.clone(),
                        expected_generation: s.generation,
                    }) {
                        this.control(command, cx);
                    }
                    this.navigate(Page::Settings, cx);
                    this.scrolls[Page::Settings as usize].scroll_to_bottom();
                })),
        );
    let panel = |card: Div| card.when(!narrow, |item| item.flex_1().min_w_0());
    v_flex()
        .w_full()
        .min_w_0()
        .gap_3()
        .flex_shrink_0()
        .child(hero)
        .child(
            h_flex()
                .w_full()
                .items_stretch()
                .gap_3()
                .when(narrow, |row| row.flex_col())
                .child(panel(card(view.dark, "策略组与首选节点", node_cards)))
                .child(panel(card(view.dark, "出口样本与运行信息", diagnostic))),
        )
        .child(card(
            view.dark,
            "实时应用流量",
            v_flex().gap_2().child(metrics).children(chart),
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Snapshot, route_sample};

    #[test]
    fn an_exit_sample_comes_only_from_reported_flows() {
        let mut s = Snapshot {
            nodes: vec!["preferred".into()].into(),
            ..Snapshot::default()
        };
        assert_eq!(route_sample(&s), "暂无活动连接");
        s.flows_total = 2;
        assert_eq!(route_sample(&s), "出口待核对");
        s.flows.push(passgo_control::FlowView {
            id: 8,
            node: "reported".into(),
            carrier: "h3".into(),
            ..Default::default()
        });
        assert_eq!(route_sample(&s), "连接 #8 · reported · h3");
    }
}
