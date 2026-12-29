//! Redacted effects, shared by import previews and configuration editors.
use super::ClientConfig;
use serde_json::{Value, json};
/// Full imports still invalidate trust loaded from external files. Only explicit
/// scheduler controls preserve path observations; new commands default to reset.
#[cfg(any(feature = "client", test))]
pub(crate) fn preserves_paths(command: &passgo_control::Command) -> bool {
    matches!(
        command,
        passgo_control::Command::UploadLimit { .. }
            | passgo_control::Command::AdaptiveUpload { .. }
    )
}
pub(crate) fn restart_required(old: &ClientConfig, next: &ClientConfig) -> bool {
    old.listen != next.listen
        || old.resources != next.resources
        || old.tun != next.tun
        || old.control != next.control
        || old.dns.as_ref().map(|d| d.fake_ip_range) != next.dns.as_ref().map(|d| d.fake_ip_range)
        || old.dns.as_ref().map(|d| d.listen) != next.dns.as_ref().map(|d| d.listen)
        || old.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref())
            != next.dns.as_ref().and_then(|d| d.fake_ip_store.as_ref())
}
pub fn compare(old: Option<&ClientConfig>, next: &ClientConfig) -> Value {
    let restart = old.is_none_or(|old| restart_required(old, next));
    let capture = old.is_none_or(|old| old.tun != next.tun);
    json!({"restart_required": restart,"capture_review_required":capture,
        "immediate":["共享上行限额与大流退让"],"new_connections":["节点、协议、地址族、路由与 DNS"],
        "note":if restart {"离线保存后须由拥有网络设置的后台管理器重启；保存不代表系统接管成功"} else {"核心确认应用后生效；已有连接保留原配置"}})
}
