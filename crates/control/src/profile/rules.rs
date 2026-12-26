//! Bounded editor presentation, not a routing engine. Core validates all commits.
use super::Field;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Route,
    Dns,
}
#[derive(Deserialize, Serialize)]
pub struct Summary {
    pub index: usize,
    pub name: String,
}
#[derive(Deserialize, Serialize)]
pub struct Page {
    pub revision: String,
    pub offset: usize,
    pub total: usize,
    pub items: Vec<Summary>,
}
#[derive(Clone, Deserialize, Serialize)]
pub struct Row {
    pub path: Vec<String>,
    pub label: String,
    pub depth: usize,
}
#[derive(Clone, Deserialize, Serialize)]
pub struct Draft {
    pub kind: Kind,
    pub revision: String,
    pub index: Option<usize>,
    pub document: Value,
    pub selection: Vec<String>,
    pub rows: Vec<Row>,
    pub fields: Vec<Field>,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    Fields { values: BTreeMap<String, String> },
    Add { branch: String },
    Wrap { branch: String },
    Remove,
    Copy,
    Move { direction: i8 },
}
type Spec = (&'static str, &'static str, &'static str);
const CONDITIONS: &[Spec] = &[
    ("domain", "精确域名", "lines"),
    ("domain_suffix", "域名后缀", "lines"),
    ("domain_keyword", "域名关键词", "lines"),
    ("domain_regex", "域名正则", "lines"),
    ("rule_set", "分类引用", "lines"),
    ("ip_cidr", "目标 CIDR", "lines"),
    ("ip_version", "目标地址族（4 或 6）", "numbers"),
    ("port", "目标端口", "numbers"),
    ("port_range", "端口范围（起点-终点）", "lines"),
    ("network", "TCP / UDP", "lines"),
    ("source_ip_cidr", "来源 CIDR（须入口提供）", "lines"),
    ("source_port", "来源端口（须入口提供）", "numbers"),
    ("ingress", "入口名称（如 tun）", "lines"),
    ("application", "应用标识（平台未提供则未知）", "lines"),
    ("process", "进程标识（平台未提供则未知）", "lines"),
];
const ROUTE: &[Spec] = &[
    ("name", "规则名称", "text"),
    ("action", "动作：proxy / direct / reject", "text"),
    ("node", "固定节点（可空）", "text"),
    (
        "protocol",
        "指定代理协议（可空，支持值来自核心协议目录）",
        "text",
    ),
    (
        "requirements.class",
        "业务：bulk / normal / interactive（可空）",
        "text",
    ),
    ("requirements.resumable", "必须续接", "boolean"),
    ("requirements.repair", "必须修复", "boolean"),
    ("requirements.native_udp", "必须原生 UDP", "boolean"),
    (
        "requirements.udp_mode",
        "UDP 模式：native-dgram / stream-dgram（可空）",
        "text",
    ),
    (
        "requirements.udp_min_packet",
        "UDP 最小可用包长（0–16000 字节）",
        "number",
    ),
    (
        "requirements.udp_queue_ms",
        "UDP 排队毫秒（0–10000）",
        "number",
    ),
    ("domains", "原有域名后缀条件", "lines"),
    ("cidrs", "原有 CIDR 条件", "lines"),
    ("ports", "原有端口条件", "numbers"),
    ("rule_set", "原有规则包引用", "text"),
];
const DNS: &[Spec] = &[
    ("answer", "回答：real-ip / fake-ip（可空）", "text"),
    ("resolver", "解析：route / proxy / direct / reject", "text"),
    (
        "query_type",
        "记录类型（A、AAAA、HTTPS 等，每行一个）",
        "lines",
    ),
    ("domains", "精确域名", "lines"),
    ("suffixes", "域名后缀", "lines"),
];
/// Field scope shared with the core validator; DNS never consumes connection identity.
pub fn condition_field_allowed(kind: Kind, key: &str) -> bool {
    kind == Kind::Route
        || matches!(
            key,
            "domain" | "domain_suffix" | "domain_keyword" | "domain_regex" | "rule_set"
        )
}
fn specs(kind: Kind, root: bool) -> Vec<Spec> {
    if root {
        return if kind == Kind::Route { ROUTE } else { DNS }.to_vec();
    }
    CONDITIONS
        .iter()
        .copied()
        .filter(|(key, _, _)| condition_field_allowed(kind, key))
        .collect()
}
fn at<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(value, |v, p| {
        if v.is_array() {
            v.get(p.parse::<usize>().ok()?)
        } else {
            v.get(p)
        }
    })
}
fn at_mut<'a>(value: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |v, p| {
        if v.is_array() {
            v.get_mut(p.parse::<usize>().ok()?)
        } else {
            v.get_mut(p)
        }
    })
}
fn field(node: &Value, (key, label, input): Spec) -> Field {
    let path: Vec<_> = key.split('.').map(String::from).collect();
    let value = at(node, &path).unwrap_or(&Value::Null);
    let value = match value {
        Value::Null => {
            if input == "boolean" {
                "false".into()
            } else {
                String::new()
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        v => v.to_string(),
    };
    Field {
        key: key.into(),
        label: label.into(),
        group: "规则".into(),
        value,
        boolean: input == "boolean",
        input: input.into(),
        hint: match key {
            "process" if cfg!(windows) => "Windows TUN TCP 按需查询完整可执行文件路径（精确匹配）；限时 100 ms、最多 2 个查询、无 PID 缓存。UDP、其他入口及查询失败为 Unknown，取反仍未知。",
            "application" | "process" => "本平台/字段尚无系统身份采集；平台未提供可信身份时为 Unknown，正向或取反都不会命中。VPN 应用接管范围独立配置。",
            "requirements.udp_mode" => "native 必须使用已协商的 HTTP/3 数据报。普通原生载荷受路径容量限制；Mosaic 可分片，最大业务包以连接页协商值为准。H2 仅为可靠载包。",
            _ => "空值移除可选条件；同字段 OR，不同字段 AND；未知值取反仍未知",
        }.into(),
        ..Field::default()
    }.with_metadata()
}
fn set_field(node: &mut Value, spec: Spec, text: &str) -> Result<(), &'static str> {
    if text.len() > 8192 {
        return Err("RULE_FIELD_TOO_LARGE");
    }
    let (key, _, input) = spec;
    let (parent, key) = if let Some((parent, key)) = key.split_once('.') {
        let object = node.as_object_mut().ok_or("RULE_OBJECT_REQUIRED")?;
        (object.entry(parent).or_insert_with(|| json!({})), key)
    } else {
        (node, key)
    };
    let object = parent.as_object_mut().ok_or("RULE_OBJECT_REQUIRED")?;
    let text = text.trim();
    if text.is_empty() {
        object.remove(key);
        return Ok(());
    }
    let value = match input {
        "boolean" => Value::Bool(text.parse().map_err(|_| "RULE_BOOLEAN_REQUIRED")?),
        "number" => Value::from(text.parse::<u64>().map_err(|_| "RULE_NUMBER_REQUIRED")?),
        "numbers" => Value::Array(
            text.lines()
                .map(|s| s.trim().parse::<u64>().map(Value::from))
                .collect::<Result<_, _>>()
                .map_err(|_| "RULE_NUMBER_REQUIRED")?,
        ),
        "lines" => Value::Array(
            text.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(s.into()))
                .collect(),
        ),
        _ => Value::String(text.into()),
    };
    object.insert(key.into(), value);
    Ok(())
}
fn walk(
    node: &Value,
    path: Vec<String>,
    depth: usize,
    rows: &mut Vec<Row>,
    label: String,
) -> Result<(), &'static str> {
    if depth > 8 || rows.len() > 128 || !node.is_object() {
        return Err("RULE_TREE_LIMIT");
    }
    rows.push(Row {
        path: path.clone(),
        depth,
        label,
    });
    for branch in ["all", "any", "not"] {
        if let Some(children) = node.get(branch) {
            let mut next = path.clone();
            next.push(branch.into());
            if branch == "not" {
                walk(children, next, depth + 1, rows, "非 NOT".into())?;
            } else {
                for (i, child) in children
                    .as_array()
                    .ok_or("RULE_BRANCH_REQUIRED")?
                    .iter()
                    .enumerate()
                {
                    let mut p = next.clone();
                    p.push(i.to_string());
                    walk(
                        child,
                        p,
                        depth + 1,
                        rows,
                        format!(
                            "{} · {}",
                            if branch == "all" {
                                "全部 AND"
                            } else {
                                "任一 OR"
                            },
                            i + 1
                        ),
                    )?;
                }
            }
        }
    }
    Ok(())
}
pub fn present(
    kind: Kind,
    mut document: Value,
    mut selection: Vec<String>,
    edit: Option<Edit>,
) -> Result<Draft, &'static str> {
    if !document.is_object() || selection.len() > 16 {
        return Err("RULE_OBJECT_REQUIRED");
    }
    // Verify every supplied path against a fresh bounded tree before mutating it.
    let mut rows = vec![Row {
        path: vec![],
        depth: 0,
        label: "规则基本设置".into(),
    }];
    if let Some(condition) = document.get("match") {
        walk(
            condition,
            vec!["match".into()],
            1,
            &mut rows,
            "匹配条件".into(),
        )?;
    }
    if !rows.iter().any(|r| r.path == selection) {
        return Err("RULE_SELECTION_INVALID");
    }
    match edit {
        None => {}
        Some(Edit::Fields { values }) => {
            let specs = specs(kind, selection.is_empty());
            let node = at_mut(&mut document, &selection).ok_or("RULE_SELECTION_INVALID")?;
            for (key, value) in values {
                let spec = specs
                    .iter()
                    .find(|(k, _, _)| *k == key)
                    .ok_or("RULE_FIELD_UNKNOWN")?;
                set_field(node, *spec, &value)?;
            }
        }
        Some(Edit::Add { branch }) => {
            if !["all", "any", "not"].contains(&branch.as_str()) {
                return Err("RULE_BRANCH_REQUIRED");
            }
            if selection.is_empty() {
                document
                    .as_object_mut()
                    .ok_or("RULE_OBJECT_REQUIRED")?
                    .entry("match")
                    .or_insert_with(|| json!({}));
                selection.push("match".into());
            } else {
                if !["all", "any", "not"].contains(&branch.as_str()) {
                    return Err("RULE_BRANCH_REQUIRED");
                }
                let node = at_mut(&mut document, &selection).ok_or("RULE_SELECTION_INVALID")?;
                if branch == "not" {
                    if node.get("not").is_some() {
                        return Err("RULE_NOT_ALREADY_EXISTS");
                    }
                    node["not"] = json!({});
                    selection.push(branch);
                } else {
                    let array = node
                        .as_object_mut()
                        .ok_or("RULE_OBJECT_REQUIRED")?
                        .entry(&branch)
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .ok_or("RULE_BRANCH_REQUIRED")?;
                    selection.extend([branch, array.len().to_string()]);
                    array.push(json!({}));
                }
            }
        }
        Some(Edit::Wrap { branch }) => {
            if selection.is_empty() || !["all", "any", "not"].contains(&branch.as_str()) {
                return Err("RULE_SELECTION_INVALID");
            }
            let node = at_mut(&mut document, &selection).ok_or("RULE_SELECTION_INVALID")?;
            let old = node.take();
            *node = if branch == "not" {
                json!({branch:old})
            } else {
                json!({branch:[old]})
            };
        }
        Some(Edit::Remove | Edit::Copy | Edit::Move { .. }) if selection.is_empty() => {
            return Err("RULE_SELECT_CONDITION");
        }
        Some(operation) => {
            let key = selection.pop().ok_or("RULE_SELECTION_INVALID")?;
            let parent = at_mut(&mut document, &selection).ok_or("RULE_SELECTION_INVALID")?;
            if let Some(array) = parent.as_array_mut() {
                let index: usize = key.parse().map_err(|_| "RULE_SELECTION_INVALID")?;
                if index >= array.len() {
                    return Err("RULE_SELECTION_INVALID");
                }
                match operation {
                    Edit::Remove => {
                        array.remove(index);
                        selection.pop();
                    }
                    Edit::Copy => {
                        array.insert(index + 1, array[index].clone());
                        selection.push((index + 1).to_string());
                    }
                    Edit::Move { direction } => {
                        if ![-1, 1].contains(&direction) {
                            return Err("RULE_MOVE_INVALID");
                        }
                        let to = index
                            .checked_add_signed(direction as isize)
                            .filter(|n| *n < array.len())
                            .ok_or("RULE_MOVE_INVALID")?;
                        array.swap(index, to);
                        selection.push(to.to_string());
                    }
                    _ => return Err("RULE_OPERATION_INVALID"),
                }
            } else if matches!(operation, Edit::Remove) {
                parent
                    .as_object_mut()
                    .ok_or("RULE_OBJECT_REQUIRED")?
                    .remove(&key);
            } else {
                return Err("RULE_SELECT_GROUP_CHILD");
            }
        }
    }
    rows.truncate(1);
    if let Some(condition) = document.get("match") {
        walk(
            condition,
            vec!["match".into()],
            1,
            &mut rows,
            "条件 AND".into(),
        )?;
    }
    let node = at(&document, &selection).ok_or("RULE_SELECTION_INVALID")?;
    let fields = specs(kind, selection.is_empty())
        .into_iter()
        .map(|spec| field(node, spec))
        .collect();
    Ok(Draft {
        kind,
        revision: String::new(),
        index: None,
        document,
        selection,
        rows,
        fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structural_edits_preserve_other_fields_and_selection() {
        let document = json!({"name":"keep","action":"reject","match":{"any":[{"domain":["one.invalid"]},{"domain":["two.invalid"]}]}});
        let path = vec!["match".into(), "any".into(), "0".into()];
        let d = present(Kind::Route, document, path, Some(Edit::Copy)).expect("copy");
        assert_eq!(d.document["match"]["any"].as_array().map(Vec::len), Some(3));
        let d = present(
            Kind::Route,
            d.document,
            d.selection,
            Some(Edit::Wrap {
                branch: "not".into(),
            }),
        )
        .expect("wrap");
        assert_eq!(
            d.document["match"]["any"][1]["not"]["domain"][0],
            "one.invalid"
        );
        let d = present(
            Kind::Route,
            d.document,
            d.selection,
            Some(Edit::Move { direction: 1 }),
        )
        .expect("move");
        let d = present(Kind::Route, d.document, d.selection, Some(Edit::Remove)).expect("remove");
        assert_eq!(d.selection, vec!["match"]);
        assert_eq!(d.document["name"], "keep");
        assert_eq!(d.document["match"]["any"].as_array().map(Vec::len), Some(2));
    }
    #[test]
    fn rejects_overbudget_trees_and_unknown_fields_without_a_matcher() {
        let mut tree = json!({"domain":["example.invalid"]});
        for _ in 0..8 {
            tree = json!({"not":tree});
        }
        assert!(present(Kind::Route, json!({"match":tree}), vec![], None).is_err());
        let children = vec![json!({"domain":["example.invalid"]}); 128];
        assert!(present(Kind::Route, json!({"match":{"any":children}}), vec![], None).is_err());
        let values = BTreeMap::from([("network".into(), "tcp".into())]);
        assert!(
            present(
                Kind::Dns,
                json!({"match":{}}),
                vec!["match".into()],
                Some(Edit::Fields { values })
            )
            .is_err()
        );
        assert!(present(Kind::Route, json!({}), vec!["missing".into()], None).is_err());
    }
}
