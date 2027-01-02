use super::*;
use passgo_control::Command;

pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let Some(snapshot) = view.snapshot.as_ref() else {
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
                        entry
                            .unavailable
                            .is_none()
                            .then_some(snapshot)
                            .and_then(|s| {
                                s.nodes.first().map(|name| Command::SelectNode {
                                    expected_instance: s.instance.clone(),
                                    expected_generation: s.generation,
                                    name: name.clone(),
                                    strategy: strategy.into(),
                                })
                            }),
                        cx,
                    )
                    .selected(snapshot.node_strategy == strategy)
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
                        entry
                            .unavailable
                            .is_none()
                            .then_some(snapshot)
                            .and_then(|s| {
                                s.protocol_order.first().map(|protocol| Command::Select {
                                    expected_instance: s.instance.clone(),
                                    expected_generation: s.generation,
                                    protocol: protocol.clone(),
                                    strategy: strategy.into(),
                                })
                            }),
                        cx,
                    )
                    .selected(snapshot.protocol_strategy == strategy)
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
                    .selected(snapshot.routing_profile == profile)
                }),
            ),
        );
    let protocol_rows = v_flex().gap_3().children(protocols.iter().map(|entry| {
        let selection = entry.selection.as_ref();
        let status = match selection {
            None => "等待核心确认",
            Some(state) if !state.selectable => match state.reason.as_deref() {
                Some("PROTOCOL_PORTS_REQUIRED") => "不可选，需先补全节点专用端口",
                _ => "当前不可选，请检查配置",
            },
            Some(state) if state.enabled => "已启用",
            Some(_) => "可添加并启用",
        };
        h_flex()
            .items_start()
            .gap_3()
            .child(
                dashboard::action(
                    view,
                    id("protocol", &entry.key),
                    entry.label.clone(),
                    selection
                        .is_some_and(|state| state.selectable)
                        .then(|| Command::Select {
                            expected_instance: snapshot.instance.clone(),
                            expected_generation: snapshot.generation,
                            protocol: entry.key.clone(),
                            strategy: "manual".into(),
                        }),
                    cx,
                )
                .selected(
                    snapshot.protocol_strategy == "manual"
                        && snapshot.protocol_order.first() == Some(&entry.key),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(format!("{status} · {}", entry.description)),
            )
    }));
    let groups = v_flex()
        .gap_3()
        .children(snapshot.proxy_groups.iter().map(|group| {
            let manual = group.strategy == "manual";
            let members =
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(group.member_indices.iter().filter_map(|index| {
                        let name = snapshot.nodes.get(*index as usize)?;
                        Some(
                            dashboard::action(
                                view,
                                id("group", format!("{}:{index}", group.name)),
                                name.clone(),
                                manual.then(|| Command::SelectGroup {
                                    expected_instance: snapshot.instance.clone(),
                                    expected_generation: snapshot.generation,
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
                    }));
            v_flex()
                .gap_2()
                .child(div().font_medium().child(format!(
                    "{} · {}",
                    group.name,
                    dashboard::strategy(snapshot, &group.strategy)
                )))
                .child(members)
        }));
    let wide = view.content_width >= 820.;
    let selected = view
        .selected_node
        .as_ref()
        .filter(|node| snapshot.nodes.contains(node))
        .or_else(|| if wide { snapshot.nodes.first() } else { None });
    let nodes = v_flex()
        .gap_1()
        .children(snapshot.nodes.iter().enumerate().map(|(index, name)| {
            let chosen = selected == Some(name);
            let node = name.clone();
            let fixed = snapshot.node_strategy == "manual" && snapshot.nodes.first() == Some(name);
            let row = h_flex()
                .gap_2()
                .child(
                    Button::new(id("inspect-node", index))
                        .ghost()
                        .label(name.clone())
                        .tooltip(name.clone())
                        .selected(chosen)
                        .flex_1()
                        .min_w_0()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_node = (wide || !chosen).then(|| node.clone());
                            cx.notify();
                        })),
                )
                .when(fixed, |row| row.child(div().text_xs().child("已固定")));
            v_flex().child(row).when(!wide && chosen, |row| {
                row.child(node_detail(view, snapshot, name, cx))
            })
        }));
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
    let list = v_flex()
        .gap_3()
        .child(card(
            view.dark,
            format!("节点 · {}", snapshot.nodes.len()),
            nodes,
        ))
        .child(policy);
    let details = v_flex()
        .gap_3()
        .children(
            selected
                .filter(|_| wide)
                .map(|name| node_detail(view, snapshot, name, cx)),
        )
        .child(card(view.dark, "协议与能力", protocol_rows));
    columns(wide, list, details).into_any_element()
}

fn node_detail(
    view: &Desktop,
    snapshot: &passgo_control::Snapshot,
    name: &str,
    cx: &mut Context<Desktop>,
) -> Div {
    let protocols = &snapshot.protocol_catalog;
    let tests = h_flex().flex_wrap().gap_2().children(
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
                    (snapshot.running && snapshot.url_test.is_some()).then(|| Command::TestNode {
                        expected_instance: snapshot.instance.clone(),
                        expected_generation: snapshot.generation,
                        name: name.to_owned(),
                        protocol: entry.key.clone(),
                    }),
                    cx,
                )
                .disabled(
                    view.measuring
                        || view.pending
                        || view.uncertain
                        || !snapshot.running
                        || snapshot.url_test.is_none()
                        || snapshot.url_test.as_ref().is_some_and(|test| test.busy),
                )
            }),
    );
    let pin = dashboard::action(
        view,
        "pin-node",
        "固定此节点",
        dashboard::expected(view, |s| Command::SelectNode {
            expected_instance: s.instance.clone(),
            expected_generation: s.generation,
            name: name.to_owned(),
            strategy: "manual".into(),
        }),
        cx,
    )
    .selected(
        snapshot.node_strategy == "manual"
            && snapshot.nodes.first().is_some_and(|node| node == name),
    );
    let mut content = v_flex().gap_2().child(pin).child(tests);
    if let Some(test) = &snapshot.url_test {
        for sample in test.samples.iter().filter(|sample| sample.node == name) {
            content = content.child(div().text_sm().child(format!(
                "{} / {} · {} · 样本年龄 {} · {}",
                sample.protocol,
                sample.carrier,
                sample.delay_ms.map_or("未测".into(), |n| format!("{n} ms")),
                sample.age_ms.map_or("未知".into(), |n| format!("{n} ms")),
                sample.reason
            )));
        }
    } else {
        content = content.child(div().text_sm().child("未配置 URLTest，无法主动测量"));
    }
    for path in snapshot.paths.iter().filter(|path| path.node == name) {
        let native = path.carrier.eq_ignore_ascii_case("h3") && path.native_udp == Some(true);
        let transport = if path.carrier.eq_ignore_ascii_case("h2") {
            "UDP 流内封装"
        } else if native && path.folio_repair == Some(true) {
            "已协商 H3 数据报，可用 Folio 修复"
        } else if native {
            "已协商 H3 数据报"
        } else {
            "未确认原生数据报"
        };
        content = content.child(
            div()
                .text_sm()
                .child(format!("{} · {transport} · {}", path.carrier, path.reason)),
        );
        if let Some(q) = &path.quality {
            content = content.child(div().text_sm().child(format!(
                "QUIC RTT {} ms · 累计丢失 / 已发 {} / {} · 载荷 MTU {} B",
                q.rtt_ms, q.lost_packets, q.sent_packets, q.datagram_mtu
            )));
        }
    }
    card(view.dark, name.to_owned(), content)
}
