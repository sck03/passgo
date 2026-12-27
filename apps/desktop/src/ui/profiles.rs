use super::*;
use crate::{app::Desktop, controller::Work};
use passgo_control::{Command, profile::Action};
use std::path::PathBuf;
pub(super) fn profile_fields(
    view: &Desktop,
    fields: Vec<passgo_control::profile::Field>,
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
            .get(&field.key)?
            .clone();
            let choices = if field.boolean {
                vec!["true".to_string(), "false".to_string()]
            } else {
                field.choices.clone()
            };
            let control = if choices.is_empty() {
                state.render()
            } else {
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(choices.into_iter().map(|value| {
                        let key = field.key.clone();
                        let selected = state.value(cx).as_ref() == value;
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
                    .child(div().font_medium().child(field.label))
                    .child(control)
                    .child(div().text_xs().opacity(0.7).child(field.hint)),
            )
        }))
}

pub(super) fn render(view: &Desktop, cx: &mut Context<Desktop>) -> AnyElement {
    let tabs = h_flex().flex_wrap().gap_2().children(
        [
            ("nodes", "节点"),
            ("proxy_groups", "节点组"),
            ("dns", "DNS"),
            ("tun", "入站与TUN"),
            ("transport", "传输与资源"),
            ("subscription", "来源与更新"),
        ]
        .map(|(key, label)| {
            Button::new(id("section", key))
                .label(label)
                .selected(view.section == key)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.section = key.into();
                    cx.notify();
                }))
        }),
    );
    let fields = view
        .profile
        .as_ref()
        .map(|p| {
            p.fields
                .iter()
                .filter(|f| view.visible_section(&f.section))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let file = card(
        view.dark,
        "本地配置",
        v_flex().gap_3().child(Input::new(&view.input_path)).child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("choose-profile")
                        .label("选择文件")
                        .disabled(view.file_pending)
                        .on_click(cx.listener(|this, _, _, cx| this.choose(false, cx))),
                )
                .child(
                    Button::new("load-profile")
                        .label("读取配置")
                        .disabled(view.file_pending)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.load_path(
                                PathBuf::from(this.input_path.read(cx).value().as_ref()),
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new("apply-profile")
                        .label("应用至核心")
                        .disabled(
                            view.pending
                                || view.uncertain
                                || view.snapshot.is_none()
                                || !view.drafts.is_empty()
                                || view.rule.is_some(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(s) = &this.snapshot {
                                this.control(
                                    Command::ApplyFile {
                                        expected_instance: s.instance.clone(),
                                        expected_generation: s.generation,
                                        path: this.path.to_string_lossy().into_owned(),
                                    },
                                    cx,
                                );
                            }
                        })),
                )
                .child(
                    Button::new("restart-profile")
                        .label("重启加载配置")
                        .disabled(
                            view.pending
                                || view.uncertain
                                || view.snapshot.is_none()
                                || !view.drafts.is_empty()
                                || view.rule.is_some(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(s) = &this.snapshot {
                                this.control(
                                    Command::RestartFile {
                                        expected_instance: s.instance.clone(),
                                        expected_generation: s.generation,
                                        path: this.path.to_string_lossy().into_owned(),
                                    },
                                    cx,
                                );
                            }
                        })),
                ),
        ),
    );
    let source = card(
        view.dark,
        "完整配置来源",
        v_flex()
            .gap_3()
            .child(Input::new(&view.input_url))
            .child(
                Button::new("scan-qr")
                    .label("读取PNG二维码")
                    .disabled(view.file_pending)
                    .on_click(cx.listener(|this, _, _, cx| this.choose(true, cx))),
            )
            .child(
                Button::new("download")
                    .label("下载到新候选文件")
                    .disabled(
                        view.file_pending
                            || view.path.as_os_str().is_empty()
                            || !view.drafts.is_empty()
                            || view.rule.is_some(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let url = this.input_url.read(cx).value().to_string();
                        let path = this.path.with_extension("candidate.yaml");
                        match this.controller.send(Work::Download(url, path)) {
                            Ok(()) => this.file_pending = true,
                            Err(error) => this.notice = error,
                        }
                        cx.notify();
                    })),
            )
            .child(gpui_kit::component::input::Textarea::new(&view.input_raw))
            .child(
                Button::new("import-text")
                    .label("预览粘贴的完整配置")
                    .disabled(view.file_pending)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let text = this.input_raw.read(cx).value().to_string();
                        if this.file_uncertain || this.path.as_os_str().is_empty() {
                            return;
                        }
                        this.file_ticket = this.file_ticket.wrapping_add(1);
                        this.submitted_epoch = this.draft_epoch;
                        if this
                            .controller
                            .send(Work::Import(this.path.clone(), text, this.file_ticket))
                            .is_ok()
                        {
                            this.file_pending = true;
                        }
                        cx.notify();
                    })),
            ),
    );
    v_flex()
        .gap_4()
        .child(file)
        .child(tabs)
        .child(card(
            view.dark,
            "配置字段",
            profile_fields(view, fields, cx),
        ))
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("save-fields")
                        .primary()
                        .label("预览并保存")
                        .disabled(view.file_pending || view.profile.is_none())
                        .on_click(cx.listener(|this, _, _, cx| this.save_fields(cx))),
                )
                .child(
                    Button::new("verify-file")
                        .label("只读检查")
                        .disabled(view.profile.is_none() || view.file_pending)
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
                    Button::new("discard-drafts")
                        .label("丢弃未保存草稿")
                        .disabled(view.file_pending)
                        .on_click(cx.listener(|this, _, _, cx| this.discard_drafts(cx))),
                ),
        )
        .child(source)
        .child(Button::new("private-backup").label("导出私密备份（包含认证信息）").disabled(view.file_pending || view.path.as_os_str().is_empty()).on_click(cx.listener(|this, _, _, cx| this.backup(cx))))
        .child(card(view.dark, "文件维护", v_flex().gap_3().child(
            h_flex().flex_wrap().gap_2()
                .child(Button::new("save-as").label("另存为新配置").disabled(view.file_pending || view.profile.is_none()).on_click(cx.listener(|this, _, _, cx| this.save_as(cx))))
                .child(Button::new("profile-history").label("读取历史版本").disabled(view.file_pending).on_click(cx.listener(|this, _, _, cx| this.file(Action::History {}, cx))))
                .child(Button::new("clear-fake-ip").label("重置停止配置的Fake-IP库").disabled(view.file_pending || view.profile.is_none() || view.snapshot.as_ref().is_some_and(|s| s.running)).on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = &this.profile { this.review_action("重置持久Fake-IP", "仅对停止配置执行，原有映射将失效；核心将核对文件和数据库所有权。", Action::ClearFakeIpCache { revision: p.revision.clone() }, cx); }
                })))
        ).children(view.history.as_ref().and_then(|h| h.as_array()).into_iter().flatten().filter_map(|h| {
            let revision = h["revision"].as_str()?.to_owned();
            Some(Button::new(id("history", &revision)).label(format!("{} · {} B · 预览恢复", &revision[..revision.len().min(12)], h["bytes"]))
                .disabled(view.file_pending || !view.drafts.is_empty() || view.rule.is_some())
                .on_click(cx.listener(move |this, _, _, cx| this.restore(revision.clone(), cx))))
        }))))
        .into_any_element()
}
