//! Generate numbered paths and their actions from the same ordered lists.
use super::{
    Action, Manager, Result, Rollback, confirm, execute_at, log_view::Source, prompt, status,
};
use std::io;

#[derive(Clone, Copy)]
enum Item {
    Run(fn() -> Action),
    Confirm(&'static str, &'static str, fn() -> Action),
    Logs,
    Upgrade,
    VerifyPackage,
    Backup,
    Restore,
}
type Group = (&'static str, &'static [(&'static str, Item)]);
use Item::{Confirm, Run};

const GROUPS: &[Group] = &[
    (
        "配置",
        &[
            ("首次配置向导", Run(|| Action::Configure)),
            ("常用参数", Run(|| Action::Settings)),
            ("手动编辑或继续草稿", Run(|| Action::Edit)),
            ("检查配置", Run(|| Action::Check)),
            (
                "检查并保存",
                Confirm("SAVE", "保存草稿，服务仍需重启才会加载。", || Action::Save),
            ),
            (
                "放弃草稿",
                Confirm("DISCARD", "放弃尚未保存的修改。", || {
                    Action::DiscardDraft
                }),
            ),
            ("Linux 网络优化与恢复", Run(|| Action::Network)),
            ("查看草稿差异", Run(|| Action::Changes)),
            ("设备与限制", Run(|| Action::Devices)),
        ],
    ),
    (
        "服务与诊断",
        &[
            ("启动", Run(|| Action::Start)),
            (
                "停止",
                Confirm("YES", "停止服务，会中断当前连接。", || {
                    Action::Stop
                }),
            ),
            ("刷新详细状态", Run(|| Action::Status)),
            ("日志", Item::Logs),
            (
                "重启并加载保存的配置",
                Confirm("YES", "重启会中断当前连接。", || Action::Restart),
            ),
            ("开启开机自启", Run(|| Action::Enable)),
            ("关闭开机自启", Run(|| Action::Disable)),
            (
                "手动清理过期日志",
                Confirm("PRUNE", "仅按保留策略清理产品日志。", || {
                    Action::PruneLogs
                }),
            ),
        ],
    ),
    ("订阅与客户端", &[]),
    (
        "证书",
        &[
            ("申请或更换证书", Run(|| Action::Certificate)),
            ("执行 ACME 续期检查", Run(|| Action::RenewCertificate)),
            ("查看证书计划", Run(|| Action::CertificateStatus)),
            (
                "按已保存配置同步证书计划",
                Confirm("YES", "仅同步证书续期计划。", || {
                    Action::SyncCertificateTimer
                }),
            ),
        ],
    ),
    (
        "程序与规则",
        &[
            ("升级程序", Item::Upgrade),
            ("更新规则库", Run(|| Action::Rules)),
            ("检查可用版本", Run(|| Action::CheckUpdate)),
            ("验证已解压的程序包", Item::VerifyPackage),
        ],
    ),
    (
        "备份与恢复",
        &[
            ("备份配置", Item::Backup),
            ("恢复备份", Item::Restore),
            (
                "回退配置",
                Confirm(
                    "ROLLBACK",
                    "回退配置文件，随后需要重启。",
                    || Action::Rollback {
                        kind: Rollback::Config,
                    },
                ),
            ),
            (
                "回退程序",
                Confirm(
                    "ROLLBACK",
                    "回退程序文件，随后需要重启。",
                    || Action::Rollback {
                        kind: Rollback::Program,
                    },
                ),
            ),
            ("卸载服务并保留配置", Run(|| Action::Uninstall)),
        ],
    ),
];

pub(super) fn select<'a, T>(
    title: &str,
    items: &'a [(&str, T)],
    back: &str,
) -> Result<Option<&'a T>> {
    println!("\n{title}");
    for (i, (name, _)) in items.iter().enumerate() {
        println!(" {:>2}. {name}", i + 1);
    }
    println!("  0. {back}");
    loop {
        match prompt("选择 ")?.parse::<usize>() {
            Ok(0) => return Ok(None),
            Ok(n) if n <= items.len() => return Ok(Some(&items[n - 1].1)),
            _ => println!("请选择 0 到 {}", items.len()),
        }
    }
}

fn logs(manager: &Manager) -> Result<()> {
    let sources = [
        ("本次运行告警与错误", Source::Current),
        ("留存期内告警与错误", Source::Issues),
        ("产品日志（含启动和转发）", Source::Product),
        ("系统服务记录", Source::Service),
        ("证书续期记录", Source::Certificate),
        ("日志维护和丢弃统计", Source::Maintenance),
    ];
    if let Err(error) = super::log_view::show(manager, Source::Current) {
        println!("{error}");
    }
    while let Some(source) = select("日志来源", &sources, "返回服务与诊断")? {
        if let Err(error) = super::log_view::show(manager, *source) {
            println!("{error}");
        }
    }
    Ok(())
}

fn outcome(manager: &Manager, error: &dyn std::fmt::Display) {
    println!("操作结果需核对。{error}");
    match manager.config.join("draft").try_exists() {
        Ok(true) => println!("检测到草稿，请查看草稿差异并检查配置。"),
        Ok(false) => println!("当前没有草稿。"),
        Err(_) => println!("无法确认草稿状态。"),
    }
}

async fn group(manager: &Manager, items: &[(&str, Item)]) -> Result<()> {
    if items.is_empty() {
        return super::subscription::run(manager, None);
    }
    while let Some(item) = select("选择操作", items, "返回首页")? {
        let mut expected = None;
        let action = match *item {
            Item::Run(action) => action(),
            Item::Confirm(word, message, action) => {
                expected = Some(manager.revision()?);
                if !confirm(word, message)? {
                    continue;
                }
                action()
            }
            Item::Logs => {
                logs(manager)?;
                continue;
            }
            Item::Upgrade => {
                if let Err(error) = super::upgrade::run(manager, super::upgrade::Mode::Confirm) {
                    outcome(manager, &error);
                }
                continue;
            }
            Item::VerifyPackage => Action::VerifyPackage {
                package: prompt("已解压程序包的绝对路径 ")?.into(),
            },
            Item::Backup => {
                println!("备份包含设备令牌及 TLS 私钥，请选择私有目录。");
                Action::Backup {
                    path: prompt("新备份目录绝对路径 ")?.into(),
                }
            }
            Item::Restore => {
                expected = Some(manager.revision()?);
                let path = prompt("备份目录路径 ")?.into();
                if !confirm("RESTORE", "恢复配置文件，随后需要重启。")? {
                    continue;
                }
                Action::Restore { path }
            }
        };
        if let Err(error) = execute_at(manager, action, expected.as_ref()).await {
            outcome(manager, &error);
        }
        if !manager.shortcut.try_exists()? {
            break;
        }
    }
    Ok(())
}

pub(super) async fn run(manager: &Manager) -> Result<()> {
    loop {
        println!("\nPassGo · 快捷命令 pg");
        if let Err(error) = status(manager, false) {
            println!("状态读取失败。{error}");
        }
        let result = async {
            let Some(items) = select("主菜单", GROUPS, "退出")? else {
                return Ok(false);
            };
            group(manager, items).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(manager.shortcut.try_exists()?)
        }
        .await;
        match result {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::UnexpectedEof) =>
            {
                return Ok(());
            }
            Err(error) => outcome(manager, &error),
        }
    }
}
