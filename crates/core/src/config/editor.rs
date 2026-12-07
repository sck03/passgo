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

const FIELDS: &[(&str, &str, &str, bool)] = &[
    ("dns.enabled", "启用 DNS", "DNS", true),
    ("dns.listen", "监听地址（本机 IP:端口）", "DNS", false),
    ("dns.direct_resolver", "直连解析器（IP:端口）", "DNS", false),
    ("dns.proxy_resolver", "代理解析器（IP:端口）", "DNS", false),
    ("dns.fake_ip", "启用 FakeIP", "DNS", true),
    ("dns.cache_capacity", "正回答缓存（0–512 条）", "DNS", false),
    (
        "dns.fake_ip_store",
        "FakeIP 持久文件（可空）",
        "DNS 例外",
        false,
    ),
    (
        "dns.real_ip_domains",
        "真实 IP 域名（每行一个）",
        "DNS 例外",
        false,
    ),
    (
        "dns.real_ip_suffixes",
        "真实 IP 后缀（每行一个）",
        "DNS 例外",
        false,
    ),
    ("url_test.enabled", "启用 URLTest 配置", "URLTest", true),
    ("url_test.url", "测试 HTTP(S) URL", "URLTest", false),
    (
        "url_test.interval_secs",
        "按需样本有效期（秒）",
        "URLTest",
        false,
    ),
    (
        "url_test.tolerance_ms",
        "切换容差（毫秒）",
        "URLTest",
        false,
    ),
    ("tun.enabled", "启用 TUN", "TUN", true),
    ("tun.name", "接口名称", "TUN", false),
    ("tun.ipv4", "IPv4 地址/前缀", "TUN", false),
    ("tun.ipv6", "IPv6 地址/前缀（可空）", "TUN", false),
    ("tun.mtu", "MTU（1280–9000）", "TUN", false),
    ("tun.dns_hijack", "接管 TUN 内 DNS", "TUN", true),
    (
        "tun.wintun_dll",
        "Wintun DLL（仅 Windows，可空）",
        "TUN",
        false,
    ),
];

fn invalid() -> Error {
    Error::Config("PROFILE_FIELDS_INVALID")
}
fn document(config: &ClientConfig) -> Result<serde_json::Value> {
    serde_json::to_value(config).map_err(|_| invalid())
}
pub(super) fn view(config: &ClientConfig, revision: String) -> Result<View> {
    let json = document(config)?;
    let mut fields: Vec<Field> = FIELDS
        .iter()
        .map(|&(key, label, group, boolean)| {
            let (section, name) = key.split_once('.').expect("field key");
            let value = if name == "enabled" {
                (!json[section].is_null()).to_string()
            } else {
                match &json[section][name] {
                    serde_json::Value::Null => match key {
                        "url_test.interval_secs" => "180".into(),
                        "url_test.tolerance_ms" => "50".into(),
                        "tun.mtu" => "1500".into(),
                        "dns.cache_capacity" => "0".into(),
                        _ if boolean => "false".into(),
                        _ => String::new(),
                    },
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Array(a) => a
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    v => v.to_string(),
                }
            };
            Field {
                key: key.into(),
                label: label.into(),
                group: group.into(),
                value,
                boolean,
                input: if boolean {
                    "boolean"
                } else if key.contains("real_ip_") {
                    "lines"
                } else if matches!(key, "tun.mtu" | "dns.cache_capacity") {
                    "number"
                } else {
                    "text"
                }
                .into(),
                hint: if name == "enabled" {
                    "停用会移除此配置节，保存前须确认；DNS 条件及例外也会移除"
                } else {
                    "保存仅修改配置；监听或接管变更须重新启动核心"
                }
                .into(),
            }
        })
        .collect();
    for index in 0..config.nodes.len().saturating_add(1).min(16) {
        let node = config.nodes.get(index);
        let group = format!("节点 {}", index + 1);
        for (name, label, value) in [
            (
                "name",
                "节点名称（新节点留空则忽略）",
                node.map(|n| n.name.clone()).unwrap_or_default(),
            ),
            (
                "host",
                "节点 IP 或域名",
                node.map(|n| n.host.clone()).unwrap_or_default(),
            ),
            ("port", "端口", node.map_or(443, |n| n.port).to_string()),
            (
                "server_name",
                "TLS 服务器名称",
                node.map(|n| n.server_name.clone()).unwrap_or_default(),
            ),
            (
                "token_env",
                "凭据引用（环境变量名，非令牌）",
                node.map(|n| n.token_env.clone()).unwrap_or_default(),
            ),
            (
                "ca_file",
                "私有 CA 路径（空为公共根）",
                node.and_then(|n| n.ca_file.as_ref())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
        ] {
            fields.push(Field {
                key: format!("nodes.{index}.{name}"),
                label: label.into(),
                group: group.clone(),
                value,
                boolean: false,
                input: if name == "port" { "number" } else { "text" }.into(),
                hint: "由核心校验；修改影响新连接，凭据仍须单独保存".into(),
            });
        }
    }
    Ok(View {
        revision,
        fields,
        nodes: config
            .nodes
            .iter()
            .map(|n| Node {
                name: n.name.clone(),
                private_ca: n.ca_file.is_some(),
            })
            .collect(),
    })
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
fn edit(
    config: &ClientConfig,
    values: BTreeMap<String, String>,
    root: &Path,
    confirm_remove: &[String],
) -> Result<ClientConfig> {
    let schema = view(config, String::new())?;
    if values.len() != schema.fields.len()
        || schema
            .fields
            .iter()
            .any(|field| !values.contains_key(&field.key))
        || values.values().any(|text| text.len() > 8192)
    {
        return Err(invalid());
    }
    let mut json = document(config)?;
    for section in ["dns", "tun", "url_test"] {
        let enabled = values
            .get(&format!("{section}.enabled"))
            .ok_or_else(invalid)?;
        match enabled.as_str() {
            "false" => {
                if !json[section].is_null() && !confirm_remove.iter().any(|s| s == section) {
                    return Err(Error::Config("PROFILE_REMOVE_CONFIRM_REQUIRED"));
                }
                json[section] = serde_json::Value::Null;
                continue;
            }
            "true" => {
                if json[section].is_null() {
                    json[section] = serde_json::json!({});
                }
            }
            _ => return Err(invalid()),
        }
        for &(key, _, _, boolean) in FIELDS
            .iter()
            .filter(|(key, ..)| key.starts_with(&format!("{section}.")))
        {
            let name = key.split_once('.').expect("field key").1;
            if name == "enabled" {
                continue;
            }
            let text = values.get(key).ok_or_else(invalid)?.trim();
            if text.len() > 8192 {
                return Err(invalid());
            }
            let value = if boolean {
                serde_json::Value::Bool(text.parse().map_err(|_| invalid())?)
            } else if matches!(
                name,
                "mtu" | "cache_capacity" | "interval_secs" | "tolerance_ms"
            ) {
                serde_json::Value::from(text.parse::<u64>().map_err(|_| invalid())?)
            } else if matches!(name, "real_ip_domains" | "real_ip_suffixes") {
                serde_json::json!(
                    text.lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                )
            } else if text.is_empty() && matches!(name, "ipv6" | "fake_ip_store" | "wintun_dll") {
                serde_json::Value::Null
            } else {
                serde_json::Value::String(text.into())
            };
            json[section][name] = value;
        }
    }
    let mut nodes = Vec::new();
    for index in 0..config.nodes.len().saturating_add(1).min(16) {
        let field = |name| {
            values
                .get(&format!("nodes.{index}.{name}"))
                .map(|s| s.trim())
                .ok_or_else(invalid)
        };
        if field("name")?.is_empty() {
            if index < config.nodes.len() {
                return Err(Error::Config("NODE_NAME_REQUIRED"));
            }
            continue;
        }
        nodes.push(super::Node {
            name: field("name")?.into(),
            host: field("host")?.into(),
            port: field("port")?.parse().map_err(|_| invalid())?,
            server_name: field("server_name")?.into(),
            token_env: field("token_env")?.into(),
            ca_file: if field("ca_file")?.is_empty() {
                None
            } else {
                Some(field("ca_file")?.into())
            },
        });
    }
    json["nodes"] = serde_json::to_value(nodes).map_err(|_| invalid())?;
    let mut next: ClientConfig = serde_json::from_value(json).map_err(|_| invalid())?;
    next.resolve(root)?;
    if let Some(tun) = &next.tun
        && tun.dns_hijack
    {
        tun.dns_peers()?;
    }
    Ok(next)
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
        return view(&c, r);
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
        create_file(Path::new(&output), text.as_bytes())?;
        return view(&next, hex::encode(Sha256::digest(text.as_bytes())));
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
            super::store::replace(path, text.as_bytes(), None)?;
            return view(&next, hex::encode(Sha256::digest(text.as_bytes())));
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
            store.save(&config, None)?;
            return view(&config, store.revision());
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
    if let Err(error) = store.save(&config, None) {
        if let Some(path) = created {
            let _ = std::fs::remove_file(path);
        }
        return Err(error);
    }
    view(&config, store.revision())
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
    let changes: Vec<_> = before
        .fields
        .iter()
        .filter_map(|old| {
            let new = after.fields.iter().find(|new| new.key == old.key)?;
            (old.value != new.value).then(|| {
                serde_json::json!({
                    "key": old.key, "label": old.label,
                    "before": bounded(&old.value), "after": bounded(&new.value),
                    "truncated": old.value.len() > 128 || new.value.len() > 128,
                })
            })
        })
        .collect();
    if load(path)?.1 != current {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    Ok(serde_json::json!({
        "source": "local_profile", "revision": current,
        "precedence": ["current_profile", "structured_fields"],
        "changes": changes,
        "impact": "保存仅修改配置；重新应用或启动后生效，存量流不会迁移",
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
                        "note": "私密配置备份；可能含订阅地址和本机路径，请妥善保管。凭据库、CA、规则包和运行数据库不包含在内，跨设备恢复须单独准备。导入先预览并校验，不会自动连接。接口上限 64 KiB，超限请使用本地配置文件。"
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
