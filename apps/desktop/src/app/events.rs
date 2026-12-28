use super::*;

impl Desktop {
    pub(super) fn accept(&mut self, event: Event, cx: &mut Context<Self>) -> bool {
        match event {
            Event::Overflow => {
                self.file_uncertain |= self.file_pending && self.file_operation;
                self.file_pending = false;
                self.file_ticket = self.file_ticket.wrapping_add(1);
                self.next_commit = None;
                self.pending = false;
                self.measuring = false;
                self.submitted_limit = None;
                self.uncertain = true;
                self.notice = "回执积压，结果须只读核对；草稿保留".into();
                let _ = self.controller.send(Work::Control(Command::Snapshot));
            }
            Event::Core(reply) => {
                let confirmed_limit = if reply.operation {
                    self.pending = false;
                    self.submitted_limit.take()
                } else {
                    None
                };
                if reply.measurement {
                    self.measuring = false;
                }
                match reply.result {
                    Ok(response) if response.error.is_none() => {
                        if let Some(health) = response.health
                            && let Some(next) = self.snapshot.as_mut()
                            && health.instance == next.instance
                            && health.generation == next.generation
                            && health.network_generation == next.network_generation
                            && health.sequence == next.sequence
                            && health.running == next.running
                        {
                            let mut changed = false;
                            if let Some(bytes) = health.application_upload_bytes {
                                changed |= next.application_upload_bytes != bytes;
                                next.application_upload_bytes = bytes;
                            }
                            if let Some(bytes) = health.application_download_bytes {
                                changed |= next.application_download_bytes != bytes;
                                next.application_download_bytes = bytes;
                            }
                            if let Some(count) = health.active_flows {
                                changed |= next.flows_total != count;
                                next.flows_total = count;
                            }
                            changed |= self.traffic.update(Instant::now(), next, true);
                            return changed;
                        }
                        if let Some(mut next) = response.snapshot {
                            if self.snapshot.as_ref().is_some_and(|old| {
                                old.instance == next.instance && old.sequence > next.sequence
                            }) {
                                return false;
                            }
                            let same = self.snapshot.as_ref().is_some_and(|old| {
                                old.instance == next.instance
                                    && old.generation == next.generation
                                    && old.network_generation == next.network_generation
                            });
                            if reply.measurement && !same {
                                self.notice = "测量期间上下文已变化，结果未发布".into();
                                return true;
                            }
                            if same && next.backpressure.is_none() {
                                next.resources.remote = self
                                    .snapshot
                                    .as_ref()
                                    .and_then(|old| old.resources.remote.clone());
                                next.backpressure = self
                                    .snapshot
                                    .as_ref()
                                    .and_then(|old| old.backpressure.clone());
                            }
                            let sample_changed = self.traffic.update(Instant::now(), &next, same);
                            if !same {
                                self.selected_flow = None;
                            }
                            let changed = sample_changed
                                || self.snapshot.as_ref().is_none_or(|old| old != &next);
                            if confirmed_limit == Some(next.upload_bytes_per_second)
                                && self
                                    .limit_base
                                    .as_ref()
                                    .is_some_and(|(instance, _)| *instance == next.instance)
                            {
                                self.limit_dirty = false;
                                self.limit_base = None;
                            }
                            if !self.limit_dirty {
                                self.pending_limit = Some(next.upload_bytes_per_second.to_string());
                            }
                            if self
                                .snapshot
                                .as_ref()
                                .is_none_or(|old| old.events != next.events)
                            {
                                self.logs.set_events(&next.events);
                            }
                            self.snapshot = Some(next);
                            self.uncertain = false;
                            if self.notice == "正在连接独立核心…"
                                || self.notice == "正在连接新的本机控制地址"
                                || self.notice == "无法连接后台核心"
                            {
                                self.notice = "核心状态已确认；关闭界面后后台继续运行".into();
                            }
                            if let Some(probe) = response.probe {
                                self.notice = format!(
                                    "{} · {} / {} · {} ms",
                                    probe.node, probe.protocol, probe.carrier, probe.delay_ms
                                );
                                return true;
                            }
                            if reply.operation {
                                self.notice = "核心已确认本次操作".into();
                                return true;
                            }
                            if !reply.passive {
                                self.notice = "状态已核对".into();
                                return true;
                            }
                            return changed;
                        }
                    }
                    Ok(response) => {
                        self.notice = response
                            .error
                            .unwrap_or_else(|| "回执缺失，结果待核对".into());
                        self.uncertain = reply.operation;
                    }
                    Err(error) => {
                        if reply.passive {
                            let disconnected = self.snapshot.take().is_some();
                            if disconnected {
                                self.traffic.reset();
                            }
                            if !disconnected
                                && self.notice != "正在连接独立核心…"
                                && self.notice != "正在连接新的本机控制地址"
                            {
                                return false;
                            }
                        }
                        self.notice = error;
                        if reply.operation {
                            self.uncertain = true;
                        }
                    }
                }
            }
            Event::Scan(context, url) => {
                if !context.current(&self.path, self.file_ticket) {
                    return false;
                }
                self.file_pending = false;
                if context.epoch != self.draft_epoch {
                    self.notice = "识别期间有新输入，原有来源与草稿已保留".into();
                    return true;
                }
                self.notice = if url.is_some() {
                    "二维码已识别，可在来源编辑器核对后下载"
                } else {
                    "未识别唯一HTTPS二维码"
                }
                .into();
                self.pending_url = url;
            }
            Event::Profile(path, result, ticket) => {
                if ticket != self.file_ticket || path != self.path {
                    return false;
                }
                self.file_pending = false;
                match *result {
                    Ok(response) if response.error.is_none() => {
                        if response.outcome == "saved" {
                            if let Some(path) = self.result_output.take()
                                && self.draft_epoch == self.submitted_epoch
                            {
                                self.path = path.clone();
                                self.pending_path = Some(path);
                            }
                            if self.saving_rule && self.draft_epoch == self.submitted_epoch {
                                self.rule = None;
                            }
                        }
                        self.file_uncertain = !matches!(
                            response.outcome.as_str(),
                            "saved"
                                | "read_only"
                                | "not_committed"
                                | "validation_failed"
                                | "read_failed"
                        );
                        if response
                            .explanation
                            .as_ref()
                            .is_some_and(|v| v["discarded"] == true)
                        {
                            return true;
                        }
                        self.notice = response.notice;
                        if response.outcome == "saved"
                            && response
                                .explanation
                                .as_ref()
                                .is_some_and(|v| v.get("candidate_sha256").is_some())
                        {
                            self.profile = None;
                            self.profile_node = 0;
                            self.rule_page = None;
                            self.history = None;
                            self.export = None;
                            self.fields.clear();
                            self.field_subscriptions.clear();
                        }
                        if let Some(view) = response.profile {
                            if self.draft_epoch == self.submitted_epoch && self.replace_profile {
                                let source =
                                    view.fields.iter().find(|f| f.key == "profile_source.url");
                                self.pending_url =
                                    Some(source.map(|f| f.value.clone()).unwrap_or_default());
                                self.profile = Some(view);
                                self.fields.clear();
                                self.field_subscriptions.clear();
                                self.drafts.clear();
                            } else {
                                self.notice = "文件回执已返回；新草稿保留，请只读核对".into();
                            }
                        }
                        if let Some(rule) = response.rule {
                            if self.draft_epoch == self.submitted_epoch {
                                self.rule = Some(rule);
                                self.rule_fields.clear();
                                self.rule_subscriptions.clear();
                                self.rule_drafts.clear();
                            } else {
                                self.notice = "规则草稿已返回；新输入已保留".into();
                            }
                        }
                        if let Some(page) = response.rules {
                            self.rule_page = Some(page);
                        }
                        if let Some(explanation) = response.explanation {
                            if explanation.is_array() {
                                self.history = Some(explanation.clone());
                            }
                            if let Some(text) = explanation["text"].as_str() {
                                self.export = Some(text.to_owned());
                            }
                            if explanation.get("preview").is_some() {
                                let p = &explanation["preview"];
                                let Some(upload) = explanation["upload"].as_str() else {
                                    self.notice = "预览缺少下载回执，请稍后重试".into();
                                    return true;
                                };
                                if p["valid"] != true || self.draft_epoch != self.submitted_epoch {
                                    self.notice = if self.draft_epoch != self.submitted_epoch {
                                        "预览期间有新输入，已撤销旧候选，请重新预览"
                                    } else {
                                        p["impact"]["note"].as_str().unwrap_or("候选配置无效")
                                    }
                                    .into();
                                    self.file(
                                        Action::AbortImport {
                                            upload: upload.into(),
                                        },
                                        cx,
                                    );
                                } else if let (Some(revision), Some(candidate)) =
                                    (p["revision"].as_str(), p["candidate_sha256"].as_str())
                                {
                                    self.review_action(
                                        format!(
                                            "确认保存完整配置 · {} 个节点",
                                            p["nodes"].as_array().map_or(0, Vec::len)
                                        ),
                                        p["impact"]["note"]
                                            .as_str()
                                            .unwrap_or("确认替换配置文件，运行应用仍需独立确认"),
                                        Action::CommitImport {
                                            upload: upload.into(),
                                            revision: revision.into(),
                                            candidate: candidate.into(),
                                        },
                                        cx,
                                    );
                                } else {
                                    self.notice = "预览缺少版本信息，请重新下载".into();
                                    self.file(
                                        Action::AbortImport {
                                            upload: upload.into(),
                                        },
                                        cx,
                                    );
                                }
                            } else if let Some(action) = self.next_commit.take() {
                                if explanation["valid"] == false {
                                    self.notice = explanation["impact"]
                                        .as_str()
                                        .unwrap_or("预览未通过")
                                        .into();
                                } else if explanation["valid"] == true
                                    && self.draft_epoch == self.submitted_epoch
                                {
                                    self.review_action(
                                        "确认保存",
                                        explanation["impact"]["note"]
                                            .as_str()
                                            .or_else(|| explanation["impact"].as_str())
                                            .unwrap_or("保存文件不等于核心已应用"),
                                        action,
                                        cx,
                                    );
                                }
                            } else if response.outcome != "saved"
                                && let Some(note) = explanation["note"].as_str()
                            {
                                self.notice = note.into();
                            }
                        }
                    }
                    Ok(response) => {
                        self.next_commit = None;
                        self.result_output = None;
                        self.file_uncertain |= self.file_operation && response.outcome == "unknown";
                        self.notice = match response.error.as_deref() {
                            Some("PROFILE_CONFLICT") => {
                                "本地配置已更改，未覆盖。请重新读取后再预览".into()
                            }
                            Some("configuration already owned") => {
                                "配置正在使用，未保存。请先停止占用该文件的核心，再重新预览".into()
                            }
                            Some("PROFILE_UPLOAD_CONFLICT") => {
                                "导入预览已失效，请重新下载或粘贴配置".into()
                            }
                            _ => response.error.unwrap_or_else(|| "配置回执未确认".into()),
                        };
                    }
                    Err(error) => {
                        self.next_commit = None;
                        self.result_output = None;
                        self.file_uncertain |= self.file_operation;
                        self.notice = error;
                    }
                }
            }
            Event::Logs(ticket, result) => {
                if ticket != self.file_ticket {
                    return false;
                }
                self.file_pending = false;
                match result {
                    Ok(logs) => {
                        self.logs.set_text(logs["text"].as_str().unwrap_or(""));
                    }
                    Err(error) => self.notice = error,
                }
            }
        }
        true
    }
}
