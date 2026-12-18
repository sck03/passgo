//! VPS user interface and platform administration; forwarding remains in core.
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
    Ok(prompt(&format!("{label} 输入 {word} 继续: "))? == word)
}
fn status(manager: &Manager) -> Result<()> {
    println!(
        "程序: {}",
        files::pointer(&manager.base.join("current"))?.unwrap_or_else(|| "尚未安装".into())
    );
    let state = service::info()?;
    service::ownership(&manager.unit, manager.installed()?, &state)?;
    println!(
        "系统服务: {} / {}",
        state
            .get("ActiveState")
            .map(String::as_str)
            .unwrap_or("unknown"),
        state
            .get("SubState")
            .map(String::as_str)
            .unwrap_or("unknown")
    );
    if manager.active()?.is_none() {
        println!("配置阶段: 尚未创建");
    } else if state.get("ActiveState").is_none_or(|s| s != "active") {
        println!("配置阶段: 文件已保存；核心未运行");
    } else {
        match manager.ready() {
            Ok(true) => println!("配置阶段: 核心已加载当前文件；本机 TCP/UDP 监听已确认"),
            Ok(false) => println!("配置阶段: 尚未确认核心加载当前文件/程序；可能需要重启"),
            Err(_) => println!("配置阶段: 结果未知待核对；使用配置检查和本地日志"),
        }
    }
    println!("公网可达性、云安全组和 WAN PMTU 仍需实际验证。");
    if manager.config.join("draft").exists() {
        println!("有未提交草稿；读取失败不会清空草稿。");
    }
    Ok(())
}
async fn configure(manager: &Manager) -> Result<()> {
    if manager.active()?.is_some() {
        return Err("配置已存在；请使用草稿编辑以保留身份".into());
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
    println!("1 导入已有证书  2 生成自签证书（客户端必须导入公开 CA，不能关闭 TLS 校验）");
    let cert = match prompt("证书方式 [2]: ")?.as_str() {
        "1" => Some((
            PathBuf::from(prompt("证书 PEM 完整路径: ")?),
            PathBuf::from(prompt("私钥 PEM 完整路径: ")?),
        )),
        "" | "2" => None,
        _ => return Err("请选择 1 或 2".into()),
    };
    println!("将创建独立设备身份并按需下载规则库；CN 和未知公网出口保持拒绝。");
    if !confirm("YES", "保存并检查配置。")? {
        return Ok(());
    }
    let draft = manager.draft(true)?;
    crate::tools::keygen(&draft)?;
    if let Some((cert, key)) = cert {
        files::atomic(
            &draft.join("server.pem"),
            &files::read(&cert, 16384)?,
            0o600,
        )?;
        files::atomic(
            &draft.join("server-key.pem"),
            &files::read(&key, 16384)?,
            0o600,
        )?;
    } else {
        crate::tools::certificate(&draft, vec![host])?;
    }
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
    offer_restart(manager)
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
        return Err("编辑器失败；草稿已保留".into());
    }
    println!(
        "配置影响: 监听/端口、证书、设备授权、出口规则均需要重启。证书与私钥放到草稿的 server.pem/server-key.pem。"
    );
    if confirm("SAVE", "校验并保存；其他输入保留草稿。")? {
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
            Manager::check(&manager.active()?.ok_or("尚未配置")?)?;
            println!("配置检查通过；未改变运行状态。");
            Ok(())
        }
        Action::Configure => configure(manager).await,
        Action::Edit => edit(manager),
        Action::Settings => settings::run(manager),
        Action::Save => manager.save(),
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
        println!("\nPassGo VPS 管理 · 快捷命令 pg");
        if let Err(error) = status(manager) {
            println!("状态读取失败: {error}");
        }
        println!(
            "\n── 安装与配置 ──\n1 首次配置向导    2 常用参数向导    3 只读配置检查\n4 启动/重启并设开机启动    5 停止并关闭开机启动    6 只读状态核对\n── 更新与维护 ──\n7 查看日志    8 升级程序    9 更新规则库    17 高级原文/继续草稿\n── 资料与恢复 ──\n10 备份配置    11 恢复备份    12 客户端连接资料路径\n13 回退上一配置    14 回退上一程序    15 丢弃草稿    16 卸载服务（保留配置）\n0 退出"
        );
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
                "11" => { println!("恢复需要已安装程序和有效规则库；缺少依赖会保留草稿。备份会覆盖当前配置文件选择，随后需要重启。");
                    let path = prompt("备份目录路径: ")?.into(); if confirm("RESTORE", "恢复配置。")? {Some(Action::Restore {path})} else {None} },
                "12" => { println!("配置目录: {:?}\nserver.pem 是公开 CA；device-token.hex 是设备秘密令牌；不得分享 server-key.pem 私钥。", manager.active()?); None },
                "13" if confirm("ROLLBACK", "回退配置文件后需要重启。")? => Some(Action::Rollback {kind: Rollback::Config}),
                "14" if confirm("ROLLBACK", "回退程序文件后需要重启。")? => Some(Action::Rollback {kind: Rollback::Program}),
                "15" if confirm("DISCARD", "永久丢弃当前草稿。")? => Some(Action::DiscardDraft),
                "16" => { execute(manager, Action::Uninstall).await?; if !manager.shortcut.exists() {return Ok(false);} None },
                "17" => Some(Action::Edit),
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
                println!("操作未确认成功: {error}；未提交草稿保留。");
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
