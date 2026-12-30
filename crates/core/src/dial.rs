//! Bounded socket scheduling. Callers own authorization, TLS and address policy.
//! Dropping the future drops every losing attempt.
use crate::{Error, Result};
use futures_util::{StreamExt, stream::FuturesUnordered};
use passgo_protocol::Error as Reject;
use std::{collections::VecDeque, future::Future, net::SocketAddr, time::Duration};
use tokio::time::Instant;

// Leave room for the OPEN reply within the client's eight-second wait.
pub(crate) const OPEN_TIMEOUT: Duration = Duration::from_secs(6);
/// Includes candidate selection, TLS/HTTP preparation and the one target OPEN.
#[cfg(any(feature = "client", test))]
pub(crate) const FLOW_OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const STAGGER: Duration = Duration::from_millis(250);

/// Policy, identity and admission decisions apply across addresses, carriers
/// and nodes, including when HTTP reports a protocol rejection before OPEN.
pub(crate) fn terminal_rejection(error: &Error) -> Option<Reject> {
    use passgo_transport::Error as Transport;
    match error {
        Error::Transport(Transport::Tls | Transport::Auth) => Some(Reject::Auth),
        Error::Protocol(reason) | Error::Transport(Transport::Wire(reason)) => match reason {
            Reject::Denied
            | Reject::Auth
            | Reject::DeviceLimit
            | Reject::GlobalLimit
            | Reject::QueueLimit
            | Reject::QueueTimeout => Some(*reason),
            _ => None,
        },
        _ => None,
    }
}

fn interleave(addresses: Vec<SocketAddr>) -> VecDeque<SocketAddr> {
    let mut result = VecDeque::new();
    let mut unique = Vec::new();
    for address in addresses.into_iter().take(256) {
        if !unique.contains(&address) {
            unique.push(address);
        }
    }
    let first_v6 = unique.first().is_some_and(SocketAddr::is_ipv6);
    let (mut first, mut second): (VecDeque<_>, VecDeque<_>) =
        unique.into_iter().partition(|a| a.is_ipv6() == first_v6);
    while !first.is_empty() || !second.is_empty() {
        if let Some(a) = first.pop_front() {
            result.push_back(a);
        }
        if let Some(a) = second.pop_front() {
            result.push_back(a);
        }
    }
    result
}

pub(crate) async fn connect<T, F, Fut>(
    addresses: Vec<SocketAddr>,
    deadline: Instant,
    parallel: usize,
    connect: F,
) -> Result<T>
where
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut addresses = interleave(addresses);
    let mut attempts = FuturesUnordered::new();
    let mut launch = Instant::now();
    let mut last = Error::Protocol(Reject::Dial);
    loop {
        if Instant::now() >= deadline {
            return Err(Reject::Timeout.into());
        }
        if attempts.is_empty()
            || (attempts.len() < parallel.clamp(1, 2) && Instant::now() >= launch)
        {
            if let Some(address) = addresses.pop_front() {
                attempts.push(connect(address));
                launch = Instant::now() + STAGGER;
            } else if attempts.is_empty() {
                return Err(last);
            }
        }
        tokio::select! { biased;
            _ = tokio::time::sleep_until(deadline) => return Err(Reject::Timeout.into()),
            result = attempts.next(), if !attempts.is_empty() => match result {
                Some(Ok(socket)) => return Ok(socket),
                Some(Err(e)) if terminal_rejection(&e).is_some() => return Err(e),
                Some(Err(e)) => { last = e; launch = Instant::now(); },
                None => {},
            },
            _ = tokio::time::sleep_until(launch), if !addresses.is_empty() && attempts.len() < parallel.clamp(1, 2) => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Active(Arc<AtomicUsize>);
    impl Drop for Active {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn blackholed_first_family_does_not_hide_the_other_and_losers_cancel() {
        let addresses = vec![
            "127.0.0.1:1".parse().expect("fixture address"),
            "127.0.0.2:1".parse().expect("fixture address"),
            "[::1]:1".parse().expect("fixture address"),
        ];
        let active = Arc::new(AtomicUsize::new(0));
        let start = Instant::now();
        let result = connect(addresses, start + OPEN_TIMEOUT, 2, |a| {
            let active = active.clone();
            async move {
                active.fetch_add(1, Ordering::SeqCst);
                let _guard = Active(active);
                if a.is_ipv6() {
                    Ok(a)
                } else {
                    std::future::pending().await
                }
            }
        })
        .await
        .expect("working second family");
        assert!(result.is_ipv6());
        assert_eq!(start.elapsed(), STAGGER);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn total_deadline_and_denial_are_terminal() {
        let addresses = (1..=64)
            .map(|last| SocketAddr::from(([127, 0, 0, last], 1)))
            .collect::<Vec<_>>();
        let start = Instant::now();
        let result: Result<()> = connect(addresses.clone(), start + OPEN_TIMEOUT, 2, |_| {
            std::future::pending()
        })
        .await;
        assert!(matches!(result, Err(Error::Protocol(Reject::Timeout))));
        assert_eq!(start.elapsed(), OPEN_TIMEOUT);
        let calls = AtomicUsize::new(0);
        let result: Result<()> = connect(addresses, Instant::now() + OPEN_TIMEOUT, 2, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(Reject::Denied.into()) }
        })
        .await;
        assert!(matches!(result, Err(Error::Protocol(Reject::Denied))));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        use passgo_transport::Error as Transport;
        for (reason, expected) in [
            (Error::Transport(Transport::Tls), Reject::Auth),
            (Error::Transport(Transport::Auth), Reject::Auth),
            (Error::Protocol(Reject::Auth), Reject::Auth),
            (Transport::Wire(Reject::Auth).into(), Reject::Auth),
            (Transport::Wire(Reject::Denied).into(), Reject::Denied),
            (
                Transport::Wire(Reject::QueueLimit).into(),
                Reject::QueueLimit,
            ),
        ] {
            let calls = AtomicUsize::new(0);
            let denied = std::cell::RefCell::new(Some(reason));
            let result: Result<()> = connect(
                vec![
                    "127.0.0.1:1".parse().expect("address"),
                    "[::1]:1".parse().expect("address"),
                ],
                Instant::now() + OPEN_TIMEOUT,
                2,
                |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let error = denied
                        .borrow_mut()
                        .take()
                        .expect("identity failure is terminal");
                    async move { Err(error) }
                },
            )
            .await;
            assert_eq!(
                terminal_rejection(&result.expect_err("terminal")),
                Some(expected)
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }
    #[tokio::test(start_paused = true)]
    async fn many_candidates_share_one_deadline_and_at_most_two_sockets() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let addresses = (1..=64)
            .map(|last| SocketAddr::from(([127, 0, 0, last], 1)))
            .collect();
        let started = Instant::now();
        let result: Result<()> = connect(addresses, started + OPEN_TIMEOUT, 64, |_| {
            let active = active.clone();
            let peak = peak.clone();
            async move {
                peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                let _guard = Active(active);
                tokio::time::sleep(Duration::from_secs(3)).await;
                Err(Reject::Dial.into())
            }
        })
        .await;
        assert!(matches!(result, Err(Error::Protocol(Reject::Timeout))));
        assert_eq!(started.elapsed(), OPEN_TIMEOUT);
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }
}
