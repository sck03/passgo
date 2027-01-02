//! VPS command adapter and terminal form for the shared tuning transaction.
use super::{Manager, Result, confirm, files, network, prompt, service};
use std::{path::PathBuf, process::Command};

struct System<'a>(&'a service::Platform);
impl network::Kernel for System<'_> {
    fn read(&self, key: &str) -> Result<String> {
        if !matches!(
            key,
            network::CONGESTION | network::AVAILABLE | network::MTU_PROBING
        ) {
            return Err("unsupported network key".into());
        }
        let output = self.0.run(Command::new("sysctl").args(["-n", key]), 5)?;
        if !output.status.success() || output.stdout.len() > 4096 {
            return Err(format!("{key} 无法读取；内核不支持或权限不足").into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }
    fn write(&self, key: &str, value: &str) -> Result<()> {
        if !matches!(key, network::CONGESTION | network::MTU_PROBING) {
            return Err("unsupported network key".into());
        }
        let output = self.0.run(
            Command::new("sysctl")
                .args(["-q", "-w"])
                .arg(format!("{key}={value}")),
            5,
        )?;
        if !output.status.success() {
            return Err(format!("{key} 写入失败；内核不支持或权限不足").into());
        }
        Ok(())
    }
    fn load_bbr(&self) -> Result<()> {
        let output = self.0.run(Command::new("modprobe").arg("tcp_bbr"), 5)?;
        if !output.status.success() {
            return Err("发行版 tcp_bbr 模块不可用或加载权限不足；没有安装/替换内核".into());
        }
        Ok(())
    }
}

fn managed<T>(
    manager: &Manager,
    operation: impl FnOnce(network::Managed<'_>, System<'_>) -> T,
) -> Result<T> {
    let state = manager.base.join("network.state");
    let config: PathBuf = manager
        .config
        .parent()
        .ok_or("missing etc directory")?
        .join("sysctl.d/90-passgo-vps.conf");
    Ok(operation(
        network::Managed {
            state: &state,
            config: &config,
            atomic: &files::atomic,
        },
        System(&manager.platform),
    ))
}

fn show(report: network::Report) -> Result<()> {
    println!(
        "Linux 网络状态：{}",
        match report.outcome {
            network::Outcome::Confirmed => "CONFIRMED（已核对）",
            network::Outcome::Degraded => "DEGRADED（降级/未完成请求）",
            network::Outcome::Unknown => "UNKNOWN（未确认）",
        }
    );
    for message in report.messages {
        println!("{message}");
    }
    if report.outcome == network::Outcome::Unknown {
        return Err(
            "Linux 网络维护结果 UNKNOWN；原值快照/恢复证据保留，请使用 pg network 查看并恢复"
                .into(),
        );
    }
    Ok(())
}

pub fn install(manager: &Manager) -> Result<()> {
    show(managed(manager, |managed, system| {
        managed.apply(&system, network::Request::Recommended, true)
    })?)
}

pub fn uninstall(manager: &Manager) -> Result<()> {
    show(managed(manager, |managed, system| {
        managed.restore(&system, true)
    })?)
}

pub fn run(manager: &Manager) -> Result<()> {
    loop {
        println!(
            "\nLinux 网络优化（全 VPS 生效，TCP 算法主要影响新建 TCP 连接；与 H3/QUIC 拥塞控制独立）。"
        );
        for line in managed(manager, |managed, system| managed.status(&system))? {
            println!("{line}");
        }
        println!(
            "仅管理 TCP 拥塞控制和 TCP MTU 黑洞探测；无法治愈完全断网。其他 sysctl 持久文件不改动，重启后最终值须复核。"
        );
        println!(
            "1 应用推荐（支持时 BBR、MTU 黑洞探测；保留已有 MTU=2）  2 修改 TCP 算法  3 修改 MTU 探测  4 恢复受管原值  0 返回"
        );
        let choice = prompt("选择: ")?;
        if choice == "0" {
            return Ok(());
        }
        if choice == "4" {
            if confirm(
                "RESTORE",
                "删除自有持久设置；只恢复仍等于模块所设值的运行参数，保留人工修改。",
            )? {
                let _lock = manager.lock()?;
                show(managed(manager, |managed, system| {
                    managed.restore(&system, false)
                })?)?;
            }
            continue;
        }
        let value;
        let request = match choice.as_str() {
            "1" => network::Request::Recommended,
            "2" => {
                value = prompt(
                    "输入内核支持的 TCP 算法名称（空取消；bbr 可尝试加载已有 tcp_bbr 模块）: ",
                )?;
                if value.is_empty() {
                    continue;
                }
                network::Request::Congestion(&value)
            }
            "3" => {
                value = prompt("MTU 探测 0 关闭 / 1 检测黑洞后启用 / 2 总是启用（空取消）: ")?;
                if value.is_empty() {
                    continue;
                }
                network::Request::MtuProbing(&value)
            }
            _ => {
                println!("请选择 0–4");
                continue;
            }
        };
        if confirm(
            "APPLY",
            "立即写入全 VPS 网络参数并建立独立持久配置；不会重启 PassGo。",
        )? {
            let _lock = manager.lock()?;
            show(managed(manager, |managed, system| {
                managed.apply(&system, request, false)
            })?)?;
        }
    }
}
