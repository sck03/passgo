//! Small terminal forms reuse the same private draft, validation and CAS commit.
use super::{Manager, Result, confirm, files, offer_restart, prompt};
use passgo_core::config::ServerConfig;
use std::{net::SocketAddr, path::PathBuf};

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
    let text = toml::to_string_pretty(config).map_err(|_| "服务配置无法写为 TOML")?;
    let restored = ServerConfig::decode(text.as_bytes())
        .map_err(|_| "配置候选回读失败，请检查字段和 1 MiB 大小限制")?;
    if serde_json::to_value(&restored)? != serde_json::to_value(config)? {
        return Err("配置候选回读不一致，未写入".into());
    }
    files::atomic(path, text.as_bytes(), 0o600)
}

mod limits;

fn candidate(manager: &Manager) -> Result<(super::transaction::Revision, ServerConfig)> {
    let expected = manager.revision()?;
    let draft = manager.config.join("draft");
    let source = if draft.try_exists()? {
        draft
    } else {
        manager.active()?.ok_or("请先创建配置")?
    };
    Ok((expected, Manager::document(&source)?))
}

pub(super) fn devices(manager: &Manager) -> Result<()> {
    let (revision, mut config) = candidate(manager)?;
    if limits::edit(&mut config, prompt)? {
        limits::overview(&config);
        submit(manager, &revision, &config, None)?;
    }
    Ok(())
}

pub(super) fn run(manager: &Manager) -> Result<()> {
    if manager.active()?.is_none() && !manager.config.join("draft").exists() {
        return Err("请到“配置 → 首次配置向导”创建配置".into());
    }
    loop {
        println!(
            "\n常用参数：1 主/备用端口与 IPv6  2 共享上限（0 不限速）  3 协议与路径  4 导入证书  5 共享入口端口组  6 资源与窗口  7 H3 拥塞控制  8 协议专用端口组  9 Linux 网络优化  0 返回"
        );
        let choice = prompt("选择: ")?;
        if choice == "0" {
            return Ok(());
        }
        if choice == "9" {
            super::network_settings::run(manager)?;
            continue;
        }
        if !matches!(
            choice.as_str(),
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8"
        ) {
            println!("请选择 0-9");
            continue;
        }
        let (expected, mut config) = candidate(manager)?;
        let mut certificate_change = None;
        let first_port = config
            .listen
            .first()
            .ok_or("未保存的配置副本缺少监听；请用手动编辑修复或丢弃未保存的配置副本")?
            .port();
        println!(
            "当前监听：{:?}；共享上行 {}；路径 {}",
            config.listen,
            passgo_control::rate::describe(config.upload_bytes_per_second),
            config.path
        );
        super::connection::show_protocol_ports(&config);
        match choice.as_str() {
            "1" => {
                let primary = value("主端口（空保留）: ", first_port)?;
                let old_backup = config
                    .listen
                    .iter()
                    .find(|p| p.port() != first_port)
                    .map_or(0, |p| p.port());
                let backup = value("备用端口（空保留，0 关闭）: ", old_backup)?;
                let text =
                    prompt("主备端口启用 IPv6？[y/n，空保留绑定；自定义地址请用手动编辑]: ")?;
                let dual = match text.to_ascii_lowercase().as_str() {
                    "" => None,
                    "y" => Some(true),
                    "n" => Some(false),
                    _ => return Err("请输入 y、n 或留空".into()),
                };
                config.revise_listener_ports(primary, backup, dual)?;
            }
            "2" => {
                let text =
                    prompt("共享上行（默认 Mbps，可加 MB/s、KiB/s、B/s；空保留，0 不限）: ")?;
                if !text.is_empty() {
                    config.upload_bytes_per_second = passgo_control::rate::admin_input(&text)?;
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
                    if !config.protocol_ports.is_empty() {
                        println!("协议专用组已保留；新增启用的协议须在选项 8 分配端口后保存。");
                    }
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
                passgo_transport::tls::server(&certificate, &key, b"h2")?;
                let private_ca = prompt("该证书是自签/私有 CA？[y/N] ")?.eq_ignore_ascii_case("y");
                certificate_change = Some((certificate, key, private_ca));
            }
            "5" => {
                if !config.protocol_ports.is_empty() {
                    println!(
                        "已有协议专用端口组，请选 8 编辑；新增监听请使用手动编辑，或先在选项 8 清空所有专用组恢复共享。"
                    );
                    continue;
                }
                if config
                    .listen
                    .iter()
                    .any(|address| !address.ip().is_unspecified())
                {
                    println!(
                        "当前含具体 IP 地址绑定，请在手动编辑中修改端口组并保留地址；此处不会改成通配监听。"
                    );
                    continue;
                }
                let text =
                    prompt("入口端口组（逗号或范围，最多32；空保留，如443,8443,10000-10003）: ")?;
                if !text.is_empty() {
                    let ports = passgo_core::config::parse_ports(&text)?;
                    let dual = config.listen.iter().any(SocketAddr::is_ipv6);
                    config.listen = passgo_core::config::listener_group(&ports, dual)?;
                }
                println!(
                    "端口组随订阅同步；端口选择只影响新流。保存本身不应用，需要重启；重启会中断已有连接。系统和云防火墙需允许这些端口，程序不自动修改防火墙。"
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
                    "BBR 使用当前 QUIC 实现；H2 的 TCP 拥塞控制由操作系统执行，可在选项 9 修改。保存 H3 参数后需要重启。"
                );
            }
            "8" => {
                let ports: std::collections::BTreeSet<_> =
                    config.listen.iter().map(SocketAddr::port).collect();
                println!("可分配监听端口：{ports:?}。输入逗号或范围；空保留，- 清除此协议组。");
                println!(
                    "专用方案须覆盖所有启用协议及监听端口；清空全部专用组恢复共享。可给停用协议预留端口组。"
                );
                for descriptor in &passgo_protocol::registry::DESCRIPTORS {
                    let current = config.protocol_ports.get(&descriptor.id);
                    let text = prompt(&format!(
                        "{}（{}，当前 {}）: ",
                        descriptor.label,
                        if config.protocols.contains(&descriptor.id) {
                            "启用"
                        } else {
                            "停用"
                        },
                        current.map_or_else(|| "未设置".to_string(), |ports| format!("{ports:?}"))
                    ))?;
                    match text.as_str() {
                        "" => {}
                        "-" => {
                            config.protocol_ports.remove(&descriptor.id);
                        }
                        _ => {
                            let group = passgo_core::config::parse_ports(&text)?;
                            if group.is_empty() || group.iter().any(|port| !ports.contains(port)) {
                                return Err(
                                    "协议组只能使用现有监听端口；新增监听请使用手动编辑".into()
                                );
                            }
                            config.protocol_ports.insert(descriptor.id, group);
                        }
                    }
                }
                println!("专用组候选已编辑；保存前校验完整性，保存并重启后随订阅同步。");
            }
            _ => unreachable!(),
        }
        println!(
            "候选监听：{:?}；共享上行 {}；路径 {}。节点端口/路径/证书变化须同步客户端。",
            config.listen,
            passgo_control::rate::describe(config.upload_bytes_per_second),
            config.path
        );
        super::connection::show_protocol_ports(&config);
        submit(manager, &expected, &config, certificate_change)?;
    }
}

fn submit(
    manager: &Manager,
    expected: &super::transaction::Revision,
    config: &ServerConfig,
    certificate_change: Option<(Vec<u8>, Vec<u8>, bool)>,
) -> Result<()> {
    let lock = manager.begin(expected)?;
    let draft = if manager.config.join("draft").try_exists()? {
        manager.config.join("draft")
    } else {
        manager.draft(false)?
    };
    let editing = manager.draft_lock()?;
    if let Some((certificate, key, private_ca)) = certificate_change {
        files::atomic(&draft.join("server.pem"), &certificate, 0o600)?;
        files::atomic(&draft.join("server-key.pem"), &key, 0o600)?;
        if let Some(mut settings) = super::connection::read(&draft)? {
            settings.acme = None;
            settings.private_ca = private_ca;
            settings.issued_at = super::acme::now()?;
            super::connection::write(&draft, &settings)?;
        }
    }
    write_candidate(&draft.join("server.toml"), config)?;
    let candidate = manager.revision()?;
    drop(editing);
    drop(lock);
    if confirm("SAVE", "检查并保存候选；其他输入保留未保存的配置副本。")? {
        let lock = manager.begin(&candidate)?;
        super::save(manager)?;
        drop(lock);
        offer_restart(manager)?;
    }
    Ok(())
}
