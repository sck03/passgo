use super::*;

impl Desktop {
    pub const SECTIONS: [(&'static str, &'static str, &'static [&'static str]); 7] = [
        ("nodes", "节点", &["nodes"]),
        ("proxy_groups", "节点组", &["proxy_groups"]),
        ("dns", "DNS", &["dns"]),
        ("tun", "入站与 TUN", &["tun", "inbound"]),
        (
            "transport",
            "传输与资源",
            &["transport", "resources", "url_test"],
        ),
        (
            "subscription",
            "订阅与更新",
            &["subscription", "profile_source", "updates"],
        ),
        ("other", "其他", &[]),
    ];

    pub fn prepare_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rules = self.page == Page::Rules;
        let fields = if rules {
            self.rule.as_ref().map(|r| r.fields.as_slice())
        } else {
            self.profile.as_ref().map(|p| p.fields.as_slice())
        };
        for field in fields.unwrap_or_default() {
            if !rules && !self.visible_field(field) {
                continue;
            }
            if (if rules {
                &self.rule_fields
            } else {
                &self.fields
            })
            .contains_key(&field.key)
            {
                continue;
            }
            let initial = (if rules {
                &self.rule_drafts
            } else {
                &self.drafts
            })
            .get(&field.key)
            .unwrap_or(&field.value);
            if matches!(field.input.as_str(), "lines" | "numbers") {
                let state = cx.new(|cx| {
                    let mut input = TextareaState::new(window, cx).placeholder(field.label.clone());
                    input.set_value(initial.clone(), window, cx);
                    input
                });
                let key = field.key.clone();
                let value = state.clone();
                let original = field.value.clone();
                let subscription = cx.subscribe_in(
                    &state,
                    window,
                    move |this, _, event: &InputEvent, window, cx| {
                        if matches!(event, InputEvent::Change) {
                            let text = value.read(cx).value().to_string();
                            if text.len() > 8192 {
                                let previous = (if rules {
                                    &this.rule_drafts
                                } else {
                                    &this.drafts
                                })
                                .get(&key)
                                .cloned()
                                .unwrap_or_else(|| original.clone());
                                value.update(cx, |input, cx| input.set_value(previous, window, cx));
                                this.notice = "字段最多8192字节，超长输入未保留".into();
                                cx.notify();
                                return;
                            }
                            (if rules {
                                &mut this.rule_drafts
                            } else {
                                &mut this.drafts
                            })
                            .insert(key.clone(), text);
                            this.draft_epoch = this.draft_epoch.wrapping_add(1);
                            cx.notify();
                        }
                    },
                );
                if rules {
                    self.rule_fields
                        .insert(field.key.clone(), Editor::Lines(state));
                    self.rule_subscriptions.push(subscription);
                } else {
                    self.fields.insert(field.key.clone(), Editor::Lines(state));
                    self.field_subscriptions.push(subscription);
                }
            } else {
                let state = cx.new(|cx| {
                    let mut input = InputState::new(window, cx)
                        .placeholder(field.label.clone())
                        .masked(field.sensitive)
                        .validate(|text, _| text.len() <= 8192);
                    input.set_value(initial.clone(), window, cx);
                    input
                });
                let key = field.key.clone();
                let value = state.clone();
                let subscription =
                    cx.subscribe_in(&state, window, move |this, _, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            (if rules {
                                &mut this.rule_drafts
                            } else {
                                &mut this.drafts
                            })
                            .insert(key.clone(), value.read(cx).value().to_string());
                            this.draft_epoch = this.draft_epoch.wrapping_add(1);
                            cx.notify();
                        }
                    });
                if rules {
                    self.rule_fields
                        .insert(field.key.clone(), Editor::Line(state));
                    self.rule_subscriptions.push(subscription);
                } else {
                    self.fields.insert(field.key.clone(), Editor::Line(state));
                    self.field_subscriptions.push(subscription);
                }
            }
        }
    }

    pub fn set_field(
        &mut self,
        key: String,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rules = self.page == Page::Rules;
        if let Some(input) = (if rules {
            &self.rule_fields
        } else {
            &self.fields
        })
        .get(&key)
        {
            input.set(value.clone(), window, cx);
            (if rules {
                &mut self.rule_drafts
            } else {
                &mut self.drafts
            })
            .insert(key, value);
            self.draft_epoch = self.draft_epoch.wrapping_add(1);
            cx.notify();
        }
    }

    pub fn visible_field(&self, field: &profile::Field) -> bool {
        let section = Self::SECTIONS
            .iter()
            .find(|(_, _, keys)| keys.contains(&field.section.as_str()))
            .map_or("other", |(key, _, _)| *key);
        section == self.section
            && (section != "nodes"
                || field
                    .key
                    .strip_prefix("nodes.")
                    .and_then(|key| key.split_once('.'))
                    .and_then(|(index, _)| index.parse::<usize>().ok())
                    == Some(self.profile_node))
    }

    pub fn edit_rule(
        &mut self,
        edit: Option<profile::rules::Edit>,
        selection: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        if self.file_pending {
            return;
        }
        if self.rule_drafts.values().any(|v| v.len() > 8192) {
            self.notice = "规则字段超过8192字节".into();
            cx.notify();
            return;
        }
        if !self.rule_drafts.is_empty()
            && !matches!(edit, Some(profile::rules::Edit::Fields { .. }))
        {
            self.notice = "请先更新当前字段到规则草稿，再切换条件".into();
            cx.notify();
            return;
        }
        if let Some(rule) = &self.rule {
            self.file(
                Action::Draft {
                    index: rule.index,
                    revision: rule.revision.clone(),
                    kind: rule.kind,
                    document: rule.document.clone(),
                    selection: selection.unwrap_or_else(|| rule.selection.clone()),
                    edit,
                },
                cx,
            );
        }
    }
}
