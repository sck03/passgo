//! Read-only restore inventory. Never reads credentials or changes referenced files.
use super::ClientConfig;
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn inspect(config: &ClientConfig, root: &Path) -> Value {
    let mut entries = Vec::new();
    for (index, node) in config.nodes.iter().take(16).enumerate() {
        if node.token.is_none() {
            entries.push(json!({"field":format!("nodes.{index}.token_env"),"kind":"credentials",
                "state":"not_checked","next":format!("节点 {}：配置未附认证信息；请在目标设备保存对应凭据，再连接验证。", index+1)}));
        }
        if let Some(path) = &node.ca_file {
            entries.push(file(root, path, format!("nodes.{index}.ca_file"), "ca",
                format!("节点 {} 的 CA：在证书入口导入原 CA，或核对配置引用的文件；不会安装到系统信任库。", index+1)));
        }
    }
    for (index, source) in config.routing.rule_sets.iter().take(8).enumerate() {
        entries.push(file(
            root,
            &source.path,
            format!("routing.rule_sets.{index}.path"),
            "rule_set",
            format!(
                "规则包 {}：单独恢复原规则文件并核对 SHA-256；不可用时不允许提交。",
                index + 1
            ),
        ));
    }
    if let Some(path) = config
        .dns
        .as_ref()
        .and_then(|dns| dns.fake_ip_store.as_ref())
    {
        entries.push(file(root, path, "dns.fake_ip_store".into(), "fake_ip",
            "FakeIP 数据库：停止原核心后单独迁移并检查权限；新建数据库会改变历史映射，先结束旧连接。".into()));
    }
    if let Some(path) = config.tun.as_ref().and_then(|tun| tun.wintun_dll.as_ref()) {
        entries.push(file(
            root,
            path,
            "tun.wintun_dll".into(),
            "runtime",
            "Wintun：使用适配当前 Windows 架构的随包组件，并核对路径。".into(),
        ));
    }
    let mut note =
        String::from("备份只含配置；以下依赖未打包。文件存在不代表内容、权限或运行账号已验证：");
    for entry in &entries {
        let label = match entry["state"].as_str() {
            Some("missing") => "缺失",
            Some("present_unverified") => "存在，待验证",
            Some("unreadable") => "不可读取或不是普通文件",
            _ => "未核对",
        };
        note.push_str(&format!(
            "\n[{label}] {}",
            entry["next"].as_str().unwrap_or("")
        ));
    }
    json!({"entries":entries,"note":note})
}
fn file(root: &Path, path: &Path, field: String, kind: &str, next: String) -> Value {
    let state = match std::fs::metadata(root.join(path)) {
        Ok(meta) if meta.is_file() => "present_unverified",
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing",
        _ => "unreadable",
    };
    // Field references are sufficient to locate dependencies in the editor;
    // do not copy local paths, tokens or file contents into the report.
    json!({"field":field,"kind":kind,"state":state,"next":next})
}
