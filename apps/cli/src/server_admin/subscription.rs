//! Private subscriptions reuse the existing server listener and profile transaction.
pub(super) mod template;
use super::{Manager, Result, confirm, connection, files, prompt};
use clap::{Subcommand, ValueEnum};
use passgo_core::{
    config::ServerConfig,
    subscription::{Published, TEMPLATES},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Template {
    Desktop,
    DesktopLinux,
    DesktopMacos,
    Mobile,
    Openwrt,
    Nodes,
}
impl Template {
    fn name(self) -> &'static str {
        match self {
            Self::Desktop => "desktop.yaml",
            Self::DesktopLinux => "desktop-linux.yaml",
            Self::DesktopMacos => "desktop-macos.yaml",
            Self::Mobile => "mobile.yaml",
            Self::Openwrt => "openwrt.yaml",
            Self::Nodes => "nodes.yaml",
        }
    }
    fn from_name(name: &str) -> Result<Self> {
        Self::value_variants()
            .iter()
            .copied()
            .find(|template| template.name() == name)
            .ok_or_else(|| "未定义的配置模板平台".into())
    }
    fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Windows 桌面完整配置",
            Self::DesktopLinux => "Linux 桌面完整配置",
            Self::DesktopMacos => "macOS 桌面完整配置",
            Self::Mobile => "Android / Apple 全隧道",
            Self::Openwrt => "OpenWrt 完整配置",
            Self::Nodes => "仅节点更新",
        }
    }
}
#[derive(Subcommand)]
pub enum Action {
    /// Inspect or persist client DNS, transport and resource defaults.
    Defaults(Box<template::Options>),
    Publish,
    Show,
    Rotate,
    Disable,
    Export {
        #[arg(value_enum)]
        template: Template,
    },
}
fn token(profile: &Path) -> Result<String> {
    let text = files::text(&profile.join("subscription-token.hex"), 64)?;
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("订阅访问密钥无效".into());
    }
    Ok(text)
}
fn base(server: &ServerConfig, settings: &connection::Settings) -> Result<String> {
    let host = if settings.server_name.contains(':') {
        format!("[{}]", settings.server_name)
    } else {
        settings.server_name.clone()
    };
    let port = server.listen.first().ok_or("缺少监听")?.port();
    if port == 0 {
        return Err("订阅需要固定端口".into());
    }
    let url = format!("https://{host}:{port}");
    Ok(passgo_core::subscription::source(&url)?
        .to_string()
        .trim_end_matches('/')
        .to_string())
}
fn pin_suffix(server: &ServerConfig, settings: &connection::Settings) -> Result<String> {
    if settings.private_ca {
        Ok(format!(
            "#pin-sha256={}",
            passgo_transport::tls::certificate_pin(&files::read(&server.certificate, 16384)?)?
        ))
    } else {
        Ok(String::new())
    }
}
fn check_source_certificate(profile: &Path, settings: &connection::Settings) -> Result<()> {
    let pem = files::read(&profile.join("server.pem"), 16384)?;
    if settings.private_ca {
        passgo_transport::tls::verify_pinned_certificate(&pem, &settings.server_name)?;
    } else {
        passgo_transport::tls::verify_public_certificate(&pem, &settings.server_name)?;
    }
    Ok(())
}
pub(super) use template::{Settings as TemplateSettings, templates};
pub(super) fn refresh(profile: &Path, server: &mut ServerConfig) -> Result<()> {
    let Some(published) = &server.subscription else {
        return Ok(());
    };
    let device_id = published.device_id.clone();
    let settings = connection::read(profile)?.ok_or("订阅缺少连接设置")?;
    check_source_certificate(profile, &settings).map_err(
        |_| "订阅证书的名称、有效期或内容无效；请在证书菜单检查。自签证书可使用指纹订阅",
    )?;
    let secret = token(profile)?;
    let mut resolved = server.clone();
    resolved.certificate = profile.join("server.pem");
    let hash = hex::encode(Sha256::digest(hex::decode(&secret)?));
    let device_token = files::text(&profile.join("device-token.hex"), 64)?;
    let profiles = templates(&resolved, &settings, Some(&secret), &device_token)?;
    server.subscription = Some(Published {
        device_id,
        token_sha256: hash,
        profiles,
    });
    server.validate()?;
    files::atomic(
        &profile.join("server.toml"),
        toml::to_string_pretty(server)?.as_bytes(),
        0o600,
    )
}
fn show(manager: &Manager) -> Result<()> {
    let profile = manager.active()?.ok_or("先完成配置")?;
    let server = ServerConfig::load(&profile.join("server.toml"))?;
    if server.subscription.is_none() {
        return Err("尚未发布订阅；选择生成订阅链接".into());
    }
    let settings = connection::read(&profile)?.ok_or("缺少连接设置")?;
    let pin = pin_suffix(&server, &settings)?;
    let root = format!(
        "{}/subscription/{}",
        base(&server, &settings)?,
        token(&profile)?
    );
    println!("私有订阅链接（仅交给自己的设备）：");
    for name in TEMPLATES {
        let label = Template::from_name(name)?.label();
        println!("{label}: {root}/{name}{pin}");
    }
    println!(
        "完整链接用于首次在线导入；仅节点链接用于现有配置的订阅更新。设备令牌仍为 PASSGO_TOKEN，选择连接资料查看。"
    );
    if settings.private_ca {
        println!(
            "自签订阅已附证书指纹；复制完整链接到新版 PassGo，首次下载即可核验，无需换公信证书。更换自签证书后需同步新链接。"
        );
    }
    println!(
        "完整配置已包含节点认证信息。OpenWrt 默认识别 LAN 接口；特殊网络可手动调整。节点订阅保留本地 DNS、规则与认证信息。保存后启动生效。"
    );
    Ok(())
}
async fn execute(manager: &Manager, action: Action) -> Result<()> {
    match action {
        Action::Defaults(options) => defaults(manager, *options),
        Action::Show => show(manager),
        Action::Export { template } => {
            let profile = manager.active()?.ok_or("先完成配置")?;
            let server = ServerConfig::load(&profile.join("server.toml"))?;
            let settings = connection::read(&profile)?.ok_or("缺少连接设置")?;
            let secret = server
                .subscription
                .as_ref()
                .map(|_| token(&profile))
                .transpose()?;
            let device_token = files::text(&profile.join("device-token.hex"), 64)?;
            let profiles = templates(&server, &settings, secret.as_deref(), &device_token)?;
            print!("{}", profiles.get(template.name()).ok_or("模板缺失")?);
            Ok(())
        }
        action => {
            if manager.config.join("draft").exists() {
                return Err("有尚未保存的修改；先保存或放弃，再管理订阅".into());
            }
            let active = manager.active()?.ok_or("先完成配置")?;
            let mut config: ServerConfig =
                toml::from_str(&files::text(&active.join("server.toml"), 1024 * 1024)?)?;
            let disable = matches!(action, Action::Disable);
            if !disable {
                let settings = connection::read(&active)?.ok_or("缺少连接设置")?;
                check_source_certificate(&active, &settings).map_err(
                    |_| "证书名称、有效期或内容无效；请在证书菜单检查。自签与公信证书均可发布订阅",
                )?;
            }
            if !confirm(
                "YES",
                if disable {
                    "停用全部订阅链接并重启服务；会中断现有连接。"
                } else {
                    "保存私有订阅并重启服务；会中断现有连接。链接持有者可读取节点配置。"
                },
            )? {
                return Ok(());
            }
            let draft = manager.draft(false)?;
            if disable {
                config.subscription = None;
                let path = draft.join("subscription-token.hex");
                if path.try_exists()? {
                    std::fs::remove_file(path)?;
                }
            } else {
                if config.subscription.is_none() || matches!(action, Action::Rotate) {
                    files::atomic(
                        &draft.join("subscription-token.hex"),
                        hex::encode(rand::random::<[u8; 32]>()).as_bytes(),
                        0o600,
                    )?;
                }
                // Refresh reads per-platform limits and the authorized device
                // from existing exports, including when rotating the link.
                if config.subscription.is_none() {
                    config.subscription = Some(Published {
                        device_id: config.devices.first().ok_or("缺少授权设备")?.id.clone(),
                        token_sha256: String::new(),
                        profiles: BTreeMap::new(),
                    });
                }
            }
            files::atomic(
                &draft.join("server.toml"),
                toml::to_string_pretty(&config)?.as_bytes(),
                0o600,
            )?;
            manager.save()?;
            manager.start(false)?;
            if disable {
                println!("订阅已停用；原链接失效。客户端配置和设备令牌保持不变。");
                Ok(())
            } else {
                show(manager)
            }
        }
    }
}
fn defaults(manager: &Manager, options: template::Options) -> Result<()> {
    let active = manager.active()?.ok_or("先完成配置")?;
    let mut settings = connection::read(&active)?.ok_or("缺少连接设置")?;
    if !options.changed() {
        println!("{}", serde_json::to_string_pretty(&settings.template)?);
        return Ok(());
    }
    options.apply(&mut settings.template)?;
    if manager.config.join("draft").exists() {
        return Err("先保存或放弃已有草稿".into());
    }
    if !confirm(
        "SAVE",
        "保存客户端默认参数，刷新已启用的订阅并重启本服务；设备身份和订阅链接保持。",
    )? {
        return Ok(());
    }
    let draft = manager.draft(false)?;
    connection::write(&draft, &settings)?;
    manager.save()?;
    manager.start(false)?;
    println!("客户端默认参数已保存；已启用的订阅已刷新，现有客户端须预览后手动应用。");
    Ok(())
}
pub async fn run(manager: &Manager, action: Option<Action>) -> Result<()> {
    if let Some(action) = action {
        return execute(manager, action).await;
    }
    loop {
        println!(
            "\n订阅与客户端\n 1. 生成 / 更新订阅链接\n 2. 查看 / 复制订阅链接\n 3. 更换订阅访问密钥（旧链接失效）\n 4. 停用订阅\n 5. 导出桌面模板\n 6. 导出移动端模板\n 7. 导出 OpenWrt 模板\n 8. 查看连接资料与设备令牌\n 9. 客户端默认参数\n 0. 返回首页"
        );
        let action = match prompt("选择: ")?.as_str() {
            "0" => return Ok(()),
            "1" => Action::Publish,
            "2" => Action::Show,
            "3" => Action::Rotate,
            "4" => Action::Disable,
            "5" => Action::Export {
                template: Template::Desktop,
            },
            "6" => Action::Export {
                template: Template::Mobile,
            },
            "7" => Action::Export {
                template: Template::Openwrt,
            },
            "8" => {
                connection::show(manager, true)?;
                continue;
            }
            "9" => {
                let active = manager.active()?.ok_or("先完成配置")?;
                let settings = connection::read(&active)?.ok_or("缺少连接设置")?;
                println!(
                    "现有参数：{}",
                    serde_json::to_string_pretty(&settings.template)?
                );
                let resolver = |label: &str| -> Result<Option<std::net::SocketAddr>> {
                    let value = prompt(label)?;
                    Ok(if value.is_empty() {
                        None
                    } else {
                        Some(value.parse()?)
                    })
                };
                let bootstrap_dns = resolver("节点引导 DNS（IP:端口，留空保留）: ")?;
                let direct_dns = resolver("直连 DNS（IP:端口，留空保留）: ")?;
                let proxy_dns = resolver("代理 DNS（IP:端口，留空保留）: ")?;
                let test_url = prompt("测速 HTTP(S) 地址（留空保留）: ")?;
                let rate = prompt(
                    "客户端上传上限（默认 Mbps，可加 MB/s、KiB/s、B/s；0 不限；留空保留）: ",
                )?;
                let buffer = prompt("共享缓冲预算（字节；0 自动；留空保留）: ")?;
                let window = prompt("每流窗口上界（字节；0 自动；留空保留）: ")?;
                let congestion = prompt("H3 拥塞控制（cubic / bbr / new-reno；留空保留）: ")?;
                Action::Defaults(Box::new(template::Options {
                    congestion: (!congestion.is_empty()).then_some(congestion),
                    bootstrap_dns,
                    direct_dns,
                    proxy_dns,
                    test_url: (!test_url.is_empty()).then_some(test_url),
                    upload_limit: if rate.is_empty() {
                        None
                    } else {
                        Some(passgo_control::rate::admin_input(&rate)?)
                    },
                    buffer_bytes: if buffer.is_empty() {
                        None
                    } else {
                        Some(buffer.parse()?)
                    },
                    window_bytes: if window.is_empty() {
                        None
                    } else {
                        Some(window.parse()?)
                    },
                    ..Default::default()
                }))
            }
            _ => {
                println!("请选择 0-9");
                continue;
            }
        };
        if let Err(error) = execute(manager, action).await {
            println!("订阅操作未确认成功: {error}");
        }
    }
}
