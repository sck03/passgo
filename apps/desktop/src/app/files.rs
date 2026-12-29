use super::*;

impl Desktop {
    pub fn path_changed(&self, cx: &App) -> bool {
        std::path::Path::new(self.input_path.read(cx).value().as_ref()) != self.path
    }

    pub fn preview_blocked(&self) -> bool {
        self.file_pending || self.file_uncertain || self.review.is_some()
    }

    pub fn import_ready(&self, cx: &App) -> bool {
        !self.preview_blocked()
            && self.drafts.is_empty()
            && self.rule.is_none()
            && self.rule_drafts.is_empty()
            && (self.profile.is_none() || !self.path_changed(cx))
    }

    pub fn import_profile(&mut self, download: bool, cx: &mut Context<Self>) {
        if !self.import_ready(cx) {
            return;
        }
        let path = PathBuf::from(self.input_path.read(cx).value().as_ref());
        if !path.as_os_str().is_empty() {
            self.stage_profile(path, download, cx);
            return;
        }
        let epoch = self.draft_epoch;
        let result = cx.prompt_for_new_path(std::path::Path::new("."), Some("passgo.yaml"));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = result.await {
                let _ = this.update(cx, |view, cx| {
                    if view.draft_epoch == epoch && view.import_ready(cx) {
                        view.pending_path = Some(path.clone());
                        view.stage_profile(path, download, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn stage_profile(&mut self, path: PathBuf, download: bool, cx: &mut Context<Self>) {
        use crate::profile::ImportSource;
        let source = if download {
            ImportSource::Subscription(self.input_url.read(cx).value().to_string())
        } else {
            ImportSource::Text(self.input_raw.read(cx).value().to_string())
        };
        self.path = path;
        self.file_ticket = self.file_ticket.wrapping_add(1);
        self.submitted_epoch = self.draft_epoch;
        let work = Work::Import(self.path.clone(), source, self.file_ticket);
        match self.controller.send(work) {
            Ok(()) => {
                self.notice = if download {
                    "正在下载并校验订阅…"
                } else {
                    "正在校验配置…"
                }
                .into();
                self.file_pending = true;
                self.file_operation = false;
            }
            Err(error) => self.notice = error,
        }
        cx.notify();
    }

    pub fn file(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.file_pending {
            return;
        }
        if self.path.as_os_str().is_empty() {
            self.notice = "请先选择本地配置路径".into();
            cx.notify();
            return;
        }
        if matches!(action, Action::Rule { .. })
            && (self.rule.is_some() || !self.rule_drafts.is_empty())
        {
            self.notice = "请先保存或丢弃当前规则草稿".into();
            cx.notify();
            return;
        }
        if matches!(action, Action::PutRule { .. }) && !self.rule_drafts.is_empty() {
            self.notice = "请先点击更新草稿字段，再保存规则".into();
            cx.notify();
            return;
        }
        let output = match &action {
            Action::Save {
                output: Some(path), ..
            } => Some(PathBuf::from(path)),
            _ => None,
        };
        let saving_rule = matches!(
            action,
            Action::PutRule { .. } | Action::MoveRule { .. } | Action::RemoveRule { .. }
        );
        let operation = action.writes_profile();
        if operation
            && ((saving_rule && !self.drafts.is_empty()) || (!saving_rule && self.rule.is_some()))
        {
            self.notice = "请先处理另一页尚未保存的草稿，避免更改其文件基准".into();
            cx.notify();
            return;
        }
        let owner = self
            .snapshot
            .as_ref()
            .filter(|_| action.edits_in_place())
            .map(Into::into);
        if owner.is_some() && (self.pending || self.uncertain) {
            self.notice = "请先核对当前核心操作，再提交文件".into();
            cx.notify();
            return;
        }
        if operation && self.path_changed(cx) {
            self.notice = "配置路径有改动，请恢复原路径或重新读取后再提交".into();
            self.next_commit = None;
            cx.notify();
            return;
        }
        if operation && self.file_uncertain {
            self.notice = "文件写入结果未知，请先只读核对；不会自动重复保存".into();
            cx.notify();
            return;
        }
        self.file_ticket = self.file_ticket.wrapping_add(1);
        self.submitted_epoch = self.draft_epoch;
        self.replace_profile = operation || self.drafts.is_empty();
        match self.controller.send(Work::Profile(
            self.path.clone(),
            Box::new(action),
            self.file_ticket,
            owner,
        )) {
            Ok(()) => {
                self.file_pending = true;
                self.file_operation = operation;
                self.result_output = output;
                self.saving_rule = saving_rule;
            }
            Err(error) => {
                self.next_commit = None;
                self.notice = error;
            }
        }
        cx.notify();
    }

    pub fn choose(&mut self, scan: bool, cx: &mut Context<Self>) {
        if self.file_pending
            || (!scan && (!self.drafts.is_empty() || self.rule.is_some() || self.review.is_some()))
        {
            self.notice = "请先保存或明确丢弃当前草稿，再选择其他文件".into();
            cx.notify();
            return;
        }
        let source = self.path.clone();
        let epoch = self.draft_epoch;
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(
                if scan {
                    "选择PNG订阅二维码"
                } else {
                    "选择YAML/TOML配置"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = result.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    if view.path != source || view.draft_epoch != epoch || view.file_pending {
                        return;
                    }
                    if scan {
                        view.file_ticket = view.file_ticket.wrapping_add(1);
                        let context = controller::FileContext {
                            path: view.path.clone(),
                            ticket: view.file_ticket,
                            epoch: view.draft_epoch,
                        };
                        if view.controller.send(Work::Scan(path, context)).is_ok() {
                            view.file_pending = true;
                            view.file_operation = false;
                        }
                    } else {
                        view.load_path(path, cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn save_fields(&mut self, cx: &mut Context<Self>) {
        if self.preview_blocked() {
            return;
        }
        if self
            .fields
            .values()
            .any(|field| field.value(cx).len() > 8192)
        {
            self.notice = "字段超过8192字节，未提交；请缩短后重新预览".into();
            cx.notify();
            return;
        }
        if let Some(profile) = &self.profile {
            let revision = profile.revision.clone();
            let mut values = self.drafts.clone();
            if revision == "absent" {
                values
                    .entry("inbound.control".into())
                    .or_insert_with(|| self.endpoint.clone());
            }
            let remove = profile::removal_sections(&profile.fields, &values);
            self.next_commit = Some(Action::Save {
                revision: revision.clone(),
                values: values.clone(),
                output: self.save_output.take(),
                confirm_remove: remove.clone(),
            });
            self.file(
                Action::Preview {
                    revision,
                    values,
                    confirm_remove: remove,
                },
                cx,
            );
        }
    }

    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.file_pending {
            return;
        }
        if self.review_epoch != self.draft_epoch {
            self.notice = "预览后草稿已变化，请重新预览".into();
            self.cancel_review(cx);
            return;
        }
        if let Some(review) = self.review.take() {
            self.file(review.action, cx);
        }
    }

    pub fn cancel_review(&mut self, cx: &mut Context<Self>) {
        if let Some(review) = self.review.take()
            && let Action::CommitImport { upload, .. } = review.action
        {
            self.file(Action::AbortImport { upload }, cx);
        }
        cx.notify();
    }

    pub fn load_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.file_pending
            || !self.drafts.is_empty()
            || self.rule.is_some()
            || self.review.is_some()
            || !self.rule_drafts.is_empty()
        {
            self.notice = "请先保存或明确丢弃当前草稿，再读取文件".into();
            cx.notify();
            return;
        }
        self.path = path.clone();
        self.pending_path = Some(path);
        self.profile = None;
        self.fields.clear();
        self.field_subscriptions.clear();
        self.history = None;
        self.rule_page = None;
        self.explanation = None;
        self.profile_node = 0;
        self.file_uncertain = false;
        self.file(Action::Inspect {}, cx);
    }

    pub fn discard_drafts(&mut self, cx: &mut Context<Self>) {
        if self.file_pending {
            return;
        }
        self.cancel_review(cx);
        if self.page == Page::Rules {
            self.rule = None;
            self.rule_drafts.clear();
            self.rule_fields.clear();
            self.rule_subscriptions.clear();
        } else {
            self.drafts.clear();
            self.fields.clear();
            self.field_subscriptions.clear();
        }
        self.draft_epoch = self.draft_epoch.wrapping_add(1);
        self.next_commit = None;
        self.notice = "当前未保存草稿已丢弃".into();
        cx.notify();
    }

    pub fn save_as(&mut self, cx: &mut Context<Self>) {
        if self.preview_blocked() || self.profile.is_none() {
            return;
        }
        let source = self.path.clone();
        let epoch = self.draft_epoch;
        let result = cx.prompt_for_new_path(
            source.parent().unwrap_or_else(|| std::path::Path::new(".")),
            Some("profile.yaml"),
        );
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = result.await {
                let _ = this.update(cx, |view, cx| {
                    if view.path != source || view.draft_epoch != epoch || view.preview_blocked() {
                        return;
                    }
                    view.save_output = Some(path.to_string_lossy().into_owned());
                    view.save_fields(cx);
                });
            }
        })
        .detach();
    }

    pub fn backup(&mut self, cx: &mut Context<Self>) {
        if self.file_pending || self.path.as_os_str().is_empty() {
            return;
        }
        let source = self.path.clone();
        let epoch = self.draft_epoch;
        let result = cx.prompt_for_new_path(
            source.parent().unwrap_or_else(|| std::path::Path::new(".")),
            Some("passgo-private-backup.yaml"),
        );
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = result.await {
                let _ = this.update(cx, |view, cx| {
                    if view.path != source || view.draft_epoch != epoch || view.file_pending {
                        return;
                    }
                    view.file_ticket = view.file_ticket.wrapping_add(1);
                    view.submitted_epoch = view.draft_epoch;
                    match view
                        .controller
                        .send(Work::Backup(source, path, view.file_ticket))
                    {
                        Ok(()) => {
                            view.file_pending = true;
                            view.file_operation = false;
                        }
                        Err(e) => view.notice = e,
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn review_action(
        &mut self,
        title: impl Into<String>,
        text: &str,
        action: Action,
        cx: &mut Context<Self>,
    ) {
        if self.preview_blocked() {
            return;
        }
        let page = match action {
            Action::ClearRuleDraft {}
            | Action::PutRule { .. }
            | Action::MoveRule { .. }
            | Action::RemoveRule { .. } => Page::Rules,
            _ => Page::Profiles,
        };
        self.scrolls[page as usize].set_offset(Default::default());
        self.review_epoch = self.draft_epoch;
        self.review = Some(Review {
            title: title.into(),
            text: text.into(),
            action,
        });
        cx.notify();
    }

    pub fn restore(&mut self, revision: String, cx: &mut Context<Self>) {
        if self.preview_blocked() || !self.drafts.is_empty() || self.rule.is_some() {
            return;
        }
        if let Some(profile) = &self.profile {
            self.next_commit = Some(Action::Restore {
                revision: revision.clone(),
                expected_revision: Some(profile.revision.clone()),
            });
            self.file(
                Action::Restore {
                    revision,
                    expected_revision: None,
                },
                cx,
            );
        }
    }
}
