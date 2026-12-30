//! A small task-oriented homepage; advanced operations remain discoverable below it.
use super::{Action, Manager, Result, Rollback, confirm, execute, prompt, service, status};
use std::{io, process::Command};

const HOME: &str = "\n 1. 配置向导与参数\n 2. 服务启停与状态\n 3. 订阅链接与客户端\n 4. 证书与自动续期\n 5. 程序与规则更新\n 6. 备份、回退与卸载\n 0. 退出";
async fn group(manager: &Manager, category: &str) -> Result<()> {
    loop {
        println!(
            "{}",
            match category {
                "1" =>
                    "\n配置向导与参数\n 1. 首次配置\n 2. 修改常用参数\n 3. 手动编辑 / 继续上次修改\n 4. 检查配置（不保存）\n 5. 检查并保存修改\n 6. 放弃尚未保存的修改\n 7. Linux 网络优化与恢复\n 0. 返回首页",
                "2" =>
                    "\n服务启停与状态\n 1. 启动 / 重启并设开机启动\n 2. 停止并关闭开机启动\n 3. 刷新详细状态\n 4. 查看日志与启动失败原因\n 0. 返回首页",
                "4" =>
                    "\n证书与自动续期\n 1. 申请 / 更换证书\n 2. 执行 ACME 续期检查\n 0. 返回首页",
                "5" => "\n程序与规则更新\n 1. 升级程序\n 2. 更新规则库\n 0. 返回首页",
                "6" =>
                    "\n备份、回退与卸载\n 1. 备份配置\n 2. 恢复备份\n 3. 恢复上一次保存的配置\n 4. 恢复上一个程序版本\n 5. 卸载服务（保留配置）\n 0. 返回首页",
                _ => return Ok(()),
            }
        );
        let choice = prompt("选择: ")?;
        if choice == "0" {
            return Ok(());
        }
        let action = match (category, choice.as_str()) {
            ("1", "1") => Some(Action::Configure),
            ("1", "2") => Some(Action::Settings),
            ("1", "3") => Some(Action::Edit),
            ("1", "4") => Some(Action::Check),
            ("1", "5") if confirm("SAVE", "检查并保存修改；重启后才生效。")? => {
                Some(Action::Save)
            }
            ("1", "6") if confirm("DISCARD", "放弃尚未保存的修改。")? => {
                Some(Action::DiscardDraft)
            }
            ("1", "7") => Some(Action::Network),
            ("2", "1") if confirm("YES", "启动 / 重启；会中断已有连接。")? => {
                Some(Action::Start)
            }
            ("2", "2") if confirm("YES", "停止服务。")? => Some(Action::Stop),
            ("2", "3") => Some(Action::Status),
            ("2", "4") => {
                if !Command::new("journalctl")
                    .args(["--unit", service::UNIT, "--lines=80", "--no-pager"])
                    .status()?
                    .success()
                {
                    return Err("日志读取失败".into());
                }
                None
            }
            ("4", "1") => Some(Action::Certificate),
            ("4", "2") => Some(Action::RenewCertificate),
            ("5", "1") if confirm("YES", "升级会重启正在运行的服务。")? => {
                Some(Action::Update)
            }
            ("5", "2") => Some(Action::Rules),
            ("6", "1") => {
                println!("备份包含设备令牌及 TLS 私钥，请选择私有目录。");
                Some(Action::Backup {
                    path: prompt("新备份目录绝对路径: ")?.into(),
                })
            }
            ("6", "2") => {
                let path = prompt("备份目录路径: ")?.into();
                if confirm("RESTORE", "恢复配置文件；随后需要重启。")? {
                    Some(Action::Restore { path })
                } else {
                    None
                }
            }
            ("6", "3") if confirm("ROLLBACK", "回退配置文件；随后需要重启。")? => {
                Some(Action::Rollback {
                    kind: Rollback::Config,
                })
            }
            ("6", "4") if confirm("ROLLBACK", "回退程序文件；随后需要重启。")? => {
                Some(Action::Rollback {
                    kind: Rollback::Program,
                })
            }
            ("6", "5") => Some(Action::Uninstall),
            _ => {
                println!("已取消或选项无效");
                None
            }
        };
        if let Some(action) = action {
            if let Err(error) = execute(manager, action).await {
                println!("操作未确认成功: {error}；尚未保存的修改保留。");
            }
            if !manager.shortcut.exists() {
                return Ok(());
            }
        }
    }
}
pub(super) async fn run(manager: &Manager) -> Result<()> {
    loop {
        println!(
            "\n================================================\n PassGo · {} · 快捷命令 pg\n================================================",
            crate::BUILD_LABEL
        );
        if let Err(error) = status(manager) {
            println!("状态读取失败: {error}");
        }
        println!("{HOME}");
        let result = async {
            let choice = prompt("选择: ")?;
            match choice.as_str() {
                "0" => return Ok(false),
                "1" | "2" | "4" | "5" | "6" => group(manager, &choice).await?,
                "3" => super::subscription::run(manager, None).await?,
                _ => println!("请选择 0-6"),
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(manager.shortcut.exists())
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
            Err(error) => println!("操作未确认成功: {error}；尚未保存的修改保留。"),
        }
    }
}
