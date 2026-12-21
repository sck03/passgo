//! Native frontends render these shared fields; validation stays in core.
use super::*;
use crate::config::{NodeGroup, Strategy, groups::MAX_GROUPS};
pub(super) fn fields(config: &ClientConfig, out: &mut Vec<Field>) {
    for index in 0..(config.proxy_groups.len() + 1).min(MAX_GROUPS) {
        let group = config.proxy_groups.get(index);
        for (key, label, value, input) in [
            (
                "name",
                "组名（新组留空忽略）",
                group.map(|g| g.name.clone()).unwrap_or_default(),
                "text",
            ),
            (
                "type",
                "策略 select / fallback / url-test / auto",
                group
                    .map_or("fallback", |g| match g.strategy {
                        Strategy::Manual => "select",
                        Strategy::UrlTest => "url-test",
                        Strategy::Fallback => "fallback",
                        Strategy::Auto => "auto",
                    })
                    .into(),
                "text",
            ),
            (
                "proxies",
                "成员节点（每行一个，按优先顺序）",
                group.map(|g| g.proxies.join("\n")).unwrap_or_default(),
                "lines",
            ),
            (
                "selected",
                "select 固定成员（空为首个）",
                group.and_then(|g| g.selected.clone()).unwrap_or_default(),
                "text",
            ),
            (
                "remove",
                "删除此组（先移除规则引用）",
                "false".into(),
                "boolean",
            ),
        ] {
            out.push(
                Field {
                    key: format!("proxy_groups.{index}.{key}"),
                    label: label.into(),
                    group: format!("节点组 {}", index + 1),
                    value,
                    boolean: input == "boolean",
                    input: input.into(),
                    hint: "仅引用现有节点；禁止嵌套。URLTest 共用测试地址；保存不代表核心已应用。"
                        .into(),
                    ..Field::default()
                }
                .with_metadata(),
            );
        }
    }
}
pub(super) fn edit(
    config: &ClientConfig,
    values: &BTreeMap<String, String>,
) -> Result<Vec<NodeGroup>> {
    let mut groups = Vec::new();
    for index in 0..(config.proxy_groups.len() + 1).min(MAX_GROUPS) {
        let get = |key| {
            values
                .get(&format!("proxy_groups.{index}.{key}"))
                .map(|s| s.trim())
                .ok_or_else(invalid)
        };
        match get("remove")? {
            "true" => continue,
            "false" => {}
            _ => return Err(invalid()),
        }
        let name = get("name")?;
        if name.is_empty() && index == config.proxy_groups.len() {
            continue;
        }
        let strategy = match get("type")? {
            "select" => Strategy::Manual,
            "fallback" => Strategy::Fallback,
            "url-test" => Strategy::UrlTest,
            "auto" => Strategy::Auto,
            _ => return Err(invalid()),
        };
        groups.push(NodeGroup {
            name: name.into(),
            strategy,
            proxies: get("proxies")?
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            selected: (!get("selected")?.is_empty())
                .then(|| get("selected").expect("checked").into()),
        });
    }
    Ok(groups)
}
