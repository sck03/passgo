use super::profiles::profile_fields;
use super::*;
use crate::app::Desktop;
use passgo_control::profile::{Action, rules::Edit};
pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let kinds =
        h_flex()
            .flex_wrap()
            .gap_2()
            .children(
                [
                    (passgo_control::profile::rules::Kind::Route, "路由规则"),
                    (passgo_control::profile::rules::Kind::Dns, "DNS规则"),
                ]
                .map(|(kind, label)| {
                    Button::new(id("kind", label))
                        .label(label)
                        .selected(view.rule_kind == kind)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.rule.is_some() {
                                this.notice = "请先保存或丢弃当前规则草稿".into();
                                cx.notify();
                                return;
                            }
                            this.rule_kind = kind;
                            this.file(Action::Rules { kind, offset: 0 }, cx);
                        }))
                }),
            )
            .child(Button::new("new-rule").label("新建").on_click(cx.listener(
                |this, _, _, cx| {
                    this.file(
                        Action::Rule {
                            kind: this.rule_kind,
                            index: None,
                        },
                        cx,
                    )
                },
            )));
    let list = v_flex().gap_2().children(
        view.rule_page
            .as_ref()
            .map(|page| {
                page.items
                    .iter()
                    .map(|item| {
                        let index = item.index;
                        Button::new(("rule", index))
                            .label(item.name.clone())
                            .tooltip(item.name.clone())
                            .selected(
                                view.rule
                                    .as_ref()
                                    .is_some_and(|rule| rule.index == Some(index)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.file(
                                    Action::Rule {
                                        kind: this.rule_kind,
                                        index: Some(index),
                                    },
                                    cx,
                                )
                            }))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );
    let mut sidebar = v_flex()
        .gap_3()
        .child(kinds)
        .child(super::profiles::disk_drafts(view, true, cx))
        .child(card(view.dark, "规则列表", list));
    let mut body = v_flex().gap_3();
    if let Some(rule) = &view.rule {
        let tree = v_flex().gap_1().children(rule.rows.iter().map(|row| {
            let selection = row.path.clone();
            Button::new(id("tree", selection.join("/")))
                .label(format!("{}{}", "  ".repeat(row.depth.min(8)), row.label))
                .selected(rule.selection == selection)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_rule(None, Some(selection.clone()), cx)
                }))
        }));
        let properties = profile_fields(view, &rule.fields, cx);
        let edit =
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("rule-fields")
                        .label("更新草稿字段")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.edit_rule(
                                Some(Edit::Fields {
                                    values: this.rule_drafts.clone(),
                                }),
                                None,
                                cx,
                            )
                        })),
                )
                .children(["all", "any", "not"].map(|branch| {
                    Button::new(id("wrap", branch))
                        .label(branch.to_uppercase())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_rule(
                                Some(Edit::Wrap {
                                    branch: branch.into(),
                                }),
                                None,
                                cx,
                            )
                        }))
                }))
                .child(
                    Button::new("add-condition")
                        .label("新增条件")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.edit_rule(
                                Some(Edit::Add {
                                    branch: "condition".into(),
                                }),
                                None,
                                cx,
                            )
                        })),
                )
                .child(Button::new("remove-condition").label("删除条件").on_click(
                    cx.listener(|this, _, _, cx| this.edit_rule(Some(Edit::Remove), None, cx)),
                ))
                .child(Button::new("copy-condition").label("复制条件").on_click(
                    cx.listener(|this, _, _, cx| this.edit_rule(Some(Edit::Copy), None, cx)),
                ))
                .children(
                    [(-1, "上移条件"), (1, "下移条件")].map(|(direction, label)| {
                        Button::new(id("move-condition", direction))
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit_rule(Some(Edit::Move { direction }), None, cx)
                            }))
                    }),
                );
        body = body
            .child(card(view.dark, "结构化条件", tree))
            .child(card(view.dark, "属性", properties))
            .child(edit);
    }
    if let Some(page) = &view.rule_page {
        sidebar = sidebar.child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("rule-first")
                        .label("首页")
                        .disabled(view.file_pending)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.file(
                                Action::Rules {
                                    kind: this.rule_kind,
                                    offset: 0,
                                },
                                cx,
                            )
                        })),
                )
                .child(
                    Button::new("rule-next")
                        .label("下一页")
                        .disabled(view.file_pending || page.offset + page.items.len() >= page.total)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(p) = &this.rule_page {
                                this.file(
                                    Action::Rules {
                                        kind: this.rule_kind,
                                        offset: p.offset + p.items.len(),
                                    },
                                    cx,
                                );
                            }
                        })),
                )
                .child(div().text_sm().child(format!("共 {} 条规则", page.total))),
        );
    }
    if let Some(rule) = &view.rule
        && let Some(index) = rule.index
    {
        let revision = rule.revision.clone();
        let kind = rule.kind;
        body = body.child(
            Button::new("delete-rule")
                .label("删除整条规则")
                .disabled(view.preview_blocked())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.review_action(
                        "删除规则",
                        "确认删除此规则；文件保存后仍须单独应用至核心。",
                        Action::RemoveRule {
                            revision: revision.clone(),
                            kind,
                            index,
                            output: None,
                        },
                        cx,
                    )
                })),
        );
        body = body.child(
            h_flex()
                .gap_2()
                .children(
                    [(-1, "上移规则"), (1, "下移规则")].map(|(direction, label)| {
                        let revision = rule.revision.clone();
                        let target = index.checked_add_signed(direction);
                        Button::new(id("root-move", direction))
                            .label(label)
                            .disabled(
                                view.preview_blocked()
                                    || target.is_none()
                                    || target.is_some_and(|i| {
                                        view.rule_page.as_ref().is_none_or(|p| i >= p.total)
                                    }),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(to) = target {
                                    this.review_action(
                                        "调整规则顺序",
                                        "顺序影响首次命中的规则；确认后保存到文件。",
                                        Action::MoveRule {
                                            revision: revision.clone(),
                                            kind,
                                            from: index,
                                            to,
                                            output: None,
                                        },
                                        cx,
                                    );
                                }
                            }))
                    }),
                ),
        );
    }
    if view.rule_kind == passgo_control::profile::rules::Kind::Route {
        let identity = view
            .snapshot
            .as_ref()
            .and_then(|s| s.resources.capabilities.get("process_identity"))
            .map_or("当前核心的身份采集能力未知", String::as_str);
        body = body.child(
            div()
                .text_sm()
                .child(format!("进程规则可编辑，命中取决于可信身份。{identity}")),
        );
    }
    body = body.child(offline(view, cx));
    columns(view.content_width >= 820., sidebar, body).into_any_element()
}

fn offline(view: &Desktop, cx: &mut Context<Desktop>) -> Div {
    let mut controls = v_flex()
        .gap_2()
        .child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .children(["tcp", "udp", "A", "AAAA"].map(|kind| {
                    Button::new(id("offline", kind))
                        .label(kind.to_uppercase())
                        .selected(view.explain_type == kind)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.explain_type = kind;
                            this.explanation = None;
                            cx.notify();
                        }))
                })),
        )
        .child(Input::new(&view.explain_host))
        .when(matches!(view.explain_type, "tcp" | "udp"), |row| {
            row.child(Input::new(&view.explain_port))
        })
        .child(
            Button::new("explain")
                .label("解释匹配结果")
                .disabled(
                    view.file_pending || view.path_changed(cx) || view.path.as_os_str().is_empty(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.explain(cx))),
        );
    if let Some(result) = &view.explanation {
        controls = controls.child(div().text_sm().child(result.clone()));
    }
    card(view.dark, "离线试算 · 使用已保存配置，不联网", controls)
}
