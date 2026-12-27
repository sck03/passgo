//! Bounded offline transfer assembly. No sockets, files, runtime or platform APIs.
use super::*;
use sha2::{Digest, Sha256};
fn invalid() -> String {
    "PROFILE_TRANSFER_INVALID".into()
}
pub fn exchange(
    action: Action,
    mut call: impl FnMut(Action) -> Result<Response, String>,
) -> Result<Response, String> {
    let committed = matches!(
        action,
        Action::Save { .. } | Action::ImportCa { .. } | Action::ClearCa { .. }
    );
    let mut response = call(action)?;
    if response.version != VERSION {
        return Err(invalid());
    }
    if response.error.is_some() {
        return Ok(response);
    }
    if let Some(view) = &mut response.profile {
        let read = (|| {
            let total = view.total.max(view.fields.len());
            if view.offset != 0 || total > 1024 {
                return Err(invalid());
            }
            while view.fields.len() < total {
                let next = call(Action::InspectPage {
                    revision: view.revision.clone(),
                    offset: view.fields.len(),
                })?;
                if next.version != VERSION {
                    return Err(invalid());
                }
                if let Some(error) = next.error {
                    return Err(error);
                }
                let next = next.profile.ok_or_else(invalid)?;
                if next.revision != view.revision
                    || next.control != view.control
                    || next.total != total
                    || next.offset != view.fields.len()
                    || next.fields.is_empty()
                    || next.fields.len() > total - view.fields.len()
                {
                    return Err(invalid());
                }
                view.fields.extend(next.fields);
            }
            Ok(())
        })();
        if let Err(error) = read {
            return Err(if committed {
                format!("保存已确认，但读取新配置未完成；请重新读取，勿重复保存：{error}")
            } else {
                error
            });
        }
    }
    Ok(response)
}
/// Assemble a private backup exclusively through revision-bound chunks.
pub fn export(
    call: &mut impl FnMut(Action) -> Result<Response, String>,
) -> Result<Response, String> {
    let mut revision: Option<String> = None;
    let mut digest = String::new();
    let mut expected = None;
    let mut text = String::new();
    for _ in 0..256 {
        let mut response = call(Action::ExportChunk {
            revision: revision.clone(),
            offset: text.len(),
        })?;
        if response.version != VERSION {
            return Err(invalid());
        }
        if response.error.is_some() {
            return Ok(response);
        }
        let part = response.explanation.as_mut().ok_or_else(invalid)?;
        let total = part["total"].as_u64().ok_or_else(invalid)? as usize;
        let next = part["next"].as_u64().ok_or_else(invalid)? as usize;
        let offset = part["offset"].as_u64().ok_or_else(invalid)? as usize;
        let rev = part["revision"].as_str().ok_or_else(invalid)?;
        let sha = part["sha256"].as_str().ok_or_else(invalid)?;
        let chunk = part["text"].as_str().ok_or_else(invalid)?;
        if total > 1048576
            || offset != text.len()
            || next != offset + chunk.len()
            || next > total
            || next <= offset
            || expected.is_some_and(|n| n != total)
            || revision.as_deref().is_some_and(|r| r != rev)
            || (!digest.is_empty() && digest != sha)
        {
            return Err(invalid());
        }
        revision = Some(rev.into());
        digest = sha.into();
        expected = Some(total);
        text.push_str(chunk);
        if next == total {
            let actual: String = Sha256::digest(text.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if actual != digest {
                return Err(invalid());
            }
            part["text"] = text.into();
            return Ok(response);
        }
    }
    Err(invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn view() -> View {
        View {
            control: None,
            revision: "same".into(),
            fields: vec![Field {
                key: "a".into(),
                label: String::new(),
                group: String::new(),
                value: String::new(),
                boolean: false,
                input: String::new(),
                hint: String::new(),
                ..Field::default()
            }],
            nodes: vec![],
            offset: 0,
            total: 2,
        }
    }
    #[test]
    fn rejects_mixed_revision_and_never_replays_a_committed_save() {
        let mut requests = 0;
        let response = exchange(
            Action::Save {
                revision: "old".into(),
                values: BTreeMap::new(),
                output: None,
                confirm_remove: vec![],
            },
            |action| {
                requests += 1;
                let mut page = view();
                if requests == 2 {
                    assert!(matches!(action, Action::InspectPage { .. }));
                    page.offset = 1;
                    page.revision = "new".into();
                }
                Ok(Response {
                    profile: Some(page),
                    ..Response::empty()
                })
            },
        );
        assert_eq!(requests, 2);
        assert!(response.err().expect("conflict").contains("保存已确认"));
    }
    #[test]
    fn rejects_control_endpoint_changes_between_profile_pages() {
        let mut requests = 0;
        let result = exchange(Action::Inspect {}, |action| {
            requests += 1;
            let mut page = view();
            page.control = Some(
                if requests == 1 {
                    "endpoint-a"
                } else {
                    "endpoint-b"
                }
                .into(),
            );
            if requests == 2 {
                assert!(matches!(action, Action::InspectPage { offset: 1, .. }));
                page.offset = 1;
            }
            Ok(Response {
                profile: Some(page),
                ..Response::empty()
            })
        });
        assert!(result.is_err());
        assert_eq!(requests, 2);
    }
    #[test]
    fn rejects_backup_content_that_does_not_match_its_digest() {
        let result = export(&mut |_| {
            Ok(Response {
                explanation: Some(
                    serde_json::json!({"revision":"same","sha256":"0".repeat(64),"offset":0,"next":4,"total":4,"text":"test"}),
                ),
                ..Response::empty()
            })
        });
        assert!(result.is_err());
    }
}
