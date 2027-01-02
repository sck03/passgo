//! A query is read-only. Pin the selected tag across confirmation and check
//! the installed revision again under the installer's transaction lock.
use super::{Manager, Result, confirm, files};
use std::{os::unix::process::CommandExt, process::Command};

pub(super) enum Mode {
    Check,
    Confirm,
    Apply,
}

fn build(tag: &str) -> Result<u64> {
    let Some((_, suffix)) = tag.strip_prefix("vps-v").and_then(|v| v.split_once("-r")) else {
        return Err("无法确认公开稳定版版本号".into());
    };
    let (number, _) = suffix.split_once('-').ok_or("缺少版本信息")?;
    Ok(number.parse()?)
}

pub(super) fn check_previous(manager: &Manager, commit: &str) -> Result<()> {
    if !manager.installed()?
        || files::pointer(&manager.base.join("current"))?.as_deref() != Some(commit)
        || manager.config.join("draft").try_exists()?
    {
        return Err("当前程序已变化或有未提交的配置草稿。请核对后再升级。".into());
    }
    Ok(())
}

pub(super) fn run(manager: &Manager, mode: Mode) -> Result<()> {
    let revision = manager.revision()?;
    let binary = manager.binary()?;
    let release = binary.parent().ok_or("缺少安装目录")?;
    let package = Manager::verify_package(release)?;
    if release.file_name().and_then(|id| id.to_str()) != Some(&package.revision) {
        return Err("当前程序与安装清单不一致".into());
    }
    let meta: serde_json::Value =
        serde_json::from_slice(&files::read(&release.join("BUILD.json"), 4096)?)?;
    let installed = meta["build"].as_u64().ok_or("当前包缺少构建号")?;
    let script = release.join("install-vps.sh");
    let output = manager.platform.run(
        Command::new("/bin/bash").arg(&script).arg("--check-update"),
        90,
    )?;
    if !output.status.success() {
        return Err(
            "未能读取公开稳定版。请核对发行记录、GitHub 连接、curl 和 python3。程序未更改。".into(),
        );
    }
    let value = std::str::from_utf8(&output.stdout)?.trim();
    let latest = build(value)?;
    if revision != manager.revision()? {
        return Err("检查期间程序或配置已变化，请刷新后再核对".into());
    }
    println!("已安装 r{installed} · 公开稳定版 {value}");
    if latest <= installed {
        println!("未发现更高的公开构建号，已保留当前程序。");
        return Ok(());
    }
    if matches!(mode, Mode::Check) {
        return Ok(());
    }
    check_previous(manager, &package.revision)?;
    if matches!(mode, Mode::Confirm)
        && !confirm("YES", "升级到此稳定版。运行中的服务会重启，连接会中断。")?
    {
        return Ok(());
    }
    drop(manager.begin(&revision)?);
    Err(Command::new("/bin/bash")
        .arg(script)
        .args([
            "--no-menu",
            "--version",
            value,
            "--upgrade-from",
            &package.revision,
        ])
        .exec()
        .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_build_order_and_stable_tags_only() {
        let tag = "vps-v0.2.0-r000217-2027-01-02-abcd1234";
        assert_eq!(build(tag).expect("release"), 217);
        assert!(build(&format!("preview-{tag}")).is_err());
        assert!(build("vps-v0.2.0-rbad-2027-01-02-abcd1234").is_err());
        assert!(build("vps-aaaaaaaaaaaa").is_err());
    }
}
