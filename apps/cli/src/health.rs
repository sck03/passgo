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
