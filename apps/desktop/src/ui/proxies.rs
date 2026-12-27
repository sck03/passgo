use super::*;
use crate::app::Desktop;
use passgo_control::Command;
pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let s = view.snapshot.as_ref();
    let protocols = s
        .map(|s| s.protocol_catalog.clone())
        .unwrap_or_else(passgo_control::protocol_catalog);
    let protocol_buttons = h_flex()
        .flex_wrap()
        .gap_2()
        .children(protocols.iter().map(|entry| {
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
        }));
    let groups = s.map(|s| s.proxy_groups.clone()).unwrap_or_default();
    let group_cards = v_flex().gap_3().children(groups.into_iter().map(|group| {
        let buttons = h_flex().flex_wrap().gap_2().children(
            group
                .member_indices
                .into_iter()
                .filter_map(|index| s.and_then(|s| s.nodes.get(index as usize)).cloned())
                .map(|name| {
                    dashboard::action(
                        view,
                        id("group", format!("{}:{name}", group.name)),
                        name.clone(),
                        dashboard::expected(view, |s| Command::SelectGroup {
                            expected_instance: s.instance.clone(),
                            expected_generation: s.generation,
                            group: group.name.clone(),
                            member: name.clone(),
                        }),
                        cx,
                    )
                }),
        );
        card(view.dark, group.name, buttons)
    }));
    let strategies = h_flex().flex_wrap().gap_2().children(
        [
            ("manual", "手动"),
            ("fallback", "有序回退"),
            ("urltest", "延迟优选"),
            ("auto", "自动"),
        ]
        .map(|(strategy, label)| {
            dashboard::action(
                view,
                id("protocol-strategy", strategy),
                label,
                s.and_then(|s| {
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
        }),
    );
    let nodes = v_flex()
        .gap_3()
        .children(s.into_iter().flat_map(|s| s.nodes.iter()).map(|name| {
            let node_name = name.clone();
            let tests = h_flex()
                .flex_wrap()
                .gap_2()
                .children(protocols.iter().map(|p| {
                    dashboard::action(
                        view,
                        id("test", format!("{name}:{}", p.key)),
                        format!("测量 {}", p.label),
                        s.filter(|s| s.url_test.is_some())
                            .map(|s| Command::TestNode {
                                expected_instance: s.instance.clone(),
                                expected_generation: s.generation,
                                name: name.clone(),
                                protocol: p.key.clone(),
                            }),
                        cx,
                    )
                    .disabled(
                        view.measuring || view.pending || s.is_none_or(|s| s.url_test.is_none()),
                    )
                }));
            card(
                view.dark,
                node_name.clone(),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex().flex_wrap().gap_2().children(
                            [
                                ("manual", "固定此节点"),
                                ("fallback", "有序回退"),
                                ("urltest", "延迟优选"),
                                ("auto", "自动选择"),
                            ]
                            .map(|(strategy, label)| {
                                dashboard::action(
                                    view,
                                    id("select-node", format!("{name}:{strategy}")),
                                    label,
                                    dashboard::expected(view, |s| Command::SelectNode {
                                        expected_instance: s.instance.clone(),
                                        expected_generation: s.generation,
                                        name: node_name.clone(),
                                        strategy: strategy.into(),
                                    }),
                                    cx,
                                )
                            }),
                        ),
                    )
                    .child(tests),
            )
        }));
    let measurement = s
        .and_then(|s| {
            s.nodes
                .first()
                .zip(s.protocol_order.first())
                .map(|(name, protocol)| Command::TestNode {
                    expected_instance: s.instance.clone(),
                    expected_generation: s.generation,
                    name: name.clone(),
                    protocol: protocol.clone(),
                })
        })
        .filter(|_| s.is_some_and(|s| s.url_test.is_some()));
    v_flex()
        .gap_4()
        .child(card(view.dark, "代理协议", protocol_buttons))
        .child(card(view.dark, "协议选择策略", strategies))
        .child(nodes)
        .child(card(view.dark, "命名节点组", group_cards))
        .child(card(
            view.dark,
            "按需测量",
            dashboard::action(view, "measure", "测量首个节点与协议", measurement, cx)
                .disabled(view.measuring || view.pending || s.is_none_or(|s| s.url_test.is_none())),
        ))
        .into_any_element()
}
