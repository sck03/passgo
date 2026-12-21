use passgo_control::{Command, Request, VERSION, ipc};
use std::time::Duration;
#[cfg(test)]
#[path = "health_tests.rs"]
mod tests;

pub(super) async fn monitor(endpoint: &str, continuous: bool) -> super::Result<()> {
    let mut instance = None;
    loop {
        check(endpoint, &mut instance).await?;
        if !continuous {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub(super) async fn check(endpoint: &str, instance: &mut Option<String>) -> super::Result<()> {
    let response = tokio::time::timeout(
        Duration::from_secs(3),
        ipc::request(
            endpoint,
            Request {
                version: VERSION,
                command: Command::Health,
            },
        ),
    )
    .await??;
    let health = response
        .health
        .filter(|_| response.error.is_none())
        .ok_or("missing health response")?;
    if !health.running {
        return Err("core is stopped".into());
    }
    if instance.as_ref().is_some_and(|old| old != &health.instance) {
        return Err("core instance changed".into());
    }
    *instance = Some(health.instance);
    Ok(())
}
#[cfg(target_os = "linux")]
pub(super) async fn check_owned(
    endpoint: &str,
    state: &std::path::Path,
    program: &std::path::Path,
    instance: &mut Option<String>,
) -> super::Result<()> {
    fn identity(
        state: &std::path::Path,
        program: &std::path::Path,
    ) -> super::Result<(u32, u64, u32)> {
        use std::os::unix::fs::MetadataExt;
        let child = crate::openwrt::read(&state.join("child"), 128)?;
        let fields: Vec<_> = child.split_whitespace().collect();
        if fields.len() != 2 {
            return Err("invalid owned child identity".into());
        }
        let pid = fields[0].parse::<u32>()?;
        let birth = fields[1].parse::<u64>()?;
        if pid == 0 || pid > i32::MAX as u32 || birth == 0 {
            return Err("invalid owned child identity".into());
        }
        let root = std::path::PathBuf::from(format!("/proc/{pid}"));
        let stat = crate::openwrt::read(&root.join("stat"), 4096)?;
        let actual = stat
            .rsplit_once(')')
            .ok_or("invalid process stat")?
            .1
            .split_whitespace()
            .nth(19)
            .ok_or("missing process birth")?
            .parse::<u64>()?;
        if actual != birth || std::fs::read_link(root.join("exe"))? != program {
            return Err("owned core process changed".into());
        }
        Ok((pid, birth, std::fs::metadata(root)?.uid()))
    }
    let before = identity(state, program)?;
    let response = ipc::request_peer(
        endpoint,
        Request {
            version: VERSION,
            command: Command::Health,
        },
        before.2,
        before.0,
    )
    .await?;
    if before != identity(state, program)? {
        return Err("owned core process changed".into());
    }
    let health = response
        .health
        .filter(|_| response.error.is_none())
        .ok_or("missing health response")?;
    if !health.running || instance.as_ref().is_some_and(|old| old != &health.instance) {
        return Err("core is stopped or its instance changed".into());
    }
    *instance = Some(health.instance);
    Ok(())
}
#[cfg(not(target_os = "linux"))]
pub(super) async fn check_owned(
    endpoint: &str,
    _state: &std::path::Path,
    _program: &std::path::Path,
    instance: &mut Option<String>,
) -> super::Result<()> {
    check(endpoint, instance).await
}
