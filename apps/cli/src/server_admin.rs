//! VPS user interface and platform administration; forwarding remains in core.
mod acme;
mod acme_dns;
mod connection;
mod files;
mod manager;
mod service;
mod settings;
#[cfg(test)]
mod tests;

use crate::Result;
use clap::{Subcommand, ValueEnum};
use manager::Manager;
use std::{
    fs::OpenOptions,
    io::{self, BufRead, IsTerminal, Read, Write},
    os::unix::fs::OpenOptionsExt,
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
    },
    Status,
    Check,
    Configure,
    Edit,
    /// Interactive common settings; keeps credentials and uses the owned draft transaction.
    Settings,
    /// Configure or replace TLS through the owned draft transaction.
    Certificate,
    /// Copyable client configuration; secrets require an explicit flag.
    ConnectionInfo {
        #[arg(long)]
        show_token: bool,
    },
    /// Renew an ACME certificate when due, preserving the device identity.
    RenewCertificate,
    Save,
    DiscardDraft,
    Start,
    Stop,
    Rules,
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
fn status(manager: &Manager) -> Result<()> {
    println!("版本: {}", crate::BUILD_LABEL);
    println!("系统: Linux · 架构: {}", std::env::consts::ARCH);
    println!(
        "程序文件: {}",
        if manager.binary()?.is_file() {
            "已安装"
        } else {
            "尚未安装"
        }
    );
    let state = service::info()?;
    service::ownership(&manager.unit, manager.installed()?, &state)?;
    println!("系统服务: {}", service::description(&state));
    if manager.active()?.is_none() {
        println!("配置阶段: 尚未创建");
    } else if state.get("ActiveState").is_none_or(|s| s != "active") {
        if service::startup_failed(&state) {
            println!("配置阶段: 文件已保存；核心启动失败。");
            match service::failure_hint(&manager.platform, &state) {
                Ok(Some(hint)) => println!("启动原因: {hint}"),
                Ok(None) => println!("启动原因: 尚无核心错误记录；选择 7 查看系统服务日志。"),
                Err(_) => println!("启动原因: 日志读取失败；选择 7 手动查看，不要重复盲目启动。"),
            }
        } else {
            match state.get("ActiveState").map(String::as_str) {
                Some("inactive") => println!("配置阶段: 文件已保存；核心未运行。选择 4 启动。"),
                Some("activating") => {
                    println!("配置阶段: 文件已保存；正在启动。稍后选择 6 刷新状态。")
                }
                Some("deactivating") => {
                    println!("配置阶段: 文件已保存；正在停止。稍后选择 6 刷新状态。")
                }
                _ => println!("配置阶段: 文件已保存；核心状态未知。选择 6 重新读取或 7 查看日志。"),
            }
        }
    } else {
        match manager.ready() {
            Ok(true) => println!("配置阶段: 核心已加载当前文件；本机 TCP/UDP 监听已确认"),
            Ok(false) => println!("配置阶段: 尚未确认核心加载当前文件/程序；可能需要重启"),
            Err(_) => println!("配置阶段: 结果未知待核对；使用配置检查和本地日志"),
        }
    }
    println!("公网可达性、云安全组和 WAN PMTU 仍需实际验证。");
    if manager.config.join("draft").exists() {
        println!(
            "有尚未保存的修改；选择 17 继续编辑、3 检查、18 检查并保存，或 15 放弃。运行中的配置不会自动改变。"
        );
    }
    connection::summary(manager)?;
    Ok(())
}
async fn configure(manager: &Manager) -> Result<()> {
    if manager.active()?.is_some() {
        return Err("配置已存在；请选择 2 修改参数或 17 编辑配置，保留原设备身份".into());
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
    let port = prompt("监听端口 [24443]: ")?;
    let port: u16 = if port.is_empty() {
        24443
    } else {
        port.parse()?
    };
    if port == 0 {
        return Err("端口不能为 0".into());
    }
    let dual = prompt("同时监听 IPv6？[y/N]: ")?.eq_ignore_ascii_case("y");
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
            host: host.clone(),
            server_name: host,
            private_ca: cert.is_none(),
            issued_at: acme::now()?,
            acme: acme_settings,
        },
    )?;
    let mut addresses = vec![format!("0.0.0.0:{port}")];
    if dual {
        addresses.push(format!("[::]:{port}"));
    }
    let value = format!(
        "listen = {}\ncertificate = 'server.pem'\nprivate_key = 'server-key.pem'\nupload_bytes_per_second = 20971520\n{}\n[egress]\nrule_cache = {}\nupdate_interval_hours = 24\n",
        serde_json::to_string(&addresses)?,
        files::text(&draft.join("device.toml"), 4096)?,
        serde_json::to_string(&manager.data.join("rules"))?
    );
    files::atomic(&draft.join("server.toml"), value.as_bytes(), 0o600)?;
    if !manager.data.join("rules").exists() {
        manager.update_rules().await?;
    }
    manager.save()?;
    certificate_timer(manager)?;
    println!("\n配置已完成并保存。");
    connection::summary(manager)?;
    println!("选择 12 查看可复制的客户端配置与设备令牌。");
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
    if manager.config.join("draft").exists() {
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
            let (cert, key) = acme::issue(manager, &host, &settings).await?;
            (cert, key, false, Some(settings))
        }
        _ => return Err("请选择 1、2 或 3".into()),
    };
    passgo_transport::tls::server(certificate.as_bytes(), key.as_bytes(), b"h2")?;
    if !confirm("SAVE", "保留设备身份，保存证书候选。")? {
        return Ok(());
    }
    let before = files::pointer(&manager.config.join("current"))?;
    let draft = manager.draft(false)?;
    if manager.active()?.as_ref() != Some(&profile)
        || before != files::pointer(&manager.config.join("current"))?
    {
        return Err("配置冲突；未保存的配置副本保留".into());
    }
    files::atomic(&draft.join("server.pem"), certificate.as_bytes(), 0o600)?;
    files::atomic(&draft.join("server-key.pem"), key.as_bytes(), 0o600)?;
    connection::write(
        &draft,
        &connection::Settings {
            host: host.clone(),
            server_name: host,
            private_ca,
            issued_at: acme::now()?,
            acme: acme_settings,
        },
    )?;
    manager.save()?;
    certificate_timer(manager)?;
    connection::summary(manager)?;
    offer_restart(manager)
}
const CERTIFICATE_SERVICE: &str = "# PassGo certificate renewal v1\n[Unit]\nDescription=PassGo owned ACME renewal\nAfter=network-online.target\n[Service]\nType=oneshot\nEnvironmentFile=-/etc/passgo-server/acme/environment\nExecStart=/usr/local/bin/pg renew-certificate\nUMask=0077\nTimeoutStartSec=360\n";
const CERTIFICATE_TIMER: &str = "# PassGo certificate renewal v1\n[Unit]\nDescription=PassGo daily certificate check\n[Timer]\nOnCalendar=daily\nRandomizedDelaySec=3600\nPersistent=true\n[Install]\nWantedBy=timers.target\n";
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
    if manager.config.join("draft").exists() {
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
        manager.start(false)?;
    }
    Ok(())
}
fn offer_restart(manager: &Manager) -> Result<()> {
    if io::stdin().is_terminal()
        && prompt("现在启动/重启并设开机启动？[y/N]: ")?.eq_ignore_ascii_case("y")
    {
        manager.start(true)?;
    }
    Ok(())
}
fn edit(manager: &Manager) -> Result<()> {
    let draft = manager.config.join("draft");
    if !draft.exists() {
        manager.draft(false)?;
    }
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
    if confirm("SAVE", "检查并保存；其他输入保留本次修改，稍后可继续编辑。")?
    {
        manager.save()?;
    }
    Ok(())
}
fn update(manager: &Manager) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let script = manager
        .binary()?
        .parent()
        .ok_or("release parent")?
        .join("install-vps.sh");
    Err(Command::new("/bin/bash")
        .arg(script)
        .arg("--no-menu")
        .exec()
        .into())
}
async fn execute(manager: &Manager, action: Action) -> Result<()> {
    match action {
        Action::VerifyPackage { package } => {
            println!(
                "VPS package verified: {}",
                Manager::verify_package(&package)?.revision
            );
            Ok(())
        }
        Action::Install { package } => manager.install(&package),
        Action::Status => status(manager),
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
        Action::Certificate => certificate(manager).await,
        Action::ConnectionInfo { show_token } => connection::show(manager, show_token),
        Action::RenewCertificate => renew_certificate(manager).await,
        Action::Save => {
            manager.save()?;
            certificate_timer(manager)?;
            connection::summary(manager)
        }
        Action::DiscardDraft => manager.discard(),
        Action::Start => manager.start(true),
        Action::Stop => manager.stop(),
        Action::Rules => manager.update_rules().await,
        Action::Update => update(manager),
        Action::Uninstall => {
            if confirm(
                "UNINSTALL",
                "停止并移除 PassGo 服务入口；私有配置、密钥和规则保留。",
            )? {
                manager.uninstall()?;
            }
            Ok(())
        }
        Action::Backup { path } => manager.backup(&path),
        Action::Restore { path } => manager.restore(&path),
        Action::Rollback { kind } => manager.rollback(matches!(kind, Rollback::Program)),
    }
}
async fn menu(manager: &Manager) -> Result<()> {
    loop {
        println!(
            "\n============================================================\n  PassGo · Anchor / Quota / Folio · 快捷命令 pg\n============================================================"
        );
        println!(
            "  1. 首次配置：自动证书与设备身份\n  2. 修改常用参数\n  3. 检查配置（不保存）\n------------------------------------------------------------\n  4. 启动 / 重启并设开机启动\n  5. 停止并关闭开机启动\n  6. 刷新运行状态\n  7. 查看日志与启动失败原因\n------------------------------------------------------------\n  8. 升级程序\n  9. 更新规则库\n 12. 查看 / 复制客户端配置与连接资料\n 19. 管理证书与 ACME 自动续期\n------------------------------------------------------------\n 10. 备份配置\n 11. 恢复备份\n 13. 恢复上一次保存的配置\n 14. 恢复上一个程序版本\n 15. 放弃尚未保存的修改\n 16. 卸载服务（保留配置）\n 17. 手动编辑配置文件 / 继续上次修改\n 18. 更新规则库，检查并保存上次修改\n  0. 退出\n============================================================"
        );
        if let Err(error) = status(manager) {
            println!("状态读取失败: {error}");
        }
        println!(
            "能力: 三协议共用一个 Rust 核心；H2 可靠载包不是原生 UDP；原生 UDP 有效载荷至多 1000 B，实际协商可更小。"
        );
        let step = async {
            let action = match prompt("选择: ")?.as_str() {
                "0" => return Ok(false),
                "1" => Some(Action::Configure), "2" => Some(Action::Settings), "3" => Some(Action::Check),
                "4" if confirm("YES", "重启会中断已有连接。")? => Some(Action::Start),
                "5" if confirm("YES", "停止服务。")? => Some(Action::Stop),
                "6" => Some(Action::Status),
                "7" => { Command::new("journalctl").args(["--unit", service::UNIT, "--lines=80", "--no-pager"]).status()?; None },
                "8" if confirm("YES", "升级会重启正在运行的服务。")? => Some(Action::Update),
                "9" => Some(Action::Rules),
                "10" => { println!("备份包含设备令牌及 TLS 私钥，请选择私有目录。"); Some(Action::Backup { path: prompt("新备份目录绝对路径: ")?.into() }) },
                "11" => { println!("恢复需要已安装程序和有效规则库；缺少依赖会保留未保存的配置副本。备份会覆盖当前配置文件选择，随后需要重启。");
                    let path = prompt("备份目录路径: ")?.into(); if confirm("RESTORE", "恢复配置。")? {Some(Action::Restore {path})} else {None} },
                "12" => Some(Action::ConnectionInfo {show_token: true}),
                "13" if confirm("ROLLBACK", "回退配置文件后需要重启。")? => Some(Action::Rollback {kind: Rollback::Config}),
                "14" if confirm("ROLLBACK", "回退程序文件后需要重启。")? => Some(Action::Rollback {kind: Rollback::Program}),
                "15" if confirm("DISCARD", "放弃尚未保存的修改，已保存配置保持不变。")? => Some(Action::DiscardDraft),
                "16" => { execute(manager, Action::Uninstall).await?; if !manager.shortcut.exists() {return Ok(false);} None },
                "17" => Some(Action::Edit),
                "18" if confirm("SAVE", "更新规则库，检查并保存上次修改；重启后才生效。")? => { manager.update_rules().await?; manager.save()?; certificate_timer(manager)?; connection::summary(manager)?; offer_restart(manager)?; None },
                "19" => Some(Action::Certificate),
                _ => { println!("已取消或选项无效"); None },
            };
            if let Some(action) = action { execute(manager, action).await?; }
            Ok::<bool, Box<dyn std::error::Error + Send + Sync>>(true)
        }.await;
        match step {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(error) => {
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::UnexpectedEof)
                {
                    return Ok(());
                }
                println!("操作未确认成功: {error}；尚未保存的修改保留，可选择 17 继续编辑。");
            }
        }
    }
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
    let lock_path = Path::new("/run/lock/passgo-vps.lock");
    if lock_path.is_symlink() {
        return Err("lock symlink refused".into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_path)?;
    lock.try_lock().map_err(|_| "另一个 pg 操作正在进行")?;
    let manager = Manager::new(Path::new("/"));
    if !matches!(action, Some(Action::Install { .. })) && !manager.installed()? {
        return Err("请先安装已校验的 VPS 包".into());
    }
    let result = if let Some(action) = action {
        execute(&manager, action).await
    } else {
        menu(&manager).await
    };
    drop(lock);
    result
}
