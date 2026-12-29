//! Inert disk drafts, certificate confirmation and offline rule queries.
use super::*;
use serde_json::Value;
use std::io::Read;

impl Desktop {
    pub fn save_draft(&mut self, rules: bool, cx: &mut Context<Self>) {
        if self.preview_blocked() || self.path_changed(cx) {
            return;
        }
        let action = if rules {
            let Some(rule) = &self.rule else {
                return;
            };
            Action::SaveRuleDraft {
                revision: rule.revision.clone(),
                rule: profile::RuleDraft {
                    kind: rule.kind,
                    index: rule.index,
                    document: rule.document.clone(),
                    selection: rule.selection.clone(),
                },
                values: self.rule_drafts.clone(),
            }
        } else {
            let Some(view) = &self.profile else {
                return;
            };
            let values: BTreeMap<_, _> = view
                .fields
                .iter()
                .filter(|f| !f.sensitive)
                .filter_map(|f| {
                    self.drafts
                        .get(&f.key)
                        .filter(|v| *v != &f.value)
                        .map(|v| (f.key.clone(), v.clone()))
                })
                .collect();
            if values.is_empty() {
                self.notice = "没有可保存的非敏感改动".into();
                cx.notify();
                return;
            }
            Action::SaveDraft {
                revision: view.revision.clone(),
                values,
            }
        };
        self.file(action, cx);
    }

    pub(super) fn restore_draft(&mut self, mut saved: Value) -> Result<&'static str, &'static str> {
        if saved["state"] != "available" {
            return Err("没有有效磁盘草稿（有效期 24 小时）");
        }
        if saved["stale"] != false || self.draft_epoch != self.submitted_epoch {
            return Err("文件或表单已变化，未覆盖当前草稿");
        }
        let invalid = "未取得有效的草稿字段";
        let values = serde_json::from_value(saved["values"].take()).map_err(|_| invalid)?;
        let revision = saved["revision"].as_str().ok_or(invalid)?.to_owned();
        if saved["rule"].is_object() {
            if self.rule.is_some() || !self.rule_drafts.is_empty() {
                return Err("请先处理当前规则草稿");
            }
            let r: profile::RuleDraft =
                serde_json::from_value(saved["rule"].take()).map_err(|_| invalid)?;
            let mut rule = profile::rules::present(r.kind, r.document, r.selection, None)?;
            rule.revision = revision;
            rule.index = r.index;
            self.rule_kind = r.kind;
            self.rule_page = None;
            self.rule = Some(rule);
            self.rule_drafts = values;
            self.rule_fields.clear();
            self.rule_subscriptions.clear();
        } else {
            if !self.drafts.is_empty()
                || self.profile.as_ref().is_none_or(|p| p.revision != revision)
            {
                return Err("请先处理现有改动，并读取对应版本的配置");
            }
            self.drafts = values;
            self.fields.clear();
            self.field_subscriptions.clear();
        }
        self.draft_epoch = self.draft_epoch.wrapping_add(1);
        Ok("已恢复至表单，尚未提交配置或应用到核心")
    }

    pub fn choose_ca(&mut self, cx: &mut Context<Self>) {
        if !self.import_ready(cx) {
            return;
        }
        let Some(view) = self.profile.as_ref() else {
            return;
        };
        let Some(node) = view.nodes.get(self.profile_node) else {
            return;
        };
        let (revision, node) = (view.revision.clone(), node.name.clone());
        let selected = self.profile_node;
        let context = (self.path.clone(), self.draft_epoch, self.file_ticket);
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择公开证书 PEM 或 DER（最多 16 KiB）".into()),
        });
        let worker = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = result.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let file = worker.spawn(async move { read_ca(path) }).await;
            let _ = this.update(cx, |this, cx| {
                if context != (this.path.clone(), this.draft_epoch, this.file_ticket)
                    || !this.import_ready(cx)
                    || this.profile_node != selected
                {
                    this.notice = "配置或节点已变化，未导入证书".into();
                } else if let Ok(certificate) = file {
                    this.next_commit = Some(Action::ImportCa {
                        revision,
                        node,
                        certificate: certificate.clone(),
                    });
                    this.file(Action::PreviewCa { certificate }, cx);
                } else {
                    this.notice = "证书读取失败，请选择不超过 16 KiB 的 PEM 或 DER 文件".into();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn explain_request(&self, cx: &App) -> Option<(String, u16, Option<String>)> {
        let host = self.explain_host.read(cx).value().trim().to_owned();
        let query =
            matches!(self.explain_type, "A" | "AAAA").then(|| self.explain_type.to_string());
        let port = if query.is_some() {
            53
        } else {
            let text = self.explain_port.read(cx).value();
            if !text.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            text.parse().ok()?
        };
        (!host.is_empty() && port > 0).then_some((host, port, query))
    }

    pub fn explain(&mut self, cx: &mut Context<Self>) {
        self.explanation = None;
        let Some((host, port, query_type)) = self.explain_request(cx) else {
            self.notice = "请填写域名或 IP，连接端口为 1–65535".into();
            cx.notify();
            return;
        };
        let network = if self.explain_type == "udp" {
            "udp"
        } else {
            "tcp"
        }
        .into();
        self.file(
            Action::Explain {
                host,
                port,
                network,
                query_type,
            },
            cx,
        );
    }

    pub(super) fn show_explanation(&mut self, value: &Value, cx: &App) {
        let Some((host, port, query)) = self.explain_request(cx) else {
            return;
        };
        let kind = value["dns"]["query_type"]
            .as_str()
            .or_else(|| value["network"].as_str());
        if !value["host"].as_str().is_some_and(|h| {
            h.trim_end_matches('.')
                .eq_ignore_ascii_case(host.trim_end_matches('.'))
        }) || (query.is_none() && value["port"] != port)
            || !kind.is_some_and(|k| k.eq_ignore_ascii_case(self.explain_type))
        {
            return;
        }
        let mut result = value["summary"].as_str().unwrap_or("未知").to_owned();
        if value["trace"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            result.push_str(if value["trace_truncated"] == true {
                "\n匹配路径（部分）"
            } else {
                "\n匹配路径"
            });
        }
        for item in value["trace"].as_array().into_iter().flatten() {
            result.push_str(&format!(
                "\n{} · {}",
                item["path"].as_str().unwrap_or_default(),
                item["result"].as_str().unwrap_or("未知")
            ));
        }
        self.explanation = Some(result.into());
    }
}

fn read_ca(path: PathBuf) -> std::io::Result<String> {
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > 16 * 1024 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(profile::encode_hex(&bytes))
}
