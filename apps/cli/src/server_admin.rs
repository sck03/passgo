//! VPS user interface and platform administration; forwarding remains in core.
mod acme;
mod acme_dns;
mod connection;
mod files;
mod listener_plan;
mod log_view;
mod logs;
mod manager;
mod menu;
mod network;
mod network_settings;
mod service;
mod settings;
mod subscription;
#[cfg(test)]
mod tests;
mod transaction;
mod upgrade;

use crate::Result;
use clap::{Subcommand, ValueEnum};
use manager::Manager;
use std::{
    io::{self, BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, ValueEnum)]
pub enum Rollback {
    Config,
    Program,
}
#[derive(Subcommand)]
pub enum Action {
    VerifyPackage {
        #[arg(long)]
        package: PathBuf,
    },
    Install {
        #[arg(long)]
        package: PathBuf,
        #[arg(long)]
        upgrade_from: Option<String>,
    },
    Status,
    Check,
    Changes,
    CertificateStatus,
    SyncCertificateTimer,
    Configure,
    Edit,
    /// Interactive common settings; keeps credentials and uses the owned draft transaction.
    Settings,
    /// Inspect authorized device IDs and edit explicit concurrency and queue limits.
    Devices,
    /// Inspect and manage owned Linux TCP congestion control and MTU probing.
    Network,
    /// Configure or replace TLS through the owned draft transaction.
    Certificate,
    /// Copyable client configuration; secrets require an explicit flag.
    ConnectionInfo {
        #[arg(long)]
        show_token: bool,
    },
    /// Publish and manage private HTTPS subscription URLs on the existing server listener.
    Subscription {
        #[command(subcommand)]
        action: Option<subscription::Action>,
    },
    /// Renew an ACME certificate when due, preserving the device identity.
    RenewCertificate,
    Save,
    DiscardDraft,
    /// Start without restarting a running instance or changing boot policy.
    Start,
    Restart,
    Stop,
    /// Change boot policy without starting the service.
    Enable,
    Disable,
    Logs {
        #[arg(value_enum, default_value = "current")]
        source: log_view::Source,
    },
    PruneLogs,
    Rules,
    /// Check the stable VPS release without installing it or changing service state.
    CheckUpdate,
    Update,
    /// Stop and remove owned service entries; retain private configuration and data.
    Uninstall,
    Backup {
        path: PathBuf,
    },
    Restore {
        path: PathBuf,
    },
    Rollback {
        #[arg(value_enum)]
        kind: Rollback,
    },
}
fn prompt(label: &str) -> Result<String> {
    print!("{label}");
    io::stdout().flush()?;
    let mut input = String::new();
    // Bound user input even when the command is fed from a pipe.
    let count = io::stdin().lock().take(4097).read_line(&mut input)?;
    if count == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    if count > 4096 {
        return Err("输入长度不能超过 4096 字节".into());
    }
    Ok(input.trim().to_string())
}
fn confirm(word: &str, label: &str) -> Result<bool> {
    let accepted = confirmation(&prompt(&format!("{label} 输入 {word} 继续: "))?, word);
    if !accepted {
        println!("已取消：未输入确认词 {word}，没有提交本次操作。");
    }
    Ok(accepted)
}
fn confirmation(input: &str, word: &str) -> bool {
    input.trim().eq_ignore_ascii_case(word)
}
fn status(manager: &Manager, detailed: bool) -> Result<()> {
    let state = manager.platform.info()?;
    service::ownership(&manager.unit, manager.installed()?, &state)?;
    let autostart = match state.get("UnitFileState").map(String::as_str) {
        Some("enabled") => "开启",
        Some("disabled") => "关闭",
        _ => "待核对",
    };
    let current = files::pointer(&manager.config.join("current"))?;
    let release = files::pointer(&manager.base.join("current"))?;
    let draft = manager.config.join("draft").try_exists()?;
    println!(
        "程序 {} · {} · {} · 开机自启{autostart}",
        crate::BUILD_LABEL,
        release.as_deref().map_or("未安装", |id| &id[..8]),
        service::description(&state)
    );
    let config = if current.is_none() {
        "尚未创建，请进入配置向导"
    } else if service::startup_failed(&state) {
        match service::failure_hint(&manager.platform, &state) {
            Ok(Some(hint)) => println!("{hint}"),
            Ok(None) => println!("本次启动原因未确认，请到“服务与诊断 → 日志”查看系统服务记录。"),
            Err(_) => println!("启动日志读取失败，请核对系统服务和日志权限。"),
        }
        "已保存，本次启动失败"
    } else if state.get("ActiveState").is_some_and(|s| s == "active") {
        match manager.ready() {
            Ok(true) => "已加载，TCP/UDP 监听已确认",
            Ok(false) => "已保存，未确认核心加载当前文件或程序",
            Err(_) => "已保存，运行身份或监听核对失败",
        }
    } else if state.get("ActiveState").is_some_and(|s| s == "inactive") {
        "已保存，核心已停止"
    } else {
        "已保存，运行状态待核对"
    };
    println!(
        "配置 {} · {config} · {}",
        current.as_deref().map_or("—", |id| &id[..8]),
        if draft {
            "有未提交草稿"
        } else {
            "无草稿"
        }
    );
    log_view::summary(manager, &state);
    if detailed {
        println!(
            "Linux {} · 公网可达性、云安全组和 WAN PMTU 需独立验证。",
            std::env::consts::ARCH
        );
        connection::summary(manager)?;
    }
    Ok(())
}

fn save(manager: &Manager) -> Result<()> {
    manager.save()?;
    certificate_timer(manager).map_err(|e| {
        format!("配置已保存，草稿已清理。证书计划设置失败，请检查证书，勿重复保存。{e}")
    })?;
    connection::summary(manager).map_err(|e| format!("配置已保存，连接摘要读取失败。{e}").into())
}
async fn configure(manager: &Manager) -> Result<()> {
    let expected = manager.revision()?;
    if manager.active()?.is_some() {
        return Err("配置已存在，请进入“配置”修改常用参数或继续编辑草稿，保留原设备身份".into());
    }
    let host = prompt("客户端用于证书校验的域名或 IP: ")?;
    if host.is_empty()
        || host.len() > 253
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".:-".contains(&b))
        || host.starts_with('-')
    {
        return Err("无效证书名称".into());
    }
    let first = prompt(&format!(
        "协议入口起始端口 [{}]（每种协议连续分配两个端口）: ",
        listener_plan::DEFAULT_FIRST_PORT
    ))?;
    let first: u16 = if first.is_empty() {
        listener_plan::DEFAULT_FIRST_PORT
    } else {
        first.parse()?
    };
    let dual = prompt("同时监听 IPv6？[y/N]: ")?.eq_ignore_ascii_case("y");
    let plan = listener_plan::initial(first, dual)?;
    for descriptor in passgo_protocol::registry::DESCRIPTORS {
        let ports = &plan.protocol_ports[&descriptor.id];
        println!("{}: {}、{}", descriptor.label, ports[0], ports[1]);
    }
    println!(
        "1 导入已有证书  2 自动生成自签证书（客户端配置内嵌公开证书）  3 ACME 自动申请公信证书"
    );
    let cert = match prompt("证书方式 [2]: ")?.as_str() {
        "1" => Some((
            PathBuf::from(prompt("证书 PEM 完整路径: ")?),
            PathBuf::from(prompt("私钥 PEM 完整路径: ")?),
        )),
        "" | "2" => None,
        "3" => Some((PathBuf::new(), PathBuf::new())),
        _ => return Err("请选择 1、2 或 3".into()),
    };
    let acme_settings = if cert
        .as_ref()
        .is_some_and(|(cert, _)| cert.as_os_str().is_empty())
    {
        Some(acme_settings(&host)?)
    } else {
        None
    };
    println!("将创建独立设备身份并按需下载规则库；CN 和未知公网出口保持拒绝。");
    if !confirm("YES", "保存并检查配置。")? {
        return Ok(());
    }
    let lock = manager.begin(&expected)?;
    if manager.config.join("draft").try_exists()? {
        return Err("已有草稿，请先处理".into());
    }
    let issued_acme = if let Some(settings) = &acme_settings {
        Some(acme::issue(manager, &host, settings).await?)
    } else {
        None
    };
    let draft = manager.draft(true)?;
    crate::tools::keygen(&draft)?;
    if let Some((certificate, key)) = issued_acme {
        files::atomic(&draft.join("server.pem"), certificate.as_bytes(), 0o600)?;
        files::atomic(&draft.join("server-key.pem"), key.as_bytes(), 0o600)?;
    } else if let Some((cert, key)) = &cert {
        files::atomic(&draft.join("server.pem"), &files::read(cert, 16384)?, 0o600)?;
        files::atomic(
            &draft.join("server-key.pem"),
            &files::read(key, 16384)?,
            0o600,
        )?;
    } else {
        crate::tools::certificate(&draft, vec![host.clone()])?;
    }
    connection::write(
        &draft,
        &connection::Settings {
            template: Default::default(),
            host: host.clone(),
            server_name: host,
            private_ca: cert.is_none(),
            issued_at: acme::now()?,
            acme: acme_settings,
        },
    )?;
    let value = plan.render(
        &files::text(&draft.join("device.toml"), 4096)?,
        &manager.data.join("rules"),
    )?;
    files::atomic(&draft.join("server.toml"), value.as_bytes(), 0o600)?;
    if !manager.data.join("rules").exists() {
        manager.update_rules().await?;
    }
    save(manager)?;
    drop(lock);
    println!("进入“订阅与客户端 → 查看连接资料”复制客户端配置与设备令牌。");
    offer_restart(manager)
}
fn acme_settings(domain: &str) -> Result<acme::Settings> {
    let email = prompt("ACME 通知邮箱: ")?;
    acme::validate(domain, &email)?;
    println!(
        "使用 Let's Encrypt，确认保存表示同意其服务条款。域名须指向本机，公网 HTTP 80 须可达。已有网站可使用提供挑战路径的 webroot；不会停止网站或修改防火墙。"
    );
    println!(
        "验证方式：1 独立 HTTP（无需 Nginx）  2 已有网站 webroot  3 Cloudflare DNS API  4 其他 DNS 服务商 hook"
    );
    let (root, dns) = match prompt("验证方式 [1]: ")?.as_str() {
        "" | "1" => (String::new(), None),
        "2" => {
            let root = prompt("HTTP 验证网站 webroot 绝对目录: ")?;
            if root.is_empty() {
                return Err("webroot 不能为空".into());
            }
            (root, None)
        }
        "3" => {
            println!(
                "请在启动 pg 前设置 PASSGO_CF_API_TOKEN，仅需该区域的 DNS 编辑权限。凭据只存 root 私有续期文件。DNS 验证无需开放 80/443 或安装 Nginx。"
            );
            (
                String::new(),
                Some(acme_dns::Settings::Cloudflare {
                    zone_id: prompt("Cloudflare Zone ID: ")?,
                    token_env: "PASSGO_CF_API_TOKEN".into(),
                }),
            )
        }
        "4" => {
            println!(
                "hook 接收 present/cleanup、TXT 名称和值，present 必须同步等待 DNS 可见；程序不执行 shell 字符串。"
            );
            (
                String::new(),
                Some(acme_dns::Settings::Hook {
                    executable: prompt("DNS hook 绝对路径: ")?.into(),
                }),
            )
        }
        _ => return Err("请选择 1–4".into()),
    };
    if let Some(dns) = &dns {
        acme_dns::validate(dns)?;
    }
    Ok(acme::Settings {
        email,
        dns,
        webroot: if root.is_empty() {
            None
        } else {
            Some(root.into())
        },
    })
}
async fn certificate(manager: &Manager) -> Result<()> {
    let expected = manager.revision()?;
    if manager.config.join("draft").try_exists()? {
        return Err("已有未保存的配置副本，请先处理以避免覆盖".into());
    }
    let profile = manager.active()?.ok_or("先完成首次配置")?;
    let host = prompt("客户端连接域名或 IP: ")?;
    passgo_protocol::Target::new(host.clone(), 1)?;
    println!("1 导入证书  2 自动自签  3 ACME 公信证书");
    let choice = prompt("证书方式 [2]: ")?;
    let (certificate, key, private_ca, acme_settings) = match choice.as_str() {
        "1" => {
            let cert = files::text(&PathBuf::from(prompt("证书 PEM 完整路径: ")?), 16384)?;
            let key = files::text(&PathBuf::from(prompt("私钥 PEM 完整路径: ")?), 16384)?;
            (
                cert,
                key,
                prompt("是否自签/私有 CA？[y/N]: ")?.eq_ignore_ascii_case("y"),
                None,
            )
        }
        "" | "2" => {
            let cert = rcgen::generate_simple_self_signed(vec![host.clone()])?;
            (
                cert.cert.pem(),
                cert.signing_key.serialize_pem(),
                true,
                None,
            )
        }
        "3" => {
            let settings = acme_settings(&host)?;
            if !confirm("YES", "申请公信证书，同意 Let's Encrypt 服务条款。")? {
                return Ok(());
            }
            let _lock = manager.begin(&expected)?;
            let (cert, key) = acme::issue(manager, &host, &settings).await?;
            (cert, key, false, Some(settings))
        }
        _ => return Err("请选择 1、2 或 3".into()),
    };
    passgo_transport::tls::server(certificate.as_bytes(), key.as_bytes(), b"h2")?;
    if !confirm("SAVE", "保留设备身份，保存证书候选。")? {
        return Ok(());
    }
    let lock = manager.begin(&expected)?;
    let draft = manager.draft(false)?;
    files::atomic(&draft.join("server.pem"), certificate.as_bytes(), 0o600)?;
    files::atomic(&draft.join("server-key.pem"), key.as_bytes(), 0o600)?;
    connection::write(
        &draft,
        &connection::Settings {
            template: connection::read(&profile)?
                .map(|settings| settings.template)
                .unwrap_or_default(),
            host: host.clone(),
            server_name: host,
            private_ca,
            issued_at: acme::now()?,
            acme: acme_settings,
        },
    )?;
    save(manager)?;
    drop(lock);
    offer_restart(manager)
}
const CERTIFICATE_SERVICE: &str = "# PassGo certificate renewal v1\n[Unit]\nDescription=PassGo owned ACME renewal\nAfter=network-online.target\n[Service]\nType=oneshot\nEnvironmentFile=-/etc/passgo-server/acme/environment\nExecStart=/usr/local/bin/pg renew-certificate\nUMask=0077\nTimeoutStartSec=360\n";
const CERTIFICATE_TIMER: &str = "# PassGo certificate renewal v1\n[Unit]\nDescription=PassGo daily certificate check\n[Timer]\nOnCalendar=daily\nRandomizedDelaySec=3600\nPersistent=true\n[Install]\nWantedBy=timers.target\n";
fn certificate_status(manager: &Manager) -> Result<()> {
    let profile = manager.active()?.ok_or("请先完成配置")?;
    let settings = connection::read(&profile)?.ok_or("没有证书记录")?;
    if settings.acme.is_none() {
        println!("当前配置使用手动管理的证书。");
    } else {
        let next = settings.issued_at.saturating_add(60 * 86400);
        let date = time::OffsetDateTime::from_unix_timestamp(i64::try_from(next)?)?
            .format(&time::format_description::well_known::Rfc3339)?;
        println!("ACME 续期窗口自 {date} 开始，实际执行时间由证书计划决定。");
    }
    let output = manager.platform.run(
        Command::new("systemctl").args([
            "show",
            "passgo-certificate.timer",
            "--property=LoadState,UnitFileState,ActiveState,NextElapseUSecRealtime,LastTriggerUSec",
        ]),
        5,
    )?;
    if !output.status.success() {
        return Err("证书计划状态不可读取".into());
    }
    let fields: std::collections::BTreeMap<_, _> = std::str::from_utf8(&output.stdout)?
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect();
    for (name, label) in [
        ("LoadState", "安装状态"),
        ("UnitFileState", "开机启用"),
        ("ActiveState", "运行状态"),
        ("LastTriggerUSec", "上次触发"),
        ("NextElapseUSecRealtime", "下次触发"),
    ] {
        println!(
            "{label} · {}",
            fields
                .get(name)
                .copied()
                .filter(|s| !s.is_empty())
                .unwrap_or("未确认")
        );
    }
    Ok(())
}

fn certificate_timer(manager: &Manager) -> Result<()> {
    let Some(profile) = manager.active()? else {
        return Ok(());
    };
    let enabled = connection::read(&profile)?.is_some_and(|s| s.acme.is_some());
    for (name, body) in [
        ("passgo-certificate.service", CERTIFICATE_SERVICE),
        ("passgo-certificate.timer", CERTIFICATE_TIMER),
    ] {
        let path = manager.unit.with_file_name(name);
        if path.try_exists()? && files::text(&path, 8192)? != body {
            return Err("证书定时服务存在非 PassGo 内容，已保存配置；拒绝覆盖".into());
        }
        if enabled {
            files::atomic(&path, body.as_bytes(), 0o644)?;
        }
    }
    if enabled {
        manager
            .platform
            .checked(Command::new("systemctl").arg("daemon-reload"), 30)?;
        manager.platform.checked(
            Command::new("systemctl").args(["enable", "--now", "passgo-certificate.timer"]),
            30,
        )?;
    } else if manager
        .unit
        .with_file_name("passgo-certificate.timer")
        .try_exists()?
    {
        manager.platform.checked(
            Command::new("systemctl").args(["disable", "--now", "passgo-certificate.timer"]),
            30,
        )?;
    }
    Ok(())
}
fn remove_certificate_timer(manager: &Manager) -> Result<()> {
    let timer = manager.unit.with_file_name("passgo-certificate.timer");
    let service = manager.unit.with_file_name("passgo-certificate.service");
    for (path, body) in [(&timer, CERTIFICATE_TIMER), (&service, CERTIFICATE_SERVICE)] {
        if path.try_exists()? && files::text(path, 8192)? != body {
            return Err("证书定时服务非本程序所有，拒绝删除".into());
        }
    }
    if timer.try_exists()? {
        manager.platform.checked(
            Command::new("systemctl").args(["disable", "--now", "passgo-certificate.timer"]),
            30,
        )?;
        std::fs::remove_file(timer)?;
    }
    if service.try_exists()? {
        std::fs::remove_file(service)?;
    }
    Ok(())
}
async fn renew_certificate(manager: &Manager) -> Result<()> {
    let profile = manager.active()?.ok_or("先完成配置")?;
    files::verify(&profile)?;
    let Some(mut settings) = connection::read(&profile)? else {
        return Ok(());
    };
    let Some(acme) = &settings.acme else {
        return Ok(());
    };
    let now = acme::now()?;
    if now
        .checked_sub(settings.issued_at)
        .ok_or("系统时间早于证书记录")?
        < 60 * 86400
    {
        println!("证书尚未到续期窗口；没有发起申请。");
        return Ok(());
    }
    if manager.config.join("draft").try_exists()? {
        return Err("已有未保存的配置副本，续期保留当前证书，待下次检查".into());
    }
    let running = manager.ready()?;
    let (certificate, key) = acme::issue(manager, &settings.server_name, acme).await?;
    if manager.active()?.as_ref() != Some(&profile) {
        return Err("续期期间配置改变，保留当前证书".into());
    }
    let draft = manager.draft(false)?;
    files::atomic(&draft.join("server.pem"), certificate.as_bytes(), 0o600)?;
    files::atomic(&draft.join("server-key.pem"), key.as_bytes(), 0o600)?;
    settings.issued_at = now;
    connection::write(&draft, &settings)?;
    manager.save()?;
    if running {
        manager.apply_saved()?;
    }
    Ok(())
}
fn offer_restart(manager: &Manager) -> Result<()> {
    if !io::stdin().is_terminal() {
        return Ok(());
    }
    let expected = manager.revision()?;
    if prompt("现在加载已保存配置？运行中的服务将重启，开机设置保持不变 [y/N] ")
        .map_err(|_| "配置已保存，未收到重启选择")?
        .eq_ignore_ascii_case("y")
    {
        let _lock = manager.begin(&expected)?;
        manager.apply_saved()?;
    }
    Ok(())
}
fn edit(manager: &Manager) -> Result<()> {
    let lock = manager.lock()?;
    let draft = manager.config.join("draft");
    if !draft.try_exists()? {
        manager.draft(false)?;
    }
    let editing = manager.draft_lock()?;
    drop(lock);
    let editor = std::env::var_os("VISUAL")
        .or_else(|| std::env::var_os("EDITOR"))
        .unwrap_or_else(|| "vi".into());
    // One executable path, never shell-evaluate EDITOR or profile text.
    let result = Command::new(editor)
        .arg(draft.join("server.toml"))
        .status()?;
    if !result.success() {
        return Err("编辑器失败；未保存的配置副本已保留".into());
    }
    println!(
        "正在编辑尚未保存的配置副本。监听/端口、证书、设备授权、出口规则均需要重启才生效。证书与私钥放到该副本目录的 server.pem/server-key.pem。"
    );
    let expected = manager.revision()?;
    if confirm("SAVE", "检查并保存。其他输入保留草稿，稍后可继续编辑。")? {
        let _lock = manager.begin(&expected)?;
        drop(editing);
        save(manager)?;
    }
    Ok(())
}
async fn execute(manager: &Manager, action: Action) -> Result<()> {
    execute_at(manager, action, None).await
}
async fn execute_at(
    manager: &Manager,
    action: Action,
    observed: Option<&transaction::Revision>,
) -> Result<()> {
    // Interactive flows acquire their own lock after the final confirmation.
    let _lock = match &action {
        Action::VerifyPackage { .. }
        | Action::Status
        | Action::ConnectionInfo { .. }
        | Action::Logs { .. }
        | Action::Check
        | Action::Configure
        | Action::Edit
        | Action::Settings
        | Action::Devices
        | Action::Network
        | Action::Certificate
        | Action::Subscription { .. }
        | Action::CheckUpdate
        | Action::Update => None,
        Action::Uninstall => {
            let revision = manager.revision()?;
            if !confirm(
                "UNINSTALL",
                "停止并移除 PassGo 服务入口。保留私有配置、密钥和规则。",
            )? {
                return Ok(());
            }
            Some(manager.begin(&revision)?)
        }
        Action::Install { .. } => Some(manager.lock()?),
        _ => Some(if let Some(expected) = observed {
            manager.begin(expected)?
        } else {
            manager.lock()?
        }),
    };
    match action {
        Action::VerifyPackage { package } => {
            println!(
                "VPS package verified: {}",
                Manager::verify_package(&package)?.revision
            );
            Ok(())
        }
        Action::Install {
            package,
            upgrade_from,
        } => {
            if let Some(commit) = upgrade_from {
                upgrade::check_previous(manager, &commit)?;
            }
            manager.install(&package)
        }
        Action::Status => status(manager, true),
        Action::Changes => manager.changes(),
        Action::CertificateStatus => certificate_status(manager),
        Action::SyncCertificateTimer => certificate_timer(manager),
        Action::Check => {
            let draft = manager.config.join("draft");
            let candidate = if draft.try_exists()? {
                draft
            } else {
                manager.active()?.ok_or("尚未配置")?
            };
            Manager::check(&candidate)?;
            println!(
                "配置检查通过: {}；未保存或改变运行状态。",
                candidate.display()
            );
            Ok(())
        }
        Action::Configure => configure(manager).await,
        Action::Edit => edit(manager),
        Action::Settings => settings::run(manager),
        Action::Devices => settings::devices(manager),
        Action::Network => network_settings::run(manager),
        Action::Certificate => certificate(manager).await,
        Action::ConnectionInfo { show_token } => connection::show(manager, show_token),
        Action::Subscription { action } => subscription::run(manager, action),
        Action::RenewCertificate => renew_certificate(manager).await,
        Action::Save => save(manager),
        Action::DiscardDraft => manager.discard(),
        Action::Start => manager.start(),
        Action::Restart => manager.restart(),
        Action::Stop => manager.stop(),
        Action::Enable => manager.autostart(true),
        Action::Disable => manager.autostart(false),
        Action::Logs { source } => log_view::show(manager, source),
        Action::PruneLogs => log_view::prune(manager),
        Action::Rules => manager.update_rules().await,
        Action::CheckUpdate => upgrade::run(manager, upgrade::Mode::Check),
        Action::Update => upgrade::run(manager, upgrade::Mode::Apply),
        Action::Uninstall => manager.uninstall(),
        Action::Backup { path } => manager.backup(&path),
        Action::Restore { path } => manager.restore(&path),
        Action::Rollback { kind } => manager.rollback(matches!(kind, Rollback::Program)),
    }
}
async fn menu(manager: &Manager) -> Result<()> {
    menu::run(manager).await
}
pub async fn run(action: Option<Action>) -> Result<()> {
    if matches!(action, Some(Action::VerifyPackage { .. })) {
        return execute(
            &Manager::new(Path::new("/")),
            action.expect("matched action"),
        )
        .await;
    }
    let uid = service::run(Command::new("id").arg("-u"), 5)?;
    if !uid.status.success()
        || String::from_utf8(uid.stdout)?.trim() != "0"
        || !Path::new("/run/systemd/system").is_dir()
    {
        return Err("需要 root 和 systemd；请执行 sudo pg。OpenWrt 使用独立安装器。".into());
    }
    let manager = Manager::new(Path::new("/"));
    if !matches!(action, Some(Action::Install { .. })) && !manager.installed()? {
        return Err("请先安装已校验的 VPS 包".into());
    }
    if let Some(action) = action {
        execute(&manager, action).await
    } else {
        menu(&manager).await
    }
}
