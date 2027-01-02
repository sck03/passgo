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
                self.flow_stale = true;
                self.uncertain = true;
                self.notice = "回执积压，结果须只读核对；草稿保留".into();
                let _ = self.controller.send(Work::Reconcile);
            }
            Event::Core(reply) => {
                use crate::controller::PageUpdate;
                let was_stale = self.flow_stale;
                match reply.page {
                    PageUpdate::Confirmed => self.flow_stale = false,
                    PageUpdate::Stale => self.flow_stale = true,
                    PageUpdate::Reset => {
                        self.flow_stale = true;
                        self.selected_flow = None;
                        if let Some(snapshot) = &mut self.snapshot {
                            snapshot.flows.clear();
                            snapshot.flows_after = None;
                            snapshot.flows_next = None;
                        }
                    }
                    PageUpdate::None => {}
                }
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
                        if response.health.is_some() && self.snapshot.is_none() {
                            let _ = self.controller.send(Work::Wake);
                            return false;
                        }
                        if let Some(health) = response.health
                            && let Some(next) = self.snapshot.as_mut()
                            && let Some(changed) = health.refresh(next)
                        {
                            return self.traffic.update(Instant::now(), next, true) || changed;
                        }
                        if let Some(mut next) = response.snapshot {
                            if reply.reconcile {
                                // Only a matching, post-mutation barrier may end uncertainty.
                                self.uncertain = false;
                                self.notice = "已读取操作后的核心状态，请核对结果".into();
                            }
                            if self.snapshot.as_ref().is_some_and(|old| {
                                old.instance == next.instance && old.sequence > next.sequence
                            }) {
                                return false;
                            }
                            let same = self.snapshot.as_ref().is_some_and(|old| {
                                old.instance == next.instance
                                    && old.generation == next.generation
                                    && old.network_generation == next.network_generation
                                    && old.running == next.running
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
                            if !same
                                || self
                                    .selected_flow
                                    .is_some_and(|id| !next.flows.iter().any(|flow| flow.id == id))
                            {
                                self.selected_flow = None;
                            }
                            let changed = was_stale != self.flow_stale
                                || sample_changed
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
                            if !self.limit_dirty
                                && (confirmed_limit.is_some()
                                    || self.snapshot.as_ref().is_none_or(|old| {
                                        old.upload_bytes_per_second != next.upload_bytes_per_second
                                    }))
                            {
                                self.pending_limit = Some(passgo_control::rate::format(
                                    next.upload_bytes_per_second,
                                    self.limit_scale(),
                                ));
                            }
                            if self
                                .snapshot
                                .as_ref()
                                .is_none_or(|old| old.events != next.events)
                            {
                                self.logs.set_events(&next.events);
                            }
                            self.snapshot = Some(next);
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
                                self.notice = if self.page == Page::Connections {
                                    "核心已接收操作，连接是否退出以最新详情为准".into()
                                } else {
                                    "核心已确认本次操作".into()
                                };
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
                        if reply.operation
                            && matches!(
                                self.notice.as_str(),
                                "CONTROL_FAILED" | "SYSTEM_PROXY_RESTORE_UNCONFIRMED"
                            )
                        {
                            self.uncertain = true;
                            let _ = self.controller.send(Work::Reconcile);
                        }
                    }
                    Err(error) => {
                        if reply.passive && reply.page == PageUpdate::None {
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
                            let _ = self.controller.send(Work::Reconcile);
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
                    Ok(mut response) if response.error.is_none() => {
                        if let Some(view) = &mut response.profile
                            && view.revision == "absent"
                            && let Some(field) =
                                view.fields.iter_mut().find(|f| f.key == "inbound.control")
                        {
                            field.value = self.endpoint.clone();
                        }
                        if response.outcome == "saved" {
                            self.explanation = None;
                            self.rule_page = None;
                            self.history = None;
                            let _ = self.controller.send(Work::Wake);
                            if let Some(path) = self.result_output.take()
                                && self.draft_epoch == self.submitted_epoch
                            {
                                self.path = path.clone();
                                self.pending_path = Some(path);
                            }
                            if self.saving_rule && self.draft_epoch == self.submitted_epoch {
                                self.rule = None;
                                self.rule_fields.clear();
                                self.rule_subscriptions.clear();
                                if response.profile.is_none() {
                                    self.profile = None;
                                    self.fields.clear();
                                    self.field_subscriptions.clear();
                                }
                            }
                        }
                        if response.profile.is_some()
                            || response.outcome == "saved"
                            || response
                                .explanation
                                .as_ref()
                                .is_some_and(|v| v["verification"] == true)
                        {
                            self.file_uncertain = false;
                        }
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
                            if self.rule.is_none()
                                && rule.index.is_some()
                                && self
                                    .rule_page
                                    .as_ref()
                                    .is_some_and(|p| p.revision != rule.revision)
                            {
                                self.notice = "规则列表已变化，请重新读取".into();
                                return true;
                            }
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
                            if explanation.get("state").is_some() {
                                self.notice = self
                                    .restore_draft(explanation)
                                    .unwrap_or_else(|message| message)
                                    .into();
                                return true;
                            }
                            if explanation["offline"] == true {
                                self.show_explanation(&explanation, cx);
                                return true;
                            }
                            if explanation.is_array() {
                                self.history = Some(explanation);
                                return true;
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
                                if let Action::ImportCa { ref node, .. } = action {
                                    if let Some(digest) =
                                        explanation["sha256"].as_str().filter(|d| {
                                            d.len() == 64
                                                && d.bytes().all(|b| b.is_ascii_hexdigit())
                                        })
                                        && self.draft_epoch == self.submitted_epoch
                                        && self.import_ready(cx)
                                    {
                                        self.review_action(format!("替换节点 {node} 的证书"), &format!("请核对原始文件 SHA-256\n{}\n{}\n仅更改此节点的信任，保存后须另行应用。",&digest[..32],&digest[32..]),action,cx);
                                    } else {
                                        self.notice = "证书预览已失效，请重新选择文件".into();
                                    }
                                } else if explanation["valid"] == false {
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
                            Some(
                                "PROFILE_CONFLICT"
                                | "CONFIG_FILE_CONFLICT"
                                | "ACTIVE_REVISION_CONFLICT"
                                | "CONFLICT",
                            ) => "本地配置已更改，未覆盖。请重新读取后再预览".into(),
                            Some("configuration already owned") => {
                                "配置由其他核心持有，请连接对应控制地址或另存为新文件".into()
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
