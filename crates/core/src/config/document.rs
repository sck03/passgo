//! Human-readable configuration is compiled once into the core model.
//! YAML is the canonical client export; TOML shares the same model and rule compiler.
use super::{ClientConfig, MAX_CONFIG};
use crate::{Error, Result};
use serde_json::Value;
pub(super) mod bounded;
pub(super) mod editing;
mod rules;

fn invalid() -> Error {
    Error::Config("invalid client configuration")
}
pub(super) fn keys(value: Value, yaml: bool, depth: usize) -> Result<Value> {
    if depth > 24 {
        return Err(Error::Config("configuration nesting exceeds limit"));
    }
    Ok(match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, value) in map {
                let key = if yaml {
                    key.replace('_', "-")
                } else {
                    key.replace('-', "_")
                };
                // The entries in subscription.profiles are literal HTTPS filenames,
                // not field names. Published::validate checks the exact set.
                let value = if depth == 1 && key == "profiles" {
                    value
                } else {
                    keys(value, yaml, depth + 1)?
                };
                if out.insert(key, value).is_some() {
                    return Err(invalid());
                }
            }
            Value::Object(out)
        }
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|v| keys(v, yaml, depth + 1))
                .collect::<Result<_>>()?,
        ),
        v => v,
    })
}
pub fn decode(bytes: &[u8]) -> Result<ClientConfig> {
    if bytes.len() > MAX_CONFIG {
        return Err(Error::Config("configuration too large"));
    }
    let mut raw = raw(bytes)?;
    let object = raw.as_object_mut().ok_or_else(invalid)?;
    if let Some(nodes) = object.remove("proxies")
        && object.insert("nodes".into(), nodes).is_some()
    {
        return Err(invalid());
    }
    if let Some(Value::Array(items)) = object.get_mut("rules") {
        if items.len() > 1024 {
            return Err(Error::Config("too many route rules"));
        }
        for (index, value) in items.iter_mut().enumerate() {
            if let Some(line) = value.as_str() {
                *value =
                    serde_json::to_value(rules::compile(line, index)?).map_err(|_| invalid())?;
            }
        }
    }
    serde_json::from_value(raw).map_err(|_| invalid())
}
pub fn encode(config: &ClientConfig) -> Result<String> {
    encode_for_path(std::path::Path::new("profile.yaml"), config)
}
/// Node-only subscriptions use the same canonical YAML field spelling.
pub fn encode_nodes(nodes: &[super::Node]) -> Result<String> {
    let raw = serde_json::json!({"proxies": nodes});
    serde_yaml_ng::to_string(&keys(raw, true, 0)?).map_err(|_| invalid())
}
/// Remember an explicitly downloaded full-profile source without enabling a scheduler.
pub fn with_source(bytes: &[u8], url: &str) -> Result<String> {
    let url = crate::subscription::source(url)?.to_string();
    let mut config = decode(bytes)?;
    config.profile_source = Some(super::ProfileSource { url });
    encode(&config)
}
/// Persist using the destination format, including when editing an existing TOML profile.
pub fn encode_for_path(path: &std::path::Path, config: &ClientConfig) -> Result<String> {
    let mut raw = serde_json::to_value(config).map_err(|_| invalid())?;
    omit_defaults(&mut raw)?;
    let object = raw.as_object_mut().ok_or_else(invalid)?;
    if let Some(nodes) = object.remove("nodes") {
        object.insert("proxies".into(), nodes);
    }
    if let Some(Value::Array(items)) = object.get_mut("rules") {
        for (index, (value, rule)) in items.iter_mut().zip(&config.rules).enumerate() {
            if let Some(line) = rules::compact(rule, index) {
                *value = Value::String(line);
            }
        }
    }
    prune(&mut raw);
    let raw = keys(raw, true, 0)?;
    let text = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
    {
        toml::to_string_pretty(&raw).map_err(|_| invalid())?
    } else {
        serde_yaml_ng::to_string(&raw).map_err(|_| invalid())?
    };
    if text.len() > MAX_CONFIG {
        return Err(Error::Config("configuration too large"));
    }
    verify(&decode(text.as_bytes())?, config)?;
    Ok(text)
}
pub(super) fn verify(restored: &ClientConfig, expected: &ClientConfig) -> Result<()> {
    if serde_json::to_value(restored).map_err(|_| invalid())?
        != serde_json::to_value(expected).map_err(|_| invalid())?
    {
        return Err(Error::Config("configuration round trip changed semantics"));
    }
    Ok(())
}

// Obtain defaults from the decoder. A default changed in the schema must not
// silently turn a non-default user setting into an omitted field.
fn omit_defaults(raw: &mut Value) -> Result<()> {
    static DEFAULTS: std::sync::LazyLock<Option<Value>> = std::sync::LazyLock::new(|| {
        let model: ClientConfig = serde_json::from_value(serde_json::json!({
            "listen": [], "nodes": [{"name":"","host":"","port":0,"server_name":""}]
        }))
        .ok()?;
        serde_json::to_value(model).ok()
    });
    let defaults = DEFAULTS.as_ref().ok_or_else(invalid)?;
    let fields = raw.as_object_mut().ok_or_else(invalid)?;
    fields.retain(|key, value| {
        matches!(key.as_str(), "listen" | "nodes") || defaults.get(key) != Some(value)
    });
    for section in ["resources", "routing"] {
        if let Some(Value::Object(map)) = fields.get_mut(section) {
            map.retain(|key, value| defaults[section].get(key) != Some(value));
        }
    }
    if let Some(Value::Array(nodes)) = fields.get_mut("nodes") {
        for node in nodes {
            let map = node.as_object_mut().ok_or_else(invalid)?;
            for key in ["port_strategy", "token_env"] {
                if map.get(key) == defaults["nodes"][0].get(key) {
                    map.remove(key);
                }
            }
        }
    }
    Ok(())
}

/// Node-only feeds are strict; full profiles may contribute nodes, never policy.
pub fn nodes(bytes: &[u8]) -> Result<Vec<super::Node>> {
    if let Ok(profile) = decode(bytes) {
        return Ok(profile.nodes);
    }
    if bytes.len() > MAX_CONFIG {
        return Err(invalid());
    }
    let mut raw = raw(bytes)?;
    let map = raw.as_object_mut().ok_or_else(invalid)?;
    if map.len() != 1 {
        return Err(invalid());
    }
    let nodes = map
        .remove("proxies")
        .or_else(|| map.remove("nodes"))
        .ok_or_else(invalid)?;
    serde_json::from_value(nodes).map_err(|_| invalid())
}

fn prune(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for value in map.values_mut() {
                prune(value);
            }
            map.retain(|_, v| {
                !v.is_null()
                    && !matches!(v,Value::Array(a) if a.is_empty())
                    && !matches!(v,Value::Object(o) if o.is_empty())
            });
        }
        Value::Array(values) => {
            for value in values {
                prune(value);
            }
        }
        _ => {}
    }
}

pub(super) fn raw(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > MAX_CONFIG {
        return Err(Error::Config("configuration too large"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid())?
        .trim_start_matches('\u{feff}');
    let raw = if is_toml(text) {
        bounded::toml(text)?
    } else {
        bounded::decode(text.as_bytes())?
    };
    keys(raw, false, 0)
}

fn is_toml(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with('#'))
        .is_some_and(|s| {
            s.starts_with('[') || s.split_once('=').is_some_and(|(key, _)| !key.contains(':'))
        })
}
