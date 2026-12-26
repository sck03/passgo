//! Small terminal forms reuse the same private draft, validation and CAS commit.
use super::{Manager, Result, confirm, files, offer_restart, prompt};
use passgo_core::config::ServerConfig;
use std::{net::SocketAddr, path::PathBuf};

pub(super) fn listeners(primary: u16, backup: u16, dual: bool) -> Result<Vec<SocketAddr>> {
    if primary == 0 || primary == backup {
        return Err("主端口须为 1-65535；备用为 0 或不同的端口".into());
    }
    let mut result = Vec::new();
    for port in [primary, backup].into_iter().filter(|p| *p != 0) {
        result.push(format!("0.0.0.0:{port}").parse()?);
        if dual {
            result.push(format!("[::]:{port}").parse()?);
        }
    }
    Ok(result)
}

fn value<T: std::str::FromStr>(label: &str, current: T) -> Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let text = prompt(label)?;
    if text.is_empty() {
        Ok(current)
    } else {
        Ok(text.parse()?)
    }
}

pub(super) fn write_candidate(path: &std::path::Path, config: &ServerConfig) -> Result<()> {
    let text = toml::to_string_pretty(config)?;
    if text.len() > 1024 * 1024 {
        return Err("配置候选超过 1 MiB".into());
    }
    files::atomic(path, text.as_bytes(), 0o600)
}

pub(super) fn run(manager: &Manager) -> Result<()> {
    if manager.active()?.is_none() && !manager.config.join("draft").exists() {
        return Err("先选择 1 完成首次配置".into());
    }
    loop {
        println!(
            "\n常用参数：1 主/备用端口与 IPv6  2 共享上限（0 不限速）  3 协议与路径  4 导入证书  5 入口端口组  6 资源与窗口  7 H3 拥塞控制  0 返回"
        );
        let choice = prompt("选择: ")?;
        if choice == "0" {
            return Ok(());
        }
        if !matches!(choice.as_str(), "1" | "2" | "3" | "4" | "5" | "6" | "7") {
            println!("请选择 0-7");
            continue;
        }
        let draft = if manager.config.join("draft").exists() {
            manager.config.join("draft")
        } else {
            manager.draft(false)?
        };
        let path = draft.join("server.toml");
        let mut config: ServerConfig = toml::from_str(&files::text(&path, 1024 * 1024)?)?;
        let first_port = config
            .listen
            .first()
            .ok_or("未保存的配置副本缺少监听；请用高级编辑修复或丢弃未保存的配置副本")?
            .port();
        println!(
            "当前监听：{:?}；共享上行 {} 字节/秒；路径 {}",
            config.listen, config.upload_bytes_per_second, config.path
        );
        match choice.as_str() {
            "1" => {
                let primary = value("主端口（空保留）: ", first_port)?;
                let old_backup = config
                    .listen
                    .iter()
                    .find(|p| p.port() != first_port)
                    .map_or(0, |p| p.port());
                let backup = value("备用端口（空保留，0 关闭）: ", old_backup)?;
                let text = prompt("启用 IPv6？[y/N，空保留当前]: ")?;
                let dual = if text.is_empty() {
                    config.listen.iter().any(SocketAddr::is_ipv6)
                } else {
                    text.eq_ignore_ascii_case("y")
                };
                config.listen = listeners(primary, backup, dual)?;
            }
            "2" => {
                let text = prompt("共享上行 KiB/秒（空保留，0 不设置固定限速）: ")?;
                if !text.is_empty() {
                    config.upload_bytes_per_second = text
                        .parse::<u64>()?
                        .checked_mul(1024)
                        .ok_or("上行数值过大")?;
                }
            }
            "3" => {
                let choices = passgo_protocol::registry::DESCRIPTORS
                    .iter()
                    .map(|d| d.key)
                    .collect::<Vec<_>>()
                    .join(",");
                let text = prompt(&format!("允许协议（逗号分隔 {choices}；空保留）: "))?;
                if !text.is_empty() {
                    config.protocols = serde_json::from_value(serde_json::json!(
                        text.split(',').map(str::trim).collect::<Vec<_>>()
                    ))?;
                }
                let text = prompt("服务路径（如 /passgo，空保留）: ")?;
                if !text.is_empty() {
                    config.path = text;
                }
            }
            "4" => {
                let certificate = PathBuf::from(prompt("公开证书 PEM 完整路径: ")?);
                let key = PathBuf::from(prompt("私钥 PEM 完整路径: ")?);
                let certificate = files::read(&certificate, 16384)?;
                let key = files::read(&key, 16384)?;
                if !confirm("YES", "把证书和私钥写入私有未保存的配置副本。")? {
                    continue;
                }
                files::atomic(&draft.join("server.pem"), &certificate, 0o600)?;
                files::atomic(&draft.join("server-key.pem"), &key, 0o600)?;
                if let Some(mut settings) = super::connection::read(&draft)? {
                    settings.acme = None;
                    settings.private_ca =
                        prompt("该证书是自签/私有 CA？[y/N]: ")?.eq_ignore_ascii_case("y");
                    settings.issued_at = super::acme::now()?;
                    super::connection::write(&draft, &settings)?;
                }
            }
            "5" => {
                let text =
                    prompt("入口端口组（逗号或范围，最多32；空保留，如443,8443,10000-10003）: ")?;
                if !text.is_empty() {
                    let ports = passgo_core::config::parse_ports(&text)?;
                    let dual = config.listen.iter().any(SocketAddr::is_ipv6);
                    config.listen = passgo_core::config::listener_group(&ports, dual)?;
                }
                println!(
                    "端口组随订阅同步；新流选入口，已建立业务保留。系统和云防火墙需允许这些端口，程序不自动修改防火墙。"
                );
            }
            "6" => {
                config.resources.buffer_bytes = value(
                    "共享缓冲预算字节（0 按主机选择，空保留）: ",
                    config.resources.buffer_bytes,
                )?;
                config.resources.window_bytes = value(
                    "每流协商窗口上界字节（0 自动，空保留）: ",
                    config.resources.window_bytes,
                )?;
                config.resources.flows =
                    value("可选业务配额（0 不设置，空保留）: ", config.resources.flows)?;
            }
            "7" => {
                let text = prompt("H3 拥塞控制 cubic / bbr / new-reno（空保留）: ")?;
                if !text.is_empty() {
                    config.resources.congestion = serde_json::from_value(serde_json::json!(text))?;
                }
                println!(
                    "BBR 使用当前 QUIC 实现；H2 的 TCP 拥塞控制由操作系统执行。保存后需要重启。"
                );
            }
            _ => unreachable!(),
        }
        // Validation failure keeps the typed candidate as a private draft, never live state.
        write_candidate(&path, &config)?;
        println!(
            "候选监听：{:?}；共享上行 {} 字节/秒；路径 {}。节点端口/路径/证书变化须同步客户端。",
            config.listen, config.upload_bytes_per_second, config.path
        );
        if confirm("SAVE", "检查并保存候选；其他输入保留未保存的配置副本。")?
        {
            manager.save()?;
            super::certificate_timer(manager)?;
            offer_restart(manager)?;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bounded_main_backup_listeners_share_the_same_service() {
        assert!(super::listeners(0, 0, false).is_err());
        assert!(super::listeners(24443, 24443, true).is_err());
        let addresses = super::listeners(24443, 8443, true).expect("listeners");
        assert_eq!(addresses.len(), 4);
        assert_eq!(
            addresses
                .iter()
                .map(std::net::SocketAddr::port)
                .collect::<Vec<_>>(),
            [24443, 24443, 8443, 8443]
        );
        assert_eq!(
            super::listeners(24443, 0, false).expect("listener").len(),
            1
        );
    }
}
