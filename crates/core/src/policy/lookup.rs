//! Account for resolver jobs separately: an OS lookup can outlive the OPEN
//! which started it. Blocking pool threads are shared with other runtime work.
use super::{Error, QueueBudget, Reject, Result, SocketAddr, Target};
use crate::resources::FLOW_METADATA;
use std::{net::ToSocketAddrs, time::Duration};
use tokio_util::task::AbortOnDropHandle;

pub(super) async fn resolve(budget: &QueueBudget, target: &Target) -> Result<Vec<SocketAddr>> {
    lookup(budget, target, |host, port| {
        // Bound one OS answer, independent of the number of concurrent queries.
        (host, port)
            .to_socket_addrs()
            .map(|addresses| addresses.take(64).collect())
    })
    .await
}

async fn lookup(
    budget: &QueueBudget,
    target: &Target,
    resolve: impl FnOnce(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + 'static,
) -> Result<Vec<SocketAddr>> {
    let lease = budget
        .try_reserve_storage(FLOW_METADATA)
        .map_err(|_| Reject::GlobalLimit)?;
    let host = target.host.clone();
    let port = target.port;
    let job = AbortOnDropHandle::new(tokio::task::spawn_blocking(move || {
        // Dropping the caller aborts a queued job. A running one keeps the
        // lease until the OS returns, even after cancellation or a timeout.
        let _lease = lease;
        resolve(&host, port)
    }));
    tokio::time::timeout(Duration::from_secs(5), job)
        .await
        .map_err(|_| Reject::Dns)?
        .map_err(|_| Error::Cancelled)?
        .map_err(|_| Reject::Dns.into())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{
        config::{EgressConfig, ServerResources},
        policy::Policy,
        resources::Pool,
    };

    #[tokio::test]
    async fn dns_borrows_shared_bytes_and_numeric_targets_skip_the_resolver() {
        let slots = Pool::server(&ServerResources {
            buffer_bytes: 8 << 20,
            ..Default::default()
        });
        let policy = Policy::for_server(
            EgressConfig {
                allow_private: vec!["127.0.0.1/32".parse().unwrap()],
                ..Default::default()
            },
            &slots,
        )
        .unwrap();
        let leases: Vec<_> = (0..48)
            .map(|_| policy.resolves.try_reserve_storage(FLOW_METADATA).unwrap())
            .collect();
        let name = Target::new("localhost", 443).unwrap();
        let result = lookup(&policy.resolves, &name, |_, _| Ok(Vec::new()))
            .await
            .unwrap();
        assert!(result.is_empty());
        assert_eq!(slots.view(None).buffer_used, leases.len() * FLOW_METADATA);
        let other = slots
            .queue(false)
            .try_reserve_storage(slots.buffer_limit() - policy.resolves.used())
            .unwrap();
        assert!(matches!(
            policy.resolve(&name).await,
            Err(Error::Protocol(Reject::GlobalLimit))
        ));
        let local = Target::new("127.0.0.1", 443).unwrap();
        assert_eq!(
            policy.resolve(&local).await.unwrap(),
            [local.socket().unwrap()]
        );
        let denied = Target::new("127.0.0.2", 443).unwrap();
        assert!(matches!(
            policy.resolve(&denied).await,
            Err(Error::Protocol(Reject::Denied))
        ));
        drop((leases, other));
        assert_eq!(slots.view(None).buffer_used, 0);
    }

    #[tokio::test]
    async fn cancelled_open_cannot_release_live_resolver_storage() {
        let budget = Pool::server(&ServerResources::default()).queue(false);
        let worker = budget.clone();
        let (started, wait) = tokio::sync::oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let job = tokio::spawn(async move {
            let target = Target::new("worker.example", 443).unwrap();
            lookup(&worker, &target, move |_, _| {
                started.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(Vec::new())
            })
            .await
        });
        wait.await.unwrap();
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        assert_eq!(budget.used(), FLOW_METADATA);
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while budget.used() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
