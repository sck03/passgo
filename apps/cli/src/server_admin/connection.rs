//! Explicit connection exports; routine status never prints device secrets.
use super::{Manager, Result, acme, files};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub host: String,
    pub server_name: String,
    pub private_ca: bool,
    pub issued_at: u64,
    pub acme: Option<acme::Settings>,
    #[serde(default)]
    pub template: super::subscription::TemplateSettings,
}

pub(super) fn read(profile: &Path) -> Result<Option<Settings>> {
    let path = profile.join("connection.toml");
    if !path.try_exists()? {
        return Ok(None);
    }
    let settings: Settings = toml::from_str(&files::text(&path, 8192)?)
        .map_err(|_| "连接设置文件无法解析，请核对字段和格式")?;
    passgo_protocol::Target::new(settings.host.clone(), 1)?;
    if settings.server_name.is_empty() || settings.server_name.len() > 253 {
        return Err("无效 TLS 名称".into());
    }
    settings.template.validate()?;
    Ok(Some(settings))
}

pub(super) fn write(profile: &Path, settings: &Settings) -> Result<()> {
    files::atomic(
        &profile.join("connection.toml"),
        toml::to_string(settings)?.as_bytes(),
        0o600,
    )
}

pub(super) fn show_protocol_ports(config: &passgo_core::config::ServerConfig) {
    if config.protocol_ports.is_empty() {
        println!("协议端口：所有已启用协议共享监听端口组");
        return;
    }
    println!("协议专用端口：");
    for descriptor in &passgo_protocol::registry::DESCRIPTORS {
        let enabled = config.protocols.contains(&descriptor.id);
        let ports = config.protocol_ports.get(&descriptor.id);
        if enabled || ports.is_some() {
            println!(
                "  {}（{}）：{}",
                descriptor.label,
                if enabled { "启用" } else { "预留" },
                ports.map_or_else(
                    || "未分配，保存前须补齐".to_string(),
                    |ports| format!("{ports:?}")
                )
            );
        }
    }
}

pub(super) fn summary(manager: &Manager) -> Result<()> {
    let Some(profile) = manager.active()? else {
        return Ok(());
    };
    let config = passgo_core::config::ServerConfig::load(&profile.join("server.toml"))?;
    print_summary(&config, read(&profile)?.as_ref());
    Ok(())
}

fn print_summary(config: &passgo_core::config::ServerConfig, settings: Option<&Settings>) {
    println!(
        "监听: {}",
        config
            .listen
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "协议: {} · 路径: {}",
        config
            .protocols
            .iter()
            .map(|p| format!("{p:?}"))
            .collect::<Vec<_>>()
            .join(" / "),
        config.path
    );
    show_protocol_ports(config);
    if let Some(settings) = settings {
        println!(
            "连接地址: {} · TLS 名称: {}",
            settings.host, settings.server_name
        );
        println!(
            "证书: {}",
            if settings.private_ca {
                "自签；客户端配置内嵌公开证书"
            } else if settings.acme.is_some() {
                "ACME 公信证书；自动续期"
            } else {
                "已导入；按原证书信任方式使用"
            }
        );
    }
    println!(
        "共享上行: {} · 配置文件已保存（配置 → 手动编辑或继续草稿）",
        passgo_control::rate::describe(config.upload_bytes_per_second)
    );
    println!(
        "订阅: {}（订阅与客户端）",
        if config.subscription.is_some() {
            "已启用"
        } else {
            "尚未发布"
        }
    );
}

pub(super) struct Saved {
    pub server: passgo_core::config::ServerConfig,
    pub settings: Settings,
    pub device_token: String,
}

impl Saved {
    /// Read the identity, trust and address from one selected revision. An
    /// intervening activation must never mix a new token with an older node.
    pub fn load(profile: &Path) -> Result<Self> {
        let server = Manager::check(profile)?;
        let settings = read(profile)?.ok_or("缺少连接设置，请先核对证书和连接名称")?;
        super::subscription::check_source_certificate(profile, &settings)
            .map_err(|_| "证书内容、名称或有效期检查失败")?;
        let device_token = files::text(&profile.join("device-token.hex"), 64)?;
        super::subscription::authorized_device(&server, &device_token)?;
        Ok(Self {
            server,
            settings,
            device_token,
        })
    }

    pub fn basic(&self) -> Result<String> {
        let config = super::subscription::template::basic(&self.server, &self.settings)?;
        Ok(passgo_core::config::document::encode(&config)?)
    }
}

pub(super) fn show(manager: &Manager, show_token: bool) -> Result<()> {
    let profile = manager.active()?.ok_or("先完成配置")?;
    let saved = Saved::load(&profile)?;
    let yaml = saved.basic()?;
    print_summary(&saved.server, Some(&saved.settings));
    println!(
        "\n前台客户端示例，仅启用本机混合代理入口。桌面、移动端和 OpenWrt 请选“订阅与客户端”里的平台模板。\n{yaml}"
    );
    if show_token {
        println!("设备令牌（仅交给自己的客户端）: {}", saved.device_token);
    }
    println!(
        "凭据名称: PASSGO_TOKEN。移动端/路由器填入自己的私有凭据入口；Windows 设置同名环境变量。自签证书已内嵌，不需要上传证书文件。服务端私钥不要交给客户端。"
    );
    println!(
        "TUN/移动全隧道需按平台配置双栈与 DNS；此示例不改变系统接管设置。Cloudflare 普通橙云不支持本服务，应使用仅 DNS。"
    );
    Ok(())
}
