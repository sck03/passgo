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
    /// Rebuild and compare all published profiles without printing private links.
    Verify,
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

fn fingerprint(value: &str) -> Result<String> {
    let bytes: [u8; 32] = hex::decode(value)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or("认证信息格式无效")?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(super) fn authorized_device<'a>(
    server: &'a ServerConfig,
    device_token: &str,
) -> Result<&'a str> {
    let hash = fingerprint(device_token)?;
    let mut owners = server
        .devices
        .iter()
        .filter(|d| d.token_sha256.eq_ignore_ascii_case(&hash));
    let owner = owners.next().ok_or("设备令牌与已授权设备不匹配")?;
    if owners.next().is_some()
        || server
            .subscription
            .as_ref()
            .is_some_and(|p| p.device_id != owner.id)
    {
        return Err("无法确认订阅对应的唯一授权设备".into());
    }
    Ok(&owner.id)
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
pub(super) fn check_source_certificate(
    profile: &Path,
    settings: &connection::Settings,
) -> Result<()> {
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
    let hash = fingerprint(&secret)?;
    let device_token = files::text(&profile.join("device-token.hex"), 64)?;
    let profiles = templates(&resolved, &settings, Some(&secret), &device_token)?;
    resolved.certificate.clone_from(&server.certificate);
    resolved.subscription = Some(Published {
        device_id,
        token_sha256: hash,
        profiles,
    });
    resolved.validate()?;
    super::settings::write_candidate(&profile.join("server.toml"), &resolved)?;
    *server = resolved;
    Ok(())
}

pub(super) fn verified_profiles(
    profile: &Path,
    published_only: bool,
) -> Result<BTreeMap<String, String>> {
    let connection::Saved {
        server,
        settings,
        device_token,
    } = connection::Saved::load(profile)?;
    let secret = if let Some(published) = &server.subscription {
        let secret = token(profile)?;
        if fingerprint(&secret)? != published.token_sha256 {
            return Err("订阅密钥与已保存的发布记录不一致".into());
        }
        Some(secret)
    } else if published_only {
        return Err("尚未发布订阅，请先生成订阅链接".into());
    } else {
        None
    };
    let generated = templates(&server, &settings, secret.as_deref(), &device_token)?;
    if let Some(published) = &server.subscription
        && generated != published.profiles
    {
        return Err("已保存的订阅与当前模板不一致，请核对并重新发布".into());
    }
    Ok(generated)
}
pub(super) fn links(profiles: &BTreeMap<String, String>) -> Result<Vec<(&'static str, String)>> {
    let mut links = Vec::with_capacity(TEMPLATES.len());
    let mut nodes = None;
    for name in TEMPLATES {
        let template = Template::from_name(name)?;
        if template == Template::Nodes {
            continue;
        }
        let client = passgo_core::config::document::decode(
            profiles.get(name).ok_or("缺少平台模板")?.as_bytes(),
        )
        .map_err(|_| "无法回读已核对的客户端配置")?;
        links.push((
            template.label(),
            client.profile_source.ok_or("缺少完整配置来源")?.url,
        ));
        let url = client.subscription.ok_or("缺少节点订阅来源")?.url;
        if nodes.as_ref().is_some_and(|previous| previous != &url) {
            return Err("各平台节点订阅来源不一致".into());
        }
        nodes = Some(url);
    }
    let nodes = nodes.ok_or("缺少节点订阅来源")?;
    links.push((Template::Nodes.label(), nodes));
    Ok(links)
}
fn show(manager: &Manager) -> Result<()> {
    let profile = manager.active()?.ok_or("先完成配置")?;
    let profiles = verified_profiles(&profile, true)?;
    let links = links(&profiles)?;
    let pinned = links.iter().any(|(_, url)| url.contains("#pin-sha256="));
    println!("私有订阅链接（仅交给自己的设备）：");
    for (label, url) in links {
        println!("{label}: {url}");
    }
    println!("首次导入请选择对应平台的完整链接。完整配置内含设备令牌和订阅来源，请勿转发。");
    if pinned {
        println!(
            "自签订阅已附证书指纹；复制完整链接到新版 PassGo，首次下载即可核验，无需换公信证书。更换自签证书后需同步新链接。"
        );
    }
    println!(
        "仅节点更新保留本地凭据、信任、DNS 和规则。更换 TLS 名称或证书后请重新预览完整配置。OpenWrt 在 LuCI 网关设置中选择和确认接管入口。"
    );
    Ok(())
}
fn execute(manager: &Manager, action: Action) -> Result<()> {
    match action {
        Action::Defaults(options) => defaults(manager, Some(*options)),
        Action::Show => show(manager),
        Action::Verify | Action::Export { .. } => {
            let profile = manager.active()?.ok_or("先完成配置")?;
            let profiles = verified_profiles(&profile, matches!(action, Action::Verify))?;
            if let Action::Export { template } = action {
                print!("{}", profiles.get(template.name()).ok_or("模板缺失")?);
            } else {
                println!(
                    "已核对本机保存的 {} 份订阅文件、设备身份和证书。在线下载请另行核验。",
                    profiles.len()
                );
            }
            Ok(())
        }
        action => {
            let expected = manager.revision()?;
            if manager.config.join("draft").try_exists()? {
                return Err("有尚未保存的修改；先保存或放弃，再管理订阅".into());
            }
            let active = manager.active()?.ok_or("先完成配置")?;
            let mut config = Manager::document(&active)?;
            config.validate()?;
            let disable = matches!(action, Action::Disable);
            if config.subscription.is_none() && matches!(action, Action::Rotate | Action::Disable) {
                return Err("尚未发布订阅，无可轮换或停用的链接".into());
            }
            if !disable {
                let credential = files::text(&active.join("device-token.hex"), 64)?;
                let device_id = authorized_device(&config, &credential)?.to_owned();
                if config.subscription.is_none() {
                    config.subscription = Some(Published {
                        device_id,
                        token_sha256: String::new(),
                        profiles: BTreeMap::new(),
                    });
                }
                let settings = connection::read(&active)?.ok_or("缺少连接设置")?;
                check_source_certificate(&active, &settings).map_err(
                    |_| "证书名称、有效期或内容无效；请在证书菜单检查。自签与公信证书均可发布订阅",
                )?;
            }
            if !confirm(
                "YES",
                if disable {
                    "停用全部订阅链接并重启服务。设备令牌及已下载的配置仍有效。"
                } else if matches!(action, Action::Rotate) {
                    "更换订阅访问密钥并重启服务。旧链接随即失效，所有客户端需更新订阅地址。"
                } else {
                    "保存私有订阅并重启服务，会中断现有连接。完整链接持有者可读取设备令牌。"
                },
            )? {
                return Ok(());
            }
            let _lock = manager.begin(&expected)?;
            let draft = manager.draft(false)?;
            if disable {
                config.subscription = None;
                let path = draft.join("subscription-token.hex");
                if path.try_exists()? {
                    std::fs::remove_file(path)?;
                }
            } else if config
                .subscription
                .as_ref()
                .is_some_and(|p| p.profiles.is_empty())
                || matches!(action, Action::Rotate)
            {
                files::atomic(
                    &draft.join("subscription-token.hex"),
                    hex::encode(rand::random::<[u8; 32]>()).as_bytes(),
                    0o600,
                )?;
            }
            super::settings::write_candidate(&draft.join("server.toml"), &config)?;
            manager.save()?;
            manager.apply_saved()?;
            if disable {
                println!("订阅已停用；原链接失效。客户端配置和设备令牌保持不变。");
                Ok(())
            } else {
                println!(
                    "订阅已保存并加载。请在“订阅与客户端 → 查看 / 复制订阅链接”或 pg subscription show 查看私有链接。"
                );
                Ok(())
            }
        }
    }
}
fn defaults(manager: &Manager, options: Option<template::Options>) -> Result<()> {
    let expected = manager.revision()?;
    let active = manager.active()?.ok_or("先完成配置")?;
    let mut settings = connection::read(&active)?.ok_or("缺少连接设置")?;
    // The same revision covers the settings displayed before the first prompt
    // and the final confirmation, even if renewal succeeds in the meantime.
    let options = match options {
        Some(options) => options,
        None => {
            println!(
                "现有参数 {}",
                serde_json::to_string_pretty(&settings.template)?
            );
            prompt_options()?
        }
    };
    if !options.changed() {
        println!("{}", serde_json::to_string_pretty(&settings.template)?);
        return Ok(());
    }
    options.apply(&mut settings.template)?;
    if manager.config.join("draft").try_exists()? {
        return Err("先保存或放弃已有草稿".into());
    }
    if !confirm(
        "SAVE",
        "保存客户端默认参数，刷新已启用的订阅并重启本服务；设备身份和订阅链接保持。",
    )? {
        return Ok(());
    }
    let _lock = manager.begin(&expected)?;
    let draft = manager.draft(false)?;
    connection::write(&draft, &settings)?;
    manager.save()?;
    manager.apply_saved()?;
    println!("客户端默认参数已保存；已启用的订阅已刷新，现有客户端须预览后手动应用。");
    Ok(())
}

fn prompt_options() -> Result<template::Options> {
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
    let rate = prompt("客户端上传上限（默认 Mbps，可加 MB/s、KiB/s、B/s；0 不限；留空保留）: ")?;
    let buffer = prompt("共享缓冲预算（字节；0 自动；留空保留）: ")?;
    let window = prompt("每流窗口上界（字节；0 自动；留空保留）: ")?;
    let congestion = prompt("H3 拥塞控制（cubic / bbr / new-reno；留空保留）: ")?;
    let port_strategy = prompt("端口顺序（ordered 配置顺序 / random 随机；留空保留）: ")?;
    let prefer = prompt("优先承载（h3 / h2；留空保留）: ")?;
    Ok(template::Options {
        port_strategy: (!port_strategy.is_empty()).then_some(port_strategy),
        prefer: (!prefer.is_empty()).then_some(prefer),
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
    })
}

pub fn run(manager: &Manager, action: Option<Action>) -> Result<()> {
    if let Some(action) = action {
        return execute(manager, action);
    }
    enum Item {
        Run(fn() -> Action),
        Export(Template),
        Credentials,
        EditDefaults,
    }
    use Item::{Export, Run};
    let items = [
        ("生成 / 更新订阅链接", Run(|| Action::Publish)),
        ("查看 / 复制订阅链接", Run(|| Action::Show)),
        ("更换订阅访问密钥（旧链接失效）", Run(|| Action::Rotate)),
        ("停用订阅", Run(|| Action::Disable)),
        ("导出 Windows 模板", Export(Template::Desktop)),
        ("导出移动端模板", Export(Template::Mobile)),
        ("导出 OpenWrt 模板", Export(Template::Openwrt)),
        ("查看连接资料与设备令牌", Item::Credentials),
        ("客户端默认参数", Item::EditDefaults),
        ("导出 Linux 桌面模板", Export(Template::DesktopLinux)),
        ("导出 macOS 桌面模板", Export(Template::DesktopMacos)),
        ("导出仅节点配置", Export(Template::Nodes)),
        ("核对已发布配置（隐藏私有信息）", Run(|| Action::Verify)),
    ];
    while let Some(item) = super::menu::select("订阅与客户端", &items, "返回首页")? {
        let result = match *item {
            Run(action) => execute(manager, action()),
            Export(template) => execute(manager, Action::Export { template }),
            Item::Credentials => connection::show(manager, true),
            Item::EditDefaults => defaults(manager, None),
        };
        if let Err(error) = result {
            println!("订阅操作结果需核对。{error}");
        }
    }
    Ok(())
}
