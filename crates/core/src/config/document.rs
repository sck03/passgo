//! Human-readable configuration is compiled once into the core model.
//! YAML is the canonical client export; TOML shares the same model and rule compiler.
use super::{ClientConfig, MAX_CONFIG};
use crate::{Error, Result};
use serde_json::Value;
pub(super) mod bounded;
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
                if out.insert(key, keys(value, yaml, depth + 1)?).is_some() {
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
    if let Some(Value::Array(groups)) = object.get_mut("proxy_groups") {
        for group in groups {
            match group["type"].as_str() {
                Some("manual") => group["type"] = Value::String("select".into()),
                Some("urltest") => group["type"] = Value::String("url-test".into()),
                _ => {}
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
    Ok(text)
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
    let toml = text
        .lines()
        .map(str::trim)
        .find(|s| !s.is_empty() && !s.starts_with('#'))
        .is_some_and(|s| {
            s.starts_with('[') || s.split_once('=').is_some_and(|(key, _)| !key.contains(':'))
        });
    let raw = if toml {
        bounded::toml(text)?
    } else {
        bounded::decode(text.as_bytes())?
    };
    keys(raw, false, 0)
}
