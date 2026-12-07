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

mod fields;
mod paging;
use fields::{edit, view};

fn invalid() -> Error {
    Error::Config("PROFILE_FIELDS_INVALID")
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
        let (c, r) = load(path)?;
        return paging::page(view(&c, r)?, 0);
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
        let text = toml::to_string_pretty(&next).map_err(|_| invalid())?;
        if text.len() > super::MAX_CONFIG {
            return Err(invalid());
        }
        if load(path)?.1 != current {
            return Err(Error::Config("PROFILE_CONFLICT"));
        }
        let response = paging::prepared(&next)?;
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
            let text = toml::to_string_pretty(&next).map_err(|_| invalid())?;
            let response = paging::prepared(&next)?;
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
            let response = paging::prepared(&config)?;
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
    let response = match paging::prepared(&config) {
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
    let next = edit(&config, values, &root, confirm_remove)?;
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
        "source": "local_profile", "revision": current,
        "precedence": ["current_profile", "structured_fields"],
        "changes": changes,
        "change_count": change_count,
        "impact": format!("保存仅修改配置；重新应用或启动后生效，存量流不会迁移。共 {change_count} 个字段变化，摘要最多显示 64 项。"),
        "normalized": true
    }))
}

pub fn request(path: &Path, bytes: &[u8]) -> Vec<u8> {
    let result = (|| {
        if bytes.len() > MAX_MESSAGE {
            return Err(invalid());
        }
        let request: Request = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if request.version != VERSION {
            return Err(Error::Config("VERSION"));
        }
        match request.action {
            Action::InspectPage { revision, offset } => {
                let (config, current) = load(path)?;
                if revision != current {
                    return Err(Error::Config("PROFILE_CONFLICT"));
                }
                Ok(Response {
                    profile: Some(paging::page(view(&config, current)?, offset)?),
                    ..Response::empty()
                })
            }
            Action::ExportChunk { revision, offset } => {
                paging::export(path, revision.as_deref(), offset)
            }
            Action::Export {} => {
                let (config, revision) = load(path)?;
                if revision == "absent" {
                    return Err(Error::Config("PROFILE_NOT_FOUND"));
                }
                // Serialize validated fields, not comments or unrelated secret files.
                let text = toml::to_string_pretty(&config).map_err(|_| invalid())?;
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
    let response = match result {
        Ok(response) => response,
        Err(error) => Response {
            error: Some(match error {
                Error::Config(code) => code.to_string(),
                error @ Error::ConfigField { .. } => error.to_string(),
                _ => "PROFILE_IO_OR_CERTIFICATE".into(),
            }),
            ..Response::empty()
        },
    };
    let bytes = serde_json::to_vec(&response).expect("profile response");
    if bytes.len() <= MAX_MESSAGE {
        bytes
    } else {
        br#"{"version":1,"profile":null,"error":"PROFILE_TOO_LARGE"}"#.to_vec()
    }
}
