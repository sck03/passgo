use super::*;
use passgo_control::Command;

pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let s = view.snapshot.as_ref();
    let Some(snapshot) = s else {
        return card(
            view.dark,
            "节点与协议",
            div().child("连接核心后可查看节点、协议和策略"),
        )
        .into_any_element();
    };
    let protocols = &snapshot.protocol_catalog;
    let strategies = v_flex()
        .gap_3()
        .child(div().text_sm().child("节点策略"))
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .children(snapshot.strategy_catalog.iter().map(|entry| {
                    let strategy = entry.key.as_str();
                    dashboard::action(
                        view,
                        id("node-strategy", strategy),
                        entry.label.clone(),
                        s.filter(|_| entry.unavailable.is_none()).and_then(|s| {
                            s.nodes.first().map(|name| Command::SelectNode {
                                expected_instance: s.instance.clone(),
                                expected_generation: s.generation,
                                name: name.clone(),
                                strategy: strategy.into(),
                            })
                        }),
                        cx,
                    )
                    .selected(s.is_some_and(|s| s.node_strategy == strategy))
                })),
        )
        .child(div().text_sm().child("协议策略"))
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .children(snapshot.strategy_catalog.iter().map(|entry| {
                    let strategy = entry.key.as_str();
                    dashboard::action(
                        view,
                        id("protocol-strategy", strategy),
                        entry.label.clone(),
                        s.filter(|_| entry.unavailable.is_none()).and_then(|s| {
                            s.protocol_order.first().map(|protocol| Command::Select {
                                expected_instance: s.instance.clone(),
                                expected_generation: s.generation,
                                protocol: protocol.clone(),
                                strategy: strategy.into(),
                            })
                        }),
                        cx,
                    )
                    .selected(s.is_some_and(|s| s.protocol_strategy == strategy))
                })),
        )
        .children(snapshot.strategy_catalog.iter().filter_map(|item| {
            item.unavailable
                .as_ref()
                .map(|reason| div().text_sm().child(format!("{} · {reason}", item.label)))
        }))
        .child(div().text_sm().child("规则模板（作用于新流）"))
        .child(
            h_flex().flex_wrap().gap_2().children(
                [
                    ("bypass-cn", "大陆绕过"),
                    ("proxy-all", "全部代理"),
                    ("balanced", "均衡"),
                ]
                .map(|(profile, label)| {
                    dashboard::action(
                        view,
                        id("routing", profile),
                        label,
                        dashboard::expected(view, |s| Command::Routing {
                            expected_instance: s.instance.clone(),
                            expected_generation: s.generation,
                            profile: profile.into(),
                        }),
                        cx,
                    )
                    .selected(s.is_some_and(|s| s.routing_profile == profile))
                }),
            ),
        );
    let protocol_rows = v_flex().gap_3().children(protocols.iter().map(|entry| {
        h_flex()
            .items_start()
            .gap_3()
            .child(
                dashboard::action(
                    view,
                    id("protocol", &entry.key),
                    entry.label.clone(),
                    dashboard::expected(view, |s| Command::Select {
                        expected_instance: s.instance.clone(),
                        expected_generation: s.generation,
                        protocol: entry.key.clone(),
                        strategy: "manual".into(),
                    }),
                    cx,
                )
                .selected(s.is_some_and(|s| {
                    s.protocol_strategy == "manual" && s.protocol_order.first() == Some(&entry.key)
                })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(entry.description.clone()),
            )
    }));
    let groups =
        v_flex().gap_3().children(
            s.into_iter()
                .flat_map(|s| s.proxy_groups.iter())
                .map(|group| {
                    let manual = group.strategy == "manual";
                    let members = h_flex().flex_wrap().gap_2().children(
                        group.member_indices.iter().filter_map(|index| {
                            let name = s?.nodes.get(*index as usize)?;
                            Some(
                                dashboard::action(
                                    view,
                                    id("group", format!("{}:{index}", group.name)),
                                    name.clone(),
                                    s.filter(|_| manual).map(|s| Command::SelectGroup {
                                        expected_instance: s.instance.clone(),
                                        expected_generation: s.generation,
                                        group: group.name.clone(),
                                        member: name.clone(),
                                    }),
                                    cx,
                                )
                                .selected(group.selected_index == Some(*index))
                                .tooltip(if manual {
                                    "选择此成员，只影响新流"
                                } else {
                                    "由核心按组策略选择"
                                }),
                            )
                        }),
                    );
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .font_medium()
                                .child(format!("{} · {}", group.name, group.strategy)),
                        )
                        .child(members)
                }),
        );
    let nodes =
        v_flex()
            .gap_2()
            .children(s.into_iter().flat_map(|s| s.nodes.iter().enumerate()).map(
                |(index, name)| {
                    let chosen = view.selected_node.as_deref() == Some(name);
                    let node = name.clone();
                    let tests = chosen.then(|| {
                        h_flex().flex_wrap().gap_2().children(
                            snapshot
                                .protocol_order
                                .iter()
                                .filter_map(|key| {
                                    protocols
                                        .iter()
                                        .find(|entry| entry.key.eq_ignore_ascii_case(key))
                                })
                                .map(|entry| {
                                    dashboard::action(
                                        view,
                                        id("test", &entry.key),
                                        format!("测量 {}", entry.label),
                                        s.filter(|s| s.running && s.url_test.is_some()).map(|s| {
                                            Command::TestNode {
                                                expected_instance: s.instance.clone(),
                                                expected_generation: s.generation,
                                                name: name.clone(),
                                                protocol: entry.key.clone(),
                                            }
                                        }),
                                        cx,
                                    )
                                    .disabled(
                                        view.measuring
                                            || view.pending
                                            || view.uncertain
                                            || !snapshot.running
                                            || snapshot.url_test.is_none(),
                                    )
                                }),
                        )
                    });
                    v_flex()
                        .gap_2()
                        .p_3()
                        .border_b_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Button::new(id("inspect-node", index))
                                        .ghost()
                                        .label(name.clone())
                                        .selected(chosen)
                                        .flex_1()
                                        .min_w_0()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.selected_node = (!chosen).then(|| node.clone());
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    dashboard::action(
                                        view,
                                        id("select-node", index),
                                        "固定",
                                        dashboard::expected(view, |s| Command::SelectNode {
                                            expected_instance: s.instance.clone(),
                                            expected_generation: s.generation,
                                            name: name.clone(),
                                            strategy: "manual".into(),
                                        }),
                                        cx,
                                    )
                                    .selected(s.is_some_and(
                                        |s| {
                                            s.node_strategy == "manual"
                                                && s.nodes.first() == Some(name)
                                        },
                                    )),
                                ),
                        )
                        .children(tests)
                },
            ));
    let measurements = snapshot
        .url_test
        .as_ref()
        .filter(|test| !test.samples.is_empty())
        .map(|test| {
            v_flex().gap_2().children(test.samples.iter().map(|sample| {
                div().text_sm().child(format!(
                    "{} · {} / {} · {} · 年龄 {} · {}",
                    sample.node,
                    sample.protocol,
                    sample.carrier,
                    sample.delay_ms.map_or("未测".into(), |n| format!("{n} ms")),
                    sample.age_ms.map_or("未知".into(), |n| format!("{n} ms")),
                    sample.reason
                ))
            }))
        });
    let quality = snapshot
        .paths
        .iter()
        .filter_map(|path| {
            let q = path.quality.as_ref()?;
            Some(div().text_sm().child(format!(
                "{} / {} · RTT {} ms · 丢失 / 已发 {} / {} · 载荷 MTU {} B",
                path.node, path.carrier, q.rtt_ms, q.lost_packets, q.sent_packets, q.datagram_mtu
            )))
        })
        .collect::<Vec<_>>();
    let policy = v_flex()
        .gap_3()
        .child(card(view.dark, "新流选择", strategies))
        .when(!snapshot.proxy_groups.is_empty(), |col| {
            col.child(card(view.dark, "节点组", groups))
        })
        .child(
            div()
                .text_sm()
                .opacity(0.7)
                .child(snapshot.selection_policy.clone()),
        );
    let members = v_flex()
        .gap_3()
        .child(card(
            view.dark,
            format!("节点 · {}  点击名称展开测量", snapshot.nodes.len()),
            nodes,
        ))
        .children(measurements.map(|rows| card(view.dark, "测量记录", rows)))
        .when(!quality.is_empty(), |col| {
            col.child(card(
                view.dark,
                "QUIC 路径 · 连接累计计数",
                v_flex().gap_2().children(quality),
            ))
        })
        .child(card(view.dark, "协议与能力", protocol_rows));
    columns(view.content_width >= 820., policy, members).into_any_element()
}
