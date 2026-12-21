//! Critical-task supervision and bounded startup material, independent of UI.
use crate::{Error, Result};
use std::path::Path;
use tokio::{io::AsyncReadExt, task::JoinSet};

pub(super) async fn read_tls(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.is_empty() || bytes.len() > limit {
        return Err(Error::Config("TLS material size invalid"));
    }
    Ok(bytes)
}

pub(super) async fn failure(tasks: &mut JoinSet<Result<()>>) -> Result<()> {
    match tasks.join_next().await {
        Some(Ok(Err(error))) => Err(error),
        Some(Err(_)) => Err(Error::Config("server task interrupted")),
        _ => Err(Error::Config("server task exited unexpectedly")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn critical_exit_and_failure_are_reported_without_waiting_for_other_tasks() {
        for failed in [false, true] {
            let mut tasks = JoinSet::new();
            tasks.spawn(std::future::pending::<Result<()>>());
            tasks.spawn(async move {
                if failed {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            });
            assert!(
                tokio::time::timeout(std::time::Duration::from_secs(1), failure(&mut tasks))
                    .await
                    .expect("prompt failure")
                    .is_err()
            );
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        }
    }
}
