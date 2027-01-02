//! Keep the product store, service journal and certificate history distinct.
use super::{Manager, Result, service};
use crate::log_store;
use std::{collections::BTreeMap, process::Command};

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Source {
    Current,
    Issues,
    Product,
    Service,
    Certificate,
    Maintenance,
}

fn current_pid(state: &BTreeMap<String, String>) -> Option<u32> {
    if state.get("ActiveState")?.as_str() != "active" {
        return None;
    }
    state.get("MainPID")?.parse().ok().filter(|p| *p != 0)
}

fn product(manager: &Manager, issues: bool, pid: Option<u32>) -> Result<serde_json::Value> {
    let report = log_store::server_read(manager.data.join("logs"), issues, pid)
        .map_err(|error| format!("产品日志不可读取，请核对目录权限和日志存储。{error}"))?;
    if let Some(pid) = pid
        && (report["start_confirmed"] != true
            || current_pid(&manager.platform.info()?) != Some(pid))
    {
        return Err("未能确认本次进程的启动边界，请查阅留存期内的产品日志。".into());
    }
    Ok(report)
}

pub(super) fn summary(manager: &Manager, state: &BTreeMap<String, String>) {
    let Some(pid) = current_pid(state) else {
        return;
    };
    match product(manager, true, Some(pid)) {
        Ok(report) => {
            let count = report["text"].as_str().unwrap_or_default().lines().count();
            let prefix = if report["truncated"] == true {
                "至少 "
            } else {
                ""
            };
            println!("本次运行 · 产品日志留存范围内有 {prefix}{count} 条告警或错误记录");
        }
        Err(error) => println!("本次运行 · {error}"),
    }
}

pub(super) fn show(manager: &Manager, source: Source) -> Result<()> {
    if matches!(source, Source::Service | Source::Certificate) {
        let unit = if matches!(source, Source::Service) {
            service::UNIT
        } else {
            "passgo-certificate.service"
        };
        let output = manager.platform.run(
            Command::new("journalctl").args(["--unit", unit, "--lines=80", "--no-pager"]),
            5,
        )?;
        if !output.status.success() {
            return Err(format!("无法读取 {unit} 的系统日志").into());
        }
        println!("{unit} · 系统日志最近 80 行");
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            println!("{}", line.replace(char::is_control, ""));
        }
        return Ok(());
    }
    let (title, issues, pid) = match source {
        Source::Current => {
            let state = manager.platform.info()?;
            let pid = current_pid(&state)
                .ok_or("没有已确认的运行进程，请查看留存期内的产品日志或系统服务日志。")?;
            ("本次运行的产品告警和错误", true, Some(pid))
        }
        Source::Issues => ("产品告警和错误", true, None),
        Source::Product => ("产品日志", false, None),
        Source::Maintenance => ("日志维护", false, None),
        _ => unreachable!(),
    };
    let report = product(manager, issues, pid)?;
    if matches!(source, Source::Maintenance) {
        let timestamp = |value: &serde_json::Value| {
            value
                .as_u64()
                .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t as i64).ok())
                .and_then(|t| {
                    t.format(&time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .unwrap_or_else(|| "未记录".into())
        };
        let last = timestamp(&report["last_cleanup"]);
        println!("自动清理由运行中的核心执行 · 上次成功清理 {last}");
        println!(
            "占用 {} / {} B · 过期 {} 条 · 容量淘汰 {} 段 · 无效 {} 条",
            report["used_bytes"],
            report["capacity_bytes"],
            report["expired"],
            report["evicted"],
            report["invalid"]
        );
        println!(
            "丢日志 {} 条 · 写失败 {} 次 · 自动清理失败 {} 次",
            report["dropped"], report["write_failed"], report["cleanup_failed"]
        );
        let error = &report["last_cleanup_error"];
        if let Some(kind) = error["kind"].as_str() {
            let reason = match kind {
                "permission" => "目录或文件权限不足",
                "invalid_store" => "日志存储格式异常",
                "busy" => "日志存储正忙",
                "no_space" => "存储空间不足",
                _ => "存储读写失败",
            };
            println!(
                "最近一次自动清理失败 · {} · {reason}",
                timestamp(&error["utc"])
            );
        }
        return Ok(());
    }
    println!("{title} · 最长保留 24 小时");
    let text = report["text"].as_str().ok_or("日志响应格式无效")?;
    if report["truncated"] == true {
        println!("显示最近 {} 条，前面还有记录。", text.lines().count());
    }
    if text.is_empty() {
        println!("在可读取范围内没有匹配记录。");
    } else {
        print!("{text}");
    }
    Ok(())
}

pub(super) fn prune(manager: &Manager) -> Result<()> {
    log_store::server_prune(manager.data.join("logs"))?;
    println!("已按保留策略清理产品日志，系统日志保持不变。");
    Ok(())
}
