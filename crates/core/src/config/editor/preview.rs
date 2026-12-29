//! Redacted, bounded change summaries; never persist a preview.
use super::*;

pub(super) fn prepare(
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
    let bounded = |key: &str, text: &str| {
        if !text.is_empty()
            && (key.ends_with(".url") || key.ends_with(".token") || text.starts_with("https://"))
        {
            return "已设置（内容隐藏）".to_string();
        }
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
    let mut remaining: BTreeMap<_, _> = after
        .fields
        .iter()
        .map(|f| (f.key.as_str(), f.value.as_str()))
        .collect();
    for old in &before.fields {
        let new = remaining.remove(old.key.as_str()).unwrap_or("");
        if old.value != new {
            changes.push(serde_json::json!({"key":old.key,"label":old.label,"before":bounded(&old.key, &old.value),"after":bounded(&old.key, new),"truncated":old.value.len()>128 || new.len()>128}));
        }
    }
    for new in &after.fields {
        if remaining.contains_key(new.key.as_str()) && !new.value.is_empty() {
            changes.push(serde_json::json!({"key":new.key,"label":new.label,"before":"","after":bounded(&new.key, &new.value),"truncated":new.value.len()>128}));
        }
    }
    for (index, node) in next.nodes.iter().enumerate() {
        let previous = config
            .nodes
            .iter()
            .find(|old| old.name == node.name)
            .and_then(|old| old.token.as_ref());
        if node.token.as_ref() != previous {
            changes.push(serde_json::json!({"key":format!("nodes.{index}.token"),"label":format!("{} 认证信息",node.name),"before":if previous.is_some(){"已配置"}else{"未配置"},"after":if node.token.is_some(){"已更换"}else{"已移除"},"truncated":false}));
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
