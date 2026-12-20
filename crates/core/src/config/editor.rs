//! Offline edits share the daemon's owner lock and transactional store.
//! Saving a new copy is permitted while the source profile is active.
use super::{ClientConfig, read_bytes, store::Store};
use crate::{Error, Result};
use passgo_control::profile::{Action, Field, MAX_MESSAGE, Node, Request, Response, VERSION, View};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
};

mod drafts;
mod fields;
mod groups;
mod impact;
mod paging;
mod upload;
use fields::{edit, view};

fn invalid() -> Error {
    Error::Config("PROFILE_FIELDS_INVALID")
}
/// Stage one complete, bounded UTF-8 candidate through the existing upload transaction.
pub fn stage_import(path: &Path, text: &str) -> Result<Response> {
    if text.is_empty() || text.len() > super::MAX_CONFIG {
        return Err(invalid());
    }
    let mut offset = 0;
    let mut id = None;
    let result = (|| {
        loop {
            let mut end = (offset + 8192).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let response = upload::execute(
                path,
                Action::ImportChunk {
                    upload: id.clone(),
                    offset,
                    total: text.len(),
                    text: text[offset..end].into(),
                },
            )?;
            let value = response.explanation.as_ref().ok_or_else(invalid)?;
            id = Some(value["upload"].as_str().ok_or_else(invalid)?.to_owned());
            offset = end;
            if offset == text.len() {
                return Ok(response);
            }
        }
    })();
    if result.is_err()
        && let Some(upload) = id
    {
        let _ = upload::execute(path, Action::AbortImport { upload });
    }
    result
}

pub(super) fn load(path: &Path) -> Result<(ClientConfig, String)> {
    if !path.try_exists()? {
        // A draft only. No file, credential, listener or route is created by Inspect.
        let config = toml::from_str(
            r#"listen=["127.0.0.1:1080"]
[[nodes]]
name="Primary"
host="example.invalid"
port=443
server_name="example.invalid"
token_env="PASSGO_NODE_TOKEN"
"#,
        )
        .map_err(|_| invalid())?;
        return Ok((config, "absent".into()));
    }
    let path = path.canonicalize()?;
    let bytes = read_bytes(&path)?;
    let revision = hex::encode(Sha256::digest(&bytes));
    Ok((
        ClientConfig::parse(&bytes, path.parent().ok_or_else(invalid)?)?,
        revision,
    ))
}
// Display reads do not load datasets, open the FakeIP store or validate startup.
// Every preview, save and runtime load still uses the fully validated load path.
pub(super) fn load_display(path: &Path) -> Result<(ClientConfig, String)> {
    if !path.try_exists()? {
        return load(path);
    }
    let bytes = read_bytes(path)?;
    Ok((
        super::document::decode(&bytes)?,
        hex::encode(Sha256::digest(&bytes)),
    ))
}
pub(super) fn create_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error.into());
    }
    Ok(())
}
fn execute(path: &Path, action: Action) -> Result<View> {
    if matches!(action, Action::Inspect {}) {
        return paging::inspect(path, None, 0);
    }
    if let Action::Save {
        revision,
        values,
        output: Some(output),
        confirm_remove,
    } = action
    {
        let (config, current) = load(path)?;
        if revision != current {
            return Err(Error::Config("PROFILE_CONFLICT"));
        }
        let next = edit(
            &config,
            values,
            &path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .canonicalize()?,
            &confirm_remove,
        )?;
        let text = crate::config::document::encode_for_path(Path::new(&output), &next)
            .map_err(|_| invalid())?;
        if text.len() > super::MAX_CONFIG {
            return Err(invalid());
        }
        if load(path)?.1 != current {
            return Err(Error::Config("PROFILE_CONFLICT"));
        }
        let response = paging::prepared(&next, &text)?;
        create_file(Path::new(&output), text.as_bytes())?;
        return Ok(response);
    }
    if !path.try_exists()? {
        if let Action::Save {
            revision,
            values,
            confirm_remove,
            output: None,
        } = action
        {
            let _owner = super::store::acquire_owner(path)?;
            let (config, current) = load(path)?;
            if revision != "absent" || current != "absent" {
                return Err(Error::Config("PROFILE_CONFLICT"));
            }
            let root = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .canonicalize()?;
            let next = edit(&config, values, &root, &confirm_remove)?;
            let text =
                crate::config::document::encode_for_path(path, &next).map_err(|_| invalid())?;
            let response = paging::prepared(&next, &text)?;
            super::store::replace(path, text.as_bytes(), None)?;
            return Ok(response);
        }
        return Err(invalid());
    }
    let (store, mut config) = Store::open(path)?;
    let (revision, node, certificate) = match action {
        Action::Save {
            revision,
            values,
            confirm_remove,
            ..
        } => {
            if revision != store.revision() {
                return Err(Error::Config("PROFILE_CONFLICT"));
            }
            config = edit(
                &config,
                values,
                store.path().parent().ok_or_else(invalid)?,
                &confirm_remove,
            )?;
            let response =
                paging::prepared(&config, &super::document::encode_for_path(path, &config)?)?;
            store.save(&config, None)?;
            return Ok(response);
        }
        Action::ImportCa {
            revision,
            node,
            certificate,
        } => (revision, node, Some(certificate)),
        Action::ClearCa { revision, node } => (revision, node, None),
        Action::Inspect {} => unreachable!(),
        _ => return Err(invalid()),
    };
    if revision != store.revision() {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    let node = config
        .nodes
        .iter_mut()
        .find(|n| n.name == node)
        .ok_or_else(invalid)?;
    let mut created = None;
    node.ca_pem = None;
    node.ca_file = if let Some(certificate) = certificate {
        if certificate.len() > 32768 {
            return Err(invalid());
        }
        let bytes = hex::decode(certificate).map_err(|_| invalid())?;
        let pem = passgo_transport::tls::import_certificate(&bytes)?;
        let hash = hex::encode(Sha256::digest(&pem));
        // Content-addressed immutable files live beside the app's own profile,
        // including Apple's shared container. Never persist an external URI.
        let path = store.path().with_file_name(format!("ca-{hash}.pem"));
        if path.exists() {
            let metadata = std::fs::symlink_metadata(&path)?;
            if !metadata.is_file() || metadata.len() != pem.len() as u64 {
                return Err(invalid());
            }
            let mut existing = Vec::with_capacity(pem.len());
            std::fs::File::open(&path)?
                .take(pem.len() as u64 + 1)
                .read_to_end(&mut existing)?;
            if existing != pem {
                return Err(invalid());
            }
        } else {
            create_file(&path, &pem)?;
            created = Some(path.clone());
        }
        Some(path)
    } else {
        None
    };
    let response =
        match paging::prepared(&config, &super::document::encode_for_path(path, &config)?) {
            Ok(response) => response,
            Err(error) => {
                if let Some(path) = created {
                    let _ = std::fs::remove_file(path);
                }
                return Err(error);
            }
        };
    if let Err(error) = store.save(&config, None) {
        if let Some(path) = created {
            let _ = std::fs::remove_file(path);
        }
        return Err(error);
    }
    Ok(response)
}

fn preview(
    path: &Path,
    revision: &str,
    overlay: BTreeMap<String, String>,
    confirm_remove: &[String],
) -> Result<serde_json::Value> {
    let (config, current) = load(path)?;
    if revision != current {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    let before = view(&config, current.clone())?;
    let mut values: BTreeMap<_, _> = before
        .fields
        .iter()
        .map(|f| (f.key.clone(), f.value.clone()))
        .collect();
    if overlay.len() > values.len() || overlay.keys().any(|key| !values.contains_key(key)) {
        return Err(invalid());
    }
    values.extend(overlay);
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let node_impact = impact::describe(&config, &values);
    let next = match edit(&config, values, &root, confirm_remove) {
        Ok(next) => next,
        Err(error) => {
            let field = if let Error::ConfigField { key, .. } = &error {
                Some(key.clone())
            } else {
                None
            };
            let message = match error {
                Error::Config(code) => code.to_string(),
                error @ Error::ConfigField { .. } => error.to_string(),
                _ => "PROFILE_IO_OR_CERTIFICATE".into(),
            };
            return Ok(
                serde_json::json!({"source":"local_profile", "revision":current, "valid":false, "changes":[], "change_count":0, "error_field":field, "validation_error":message, "impact":format!("未提交：{message}。先修正字段或规则引用。\n{node_impact}")}),
            );
        }
    };
    let after = view(&next, current.clone())?;
    let bounded = |text: &str| {
        let mut end = text.len().min(128);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == text.len() {
            text.to_owned()
        } else {
            format!("{}…", &text[..end])
        }
    };
    let mut changes = Vec::new();
    for old in &before.fields {
        let new = after
            .fields
            .iter()
            .find(|new| new.key == old.key)
            .map_or("", |f| f.value.as_str());
        if old.value != new {
            changes.push(serde_json::json!({"key":old.key,"label":old.label,"before":bounded(&old.value),"after":bounded(new),"truncated":old.value.len()>128 || new.len()>128}));
        }
    }
    for new in &after.fields {
        if !before.fields.iter().any(|old| old.key == new.key) && !new.value.is_empty() {
            changes.push(serde_json::json!({"key":new.key,"label":new.label,"before":"","after":bounded(&new.value),"truncated":new.value.len()>128}));
        }
    }
    let change_count = changes.len();
    changes.truncate(64);
    if load(path)?.1 != current {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    Ok(serde_json::json!({
        "source": "local_profile", "revision": current, "valid": true,
        "precedence": ["current_profile", "structured_fields"],
        "changes": changes,
        "change_count": change_count,
        "impact": format!("保存仅修改配置；重新应用或启动后生效，存量流不会迁移。共 {change_count} 个字段变化，摘要最多显示 64 项。\n{node_impact}"),
        "normalized": true
    }))
}

pub fn request(path: &Path, bytes: &[u8]) -> Vec<u8> {
    let mut mutation = false;
    let result = (|| {
        if bytes.len() > MAX_MESSAGE {
            return Err(invalid());
        }
        let request: Request = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if request.version != VERSION {
            return Err(Error::Config("VERSION"));
        }
        mutation = matches!(
            &request.action,
            Action::Save { .. }
                | Action::CommitImport { .. }
                | Action::ImportCa { .. }
                | Action::ClearCa { .. }
                | Action::ClearFakeIpCache { .. }
                | Action::Restore {
                    expected_revision: Some(_),
                    ..
                }
                | Action::PutRule { .. }
                | Action::MoveRule { .. }
                | Action::RemoveRule { .. }
        );
        match request.action {
            Action::ClearFakeIpCache { revision } => {
                let (store, config) = Store::open(path)?;
                if store.revision() != revision {
                    return Err(Error::Config("PROFILE_CONFLICT"));
                }
                let cleared = match config.dns.as_ref().and_then(|d| d.fake_ip_store.as_deref()) {
                    Some(path) => crate::dns::FakeIp::clear_persistent(path)?,
                    None => false,
                };
                Ok(Response {
                    outcome: "saved".into(),
                    notice: if cleared {
                        "Fake-IP 缓存已清空，下次启动将重新生成。"
                    } else {
                        "没有已保存的 Fake-IP 缓存。"
                    }
                    .into(),
                    explanation: Some(serde_json::json!({"cleared":cleared})),
                    ..Response::empty()
                })
            }
            action @ (Action::ImportChunk { .. }
            | Action::CommitImport { .. }
            | Action::AbortImport { .. }) => upload::execute(path, action),
            Action::Verify { revision } => {
                let (_, current) = load(path)?;
                Ok(Response {
                    explanation: Some(
                        serde_json::json!({"verification":true,"unchanged":revision==current,"revision":current,"note":if revision==current {"文件版本未改变；草稿保留。"} else {"文件版本已改变；草稿保留，请读取并核对差异，勿重复提交。"}}),
                    ),
                    ..Response::empty()
                })
            }
            action @ (Action::SaveDraft { .. }
            | Action::ReadDraft {}
            | Action::ClearDraft {}
            | Action::SaveRuleDraft { .. }
            | Action::ReadRuleDraft {}
            | Action::ClearRuleDraft {}) => drafts::execute(path, action),
            Action::InspectPage { revision, offset } => Ok(Response {
                profile: Some(paging::inspect(path, Some(&revision), offset)?),
                ..Response::empty()
            }),
            Action::ExportChunk { revision, offset } => {
                paging::export(path, revision.as_deref(), offset)
            }
            Action::Export {} => {
                let (config, revision) = load(path)?;
                if revision == "absent" {
                    return Err(Error::Config("PROFILE_NOT_FOUND"));
                }
                // Serialize validated fields, not comments or unrelated secret files.
                let text = crate::config::document::encode(&config).map_err(|_| invalid())?;
                Ok(Response {
                    explanation: Some(serde_json::json!({
                        "revision": revision,
                        "text": text,
                        "note": "私密配置备份；可能含订阅地址和本机路径，请妥善保管。凭据库、CA、规则包和运行数据库不包含在内，跨设备恢复须单独准备。导入先预览并校验，不会自动连接。分块读取绑定同一文件修订和内容摘要。"
                    })),
                    ..Response::empty()
                })
            }
            Action::Preview {
                revision,
                values,
                confirm_remove,
            } => Ok(Response {
                explanation: Some(preview(path, &revision, values, &confirm_remove)?),
                ..Response::empty()
            }),
            Action::History {} => Ok(Response {
                explanation: Some(super::history::list(path)?),
                ..Response::empty()
            }),
            Action::Restore {
                revision,
                expected_revision,
            } => Ok(Response {
                explanation: Some(super::history::restore(
                    path,
                    &revision,
                    expected_revision.as_deref(),
                )?),
                ..Response::empty()
            }),
            action @ (Action::Inspect {}
            | Action::Save { .. }
            | Action::ImportCa { .. }
            | Action::ClearCa { .. }) => {
                let profile = execute(path, action)?;
                Ok(Response {
                    profile: Some(profile),
                    ..Response::empty()
                })
            }
            action => super::rule_editor::execute(path, action),
        }
    })();
    let mut response = match result {
        Ok(mut response) => {
            if mutation {
                response.outcome = "saved".into();
            } else if response
                .explanation
                .as_ref()
                .is_some_and(|v| v["valid"] == false)
            {
                response.outcome = "validation_failed".into();
            }
            response
        }
        Err(error) => Response {
            outcome: if matches!(&error, Error::Config(_) | Error::ConfigField { .. }) {
                "not_committed"
            } else if mutation {
                "unknown"
            } else {
                "read_failed"
            }
            .into(),
            error_field: if let Error::ConfigField { key, .. } = &error {
                Some(key.clone())
            } else {
                None
            },
            error: Some(match error {
                Error::Config(code) => code.to_string(),
                error @ Error::ConfigField { .. } => error.to_string(),
                _ => "PROFILE_IO_OR_CERTIFICATE".into(),
            }),
            ..Response::empty()
        },
    };
    response.notice = passgo_control::profile::outcome_notice(&response.outcome).into();
    let bytes = serde_json::to_vec(&response).expect("profile response");
    if bytes.len() <= MAX_MESSAGE {
        bytes
    } else {
        br#"{"version":1,"profile":null,"error":"PROFILE_TOO_LARGE"}"#.to_vec()
    }
}
