//! Inert node impact preview, including changes that validation will refuse.
use super::*;
pub(super) fn describe(config: &ClientConfig, values: &BTreeMap<String, String>) -> String {
    let mut lines = Vec::new();
    for (i, node) in config.nodes.iter().enumerate() {
        let value = |name| {
            values
                .get(&format!("nodes.{i}.{name}"))
                .map(String::as_str)
                .unwrap_or("")
        };
        let removed = value("remove") == "true";
        let renamed = value("name") != node.name;
        let moved = !value("move_to").is_empty();
        if !removed && !renamed && !moved {
            continue;
        }
        let groups = config
            .proxy_groups
            .iter()
            .filter(|g| g.proxies.contains(&node.name))
            .map(|g| g.name.as_str())
            .collect::<Vec<_>>();
        if !groups.is_empty() {
            lines.push(format!(
                "此节点还被节点组 {} 引用；须同时修改成员，否则保存会拒绝。",
                groups.join("、")
            ));
        }
        let mut count = 0;
        let shown = config
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| r.node.as_deref() == Some(node.name.as_str()))
            .filter_map(|(j, _)| {
                count += 1;
                (count <= 32).then(|| (j + 1).to_string())
            })
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "节点 {}：{}；规则引用 {} 条（序号 {}，最多显示 32 条）。{}{}",
            i + 1,
            if removed {
                "将删除"
            } else if renamed {
                "将重命名"
            } else {
                "将重排"
            },
            count,
            if shown.is_empty() { "无" } else { &shown },
            if i == 0 {
                "当前首选节点受影响；手选/回退顺序以保存后顺序为准。"
            } else if moved {
                "首选和回退顺序可能变化。"
            } else {
                ""
            },
            if config.subscription.is_some() {
                "已配置订阅，下一次订阅更新可能覆盖手动节点更改。"
            } else {
                "无订阅覆盖。"
            }
        ));
    }
    lines.join("\n")
}
