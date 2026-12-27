use super::*;

impl Desktop {
    pub fn prepare_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rules = self.page == Page::Rules;
        let fields = if self.page == Page::Rules {
            self.rule.as_ref().map(|r| r.fields.clone())
        } else {
            self.profile.as_ref().map(|p| {
                p.fields
                    .iter()
                    .filter(|f| self.visible_field(f))
                    .cloned()
                    .collect()
            })
        };
        for field in fields.unwrap_or_default() {
            if (if rules {
                &self.rule_fields
            } else {
                &self.fields
            })
            .contains_key(&field.key)
            {
                continue;
            }
            if matches!(field.input.as_str(), "lines" | "numbers") {
                let state = cx.new(|cx| {
                    let mut input = TextareaState::new(window, cx).placeholder(field.label.clone());
                    input.set_value(field.value.clone(), window, cx);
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
                    self.rule_fields.insert(field.key, Editor::Lines(state));
                    self.rule_subscriptions.push(subscription);
                } else {
                    self.fields.insert(field.key, Editor::Lines(state));
                    self.field_subscriptions.push(subscription);
                }
            } else {
                let state = cx.new(|cx| {
                    let mut input = InputState::new(window, cx)
                        .placeholder(field.label.clone())
                        .masked(field.sensitive)
                        .validate(|text, _| text.len() <= 8192);
                    input.set_value(field.value.clone(), window, cx);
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
                    self.rule_fields.insert(field.key, Editor::Line(state));
                    self.rule_subscriptions.push(subscription);
                } else {
                    self.fields.insert(field.key, Editor::Line(state));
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

    pub fn visible_section(&self, section: &str) -> bool {
        match self.section.as_str() {
            "transport" => matches!(section, "transport" | "resources" | "url_test"),
            "tun" => matches!(section, "tun" | "inbound"),
            "subscription" => matches!(section, "subscription" | "profile_source" | "updates"),
            "other" => !matches!(
                section,
                "nodes"
                    | "proxy_groups"
                    | "dns"
                    | "tun"
                    | "inbound"
                    | "transport"
                    | "resources"
                    | "url_test"
                    | "subscription"
                    | "profile_source"
                    | "updates"
            ),
            _ => section == self.section,
        }
    }

    pub fn visible_field(&self, field: &profile::Field) -> bool {
        self.visible_section(&field.section)
            && (field.section != "nodes"
                || field
                    .key
                    .starts_with(&format!("nodes.{}.", self.profile_node)))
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
        if selection.is_some() && !self.rule_drafts.is_empty() {
            self.notice = "请先更新当前字段到规则草稿，再切换条件".into();
            cx.notify();
            return;
        }
        if let Some(rule) = &self.rule {
            self.file(
                Action::Draft {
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
