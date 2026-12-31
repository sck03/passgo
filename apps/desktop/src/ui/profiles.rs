use super::*;
use crate::app::Desktop;
use passgo_control::{Command, profile::Action};
use std::path::PathBuf;
pub(super) fn profile_fields<'a>(
    view: &Desktop,
    fields: impl IntoIterator<Item = &'a passgo_control::profile::Field>,
    cx: &mut Context<Desktop>,
) -> Div {
    v_flex()
        .gap_4()
        .children(fields.into_iter().filter_map(|field| {
            let state = (if view.page == Page::Rules {
                &view.rule_fields
            } else {
                &view.fields
            })
            .get(&field.key)?;
            let control = if !field.boolean && field.choices.is_empty() {
                state.render()
            } else {
                let current = state.value(cx);
                let choices = ["true", "false"]
                    .into_iter()
                    .take(if field.boolean { 2 } else { 0 })
                    .chain(
                        field
                            .choices
                            .iter()
                            .map(String::as_str)
                            .filter(|_| !field.boolean),
                    );
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(choices.map(|value| {
                        let value = value.to_owned();
                        let key = field.key.clone();
                        let selected = current.as_ref() == value;
                        Button::new(id(&key, &value))
                            .label(if field.boolean {
                                if value == "true" {
                                    "开启".to_string()
                                } else {
                                    "关闭".to_string()
                                }
                            } else {
                                value.clone()
                            })
                            .selected(selected)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_field(key.clone(), value.clone(), window, cx)
                            }))
                    }))
                    .into_any_element()
            };
            Some(
                v_flex()
                    .gap_1()
                    .child(div().font_medium().child(field.label.clone()))
                    .child(control)
                    .when(!field.hint.is_empty(), |row| {
                        row.child(div().text_xs().opacity(0.7).child(field.hint.clone()))
                    }),
            )
        }))
}

pub(super) fn disk_drafts(
    view: &Desktop,
    rules: bool,
    cx: &mut Context<Desktop>,
) -> impl IntoElement {
    let blocked =
        view.preview_blocked() || view.path_changed(cx) || view.path.as_os_str().is_empty();
    let editing = if rules {
        view.rule.is_some()
    } else {
        !view.drafts.is_empty()
    };
    h_flex()
        .flex_wrap()
        .gap_2()
        .child(
            Button::new("draft-save")
                .label("保存私有草稿")
                .disabled(blocked || !editing)
                .on_click(cx.listener(move |this, _, _, cx| this.save_draft(rules, cx))),
        )
        .child(
            Button::new("draft-read")
                .label("恢复磁盘草稿")
                .disabled(blocked || editing)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.file(
                        if rules {
                            Action::ReadRuleDraft {}
                        } else {
                            Action::ReadDraft {}
                        },
                        cx,
                    )
                })),
        )
        .child(
            Button::new("draft-clear")
                .label("清除磁盘草稿")
                .disabled(blocked)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.review_action(
                        "清除磁盘草稿",
                        "仅清除此文件对应的磁盘草稿，表单保持不变。",
                        if rules {
                            Action::ClearRuleDraft {}
                        } else {
                            Action::ClearDraft {}
                        },
                        cx,
                    )
                })),
        )
        .child(div().text_xs().child("有效期 24 小时，排除敏感字段"))
}

pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let busy = view.preview_blocked();
    let blocked =
        busy || !view.drafts.is_empty() || view.rule.is_some() || !view.rule_drafts.is_empty();
    let path_changed = view.path_changed(cx);
    let apply_disabled =
        blocked || path_changed || view.pending || view.uncertain || view.snapshot.is_none();
    let same_file = view
        .snapshot
        .as_ref()
        .zip(view.profile.as_ref())
        .is_some_and(|(s, p)| !s.profile_id.is_empty() && s.profile_id == p.profile_id);
    let restart_disabled = apply_disabled
        || view.profile.as_ref().is_none_or(|p| p.revision == "absent")
        || view
            .snapshot
            .as_ref()
            .is_some_and(|s| s.tun_configured || s.egress_managed);
    let file = card(
        view.dark,
        "本地配置",
        v_flex().gap_3().child(Input::new(&view.input_path)).child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("choose-profile")
                        .label("选择文件")
                        .disabled(view.file_pending || view.review.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.choose(false, cx))),
                )
                .child(
                    Button::new("load-profile")
                        .label("读取配置")
                        .primary()
                        .disabled(
                            view.file_pending
                                || view.review.is_some()
                                || view.input_path.read(cx).value().trim().is_empty(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_path(
                                PathBuf::from(this.input_path.read(cx).value().as_ref()),
                                cx,
                            );
                        })),
                )
                .when(view.profile.is_some(), |row| {
                    row.child(
                        Button::new("apply-profile")
                            .label("应用至核心")
                            .disabled(apply_disabled || !same_file)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let (Some(s), Some(profile)) = (&this.snapshot, &this.profile) {
                                    this.control(
                                        Command::ApplyFile {
                                            expected_instance: s.instance.clone(),
                                            expected_generation: s.generation,
                                            source_revision: profile.revision.clone(),
                                            active_revision: s.active_revision.clone(),
                                            path: this.path.to_string_lossy().into_owned(),
                                        },
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new("restart-profile")
                            .label(if same_file {
                                "重启加载配置"
                            } else {
                                "切换文件并重启"
                            })
                            .disabled(restart_disabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let (Some(s), Some(profile)) = (&this.snapshot, &this.profile) {
                                    this.control(
                                        Command::RestartFile {
                                            expected_instance: s.instance.clone(),
                                            expected_generation: s.generation,
                                            source_revision: profile.revision.clone(),
                                            active_revision: s.active_revision.clone(),
                                            path: this.path.to_string_lossy().into_owned(),
                                        },
                                        cx,
                                    );
                                }
                            })),
                    )
                }),
        ),
    );
    let import_disabled = !view.import_ready(cx);
    let source = |cx: &mut Context<Desktop>| {
        card(
            view.dark,
            "在线订阅与导入",
            v_flex()
                .gap_3()
                .child(div().text_sm().child(if view.profile.is_some() && path_changed {
                    "路径已更改，请重新读取或恢复原路径"
                } else if view.profile.is_none() {
                    "使用 VPS 的桌面完整配置链接，下载后预览确认。留空本地路径可选择保存位置。"
                } else {
                    "完整订阅需预览后保存。仅节点链接请填入更新设置。"
                }))
                .child(Input::new(&view.input_url))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("scan-qr")
                                .label("读取 PNG 二维码")
                                .disabled(view.file_pending || view.review.is_some())
                                .on_click(cx.listener(|this, _, _, cx| this.choose(true, cx))),
                        )
                        .child(
                            Button::new("download")
                                .label("下载并预览")
                                .primary()
                                .disabled(import_disabled || view.input_url.read(cx).value().trim().is_empty())
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.import_profile(true, cx)),
                                ),
                        ),
                )
                .child(gpui_kit::component::input::Textarea::new(&view.input_raw))
                .child(
                    Button::new("import-text")
                        .label("预览粘贴的完整配置")
                        .disabled(import_disabled || view.input_raw.read(cx).value().is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.import_profile(false, cx))),
                ),
        )
    };
    let Some(profile) = &view.profile else {
        return columns(view.content_width >= 820., file, source(cx)).into_any_element();
    };
    let mut tabs = v_flex().gap_2();
    for (heading, advanced) in [("常用", false), ("高级", true)] {
        let mut row = h_flex()
            .flex_wrap()
            .gap_2()
            .child(div().text_sm().child(heading));
        for (key, label, _) in Desktop::SECTIONS {
            if matches!(key, "nodes" | "proxy_groups" | "tun") == advanced {
                continue;
            }
            row = row.child(
                Button::new(id("section", key))
                    .label(label)
                    .selected(view.section == key)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = key.into();
                        cx.notify();
                    })),
            );
        }
        if !advanced {
            row = row.child(
                Button::new("profile-rules")
                    .label("有序规则")
                    .on_click(cx.listener(|this, _, _, cx| this.navigate(Page::Rules, cx))),
            );
        }
        tabs = tabs.child(row);
    }
    let mut content = v_flex()
        .gap_3()
        .child(file)
        .child(disk_drafts(view, false, cx))
        .child(tabs);
    if view.section == "nodes" {
        let names = profile
            .nodes
            .iter()
            .map(|node| node.name.as_str())
            .chain(std::iter::once("添加节点"));
        content = content.child(h_flex().flex_wrap().gap_2().children(names.enumerate().map(
            |(index, label)| {
                Button::new(id("profile-node", index))
                    .label(label.to_owned())
                    .selected(view.profile_node == index)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.profile_node = index;
                        cx.notify();
                    }))
            },
        )));
        if let Some(node) = profile.nodes.get(view.profile_node) {
            let name = node.name.clone();
            let revision = profile.revision.clone();
            content = content.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("ca-import")
                            .label("导入节点证书")
                            .disabled(blocked || path_changed)
                            .on_click(cx.listener(|this, _, _, cx| this.choose_ca(cx))),
                    )
                    .child(
                        Button::new("ca-clear")
                            .label("移除私有证书")
                            .disabled(!node.private_ca || blocked || path_changed)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.review_action(format!("移除节点 {name} 的私有信任"),
                        "此节点将改用内置公信根，仍校验证书。保留可能被其他配置引用的证书文件。",
                        Action::ClearCa {revision:revision.clone(),node:name.clone()},cx)
                            })),
                    ),
            );
        }
    }
    let mut fields = profile
        .fields
        .iter()
        .filter(|f| view.visible_field(f))
        .peekable();
    let has_fields = fields.peek().is_some();
    if view.section != "subscription" {
        let body = if has_fields {
            profile_fields(view, fields, cx)
        } else {
            div().text_sm().child("此分组暂无可编辑字段")
        };
        return content
            .child(card(view.dark, "配置字段", body))
            .into_any_element();
    }
    let source = source(cx);
    content = if has_fields {
        content.child(columns(
            view.content_width >= 820.,
            source,
            card(view.dark, "更新设置", profile_fields(view, fields, cx)),
        ))
    } else {
        content.child(source)
    };
    let maintenance = h_flex()
        .flex_wrap()
        .gap_2()
        .child(
            Button::new("verify-file")
                .label("只读检查")
                .disabled(view.file_pending)
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = &this.profile {
                        this.file(
                            Action::Verify {
                                revision: p.revision.clone(),
                            },
                            cx,
                        );
                    }
                })),
        )
        .child(
            Button::new("private-backup")
                .label("导出私密备份（包含认证信息）")
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| this.backup(cx))),
        )
        .child(
            Button::new("save-as")
                .label("另存为新配置")
                .disabled(busy)
                .on_click(cx.listener(|this, _, _, cx| this.save_as(cx))),
        )
        .child(
            Button::new("profile-history")
                .label("读取历史版本")
                .disabled(view.file_pending)
                .on_click(cx.listener(|this, _, _, cx| this.file(Action::History {}, cx))),
        )
        .child(
            Button::new("clear-fake-ip")
                .label("重置已停止配置的 Fake-IP 库")
                .disabled(busy || view.snapshot.as_ref().is_some_and(|s| s.running))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = &this.profile {
                        this.review_action(
                            "重置持久Fake-IP",
                            "仅对停止配置执行，原有映射将失效；核心将核对文件和数据库所有权。",
                            Action::ClearFakeIpCache {
                                revision: p.revision.clone(),
                            },
                            cx,
                        );
                    }
                })),
        );
    content
        .child(card(
            view.dark,
            "文件维护",
            v_flex().gap_3().child(maintenance).children(
                view.history
                    .as_ref()
                    .and_then(|h| h.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|h| {
                        let revision = h["revision"].as_str()?.to_owned();
                        Some(
                            Button::new(id("history", &revision))
                                .label(format!(
                                    "{} · {} B · 预览恢复",
                                    &revision[..revision.len().min(12)],
                                    h["bytes"]
                                ))
                                .disabled(blocked)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.restore(revision.clone(), cx)
                                })),
                        )
                    }),
            ),
        ))
        .into_any_element()
}
