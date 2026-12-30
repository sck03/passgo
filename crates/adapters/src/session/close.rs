//! Terminal RESET/HTTP draining is independent of recovery and discards late payloads.
//! Normal CLOSE is used only by UDP; TCP retains its ordered FIN acknowledgement.
use crate::{Result, session::Link};
use passgo_protocol::wire::Value;
use std::time::Duration;

pub async fn finish(link: &mut Link) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        link.send(&link.bound("CLOSE", vec![Value::from("NORMAL")]))
            .await?;
        respond_inner(link).await
    })
    .await
    .map_err(|_| passgo_transport::Error::Timeout)?
}
pub async fn respond(link: &mut Link) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), respond_inner(link))
        .await
        .map_err(|_| passgo_transport::Error::Timeout)?
}
pub async fn reject(link: &mut Link, reason: passgo_protocol::Error) -> Result<()> {
    reject_observed(link, reason).await.result
}

/// A local submission is not proof of delivery. Record how far the terminal
/// exchange got without replacing the original socket/protocol failure.
pub struct ResetReport {
    pub submitted: Option<Duration>,
    pub elapsed: Duration,
    pub result: Result<()>,
}
pub(crate) async fn reject_observed(
    link: &mut Link,
    reason: passgo_protocol::Error,
) -> ResetReport {
    let started = tokio::time::Instant::now();
    let mut submitted = None;
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        link.send(&link.bound("RESET", vec![Value::T(reason.to_string())]))
            .await?;
        submitted = Some(started.elapsed());
        respond_inner(link).await
    })
    .await
    .unwrap_or_else(|_| Err(passgo_transport::Error::Timeout.into()));
    ResetReport {
        submitted,
        elapsed: started.elapsed(),
        result,
    }
}
async fn respond_inner(link: &mut Link) -> Result<()> {
    link.stream.finish().await?;
    loop {
        match link.stream.recv().await {
            Ok(_) => {}
            Err(passgo_transport::Error::Eof) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::session::{Options, test_support::harness};
    use passgo_protocol::Protocol;
    #[tokio::test]
    async fn a_terminal_reset_precedes_eof_on_each_protocol_and_carrier() {
        for carrier in [passgo_transport::Carrier::H2, passgo_transport::Carrier::H3] {
            for (protocol, options) in Protocol::ALL.into_iter().flat_map(|protocol| {
                [Options::tcp(), Options::udp(false)]
                    .into_iter()
                    .map(move |options| (protocol, options))
            }) {
                let mut h =
                    crate::session::test_support::harness_on(protocol, options, carrier).await;
                let closing = reject(&mut h.link, passgo_protocol::Error::Dial);
                tokio::pin!(closing);
                tokio::select! {
                    result = &mut closing => panic!("reset ended before the peer received it: {result:?}"),
                    event = h.remote.recv() => assert_eq!(event.unwrap().frame.op, "RESET"),
                }
                h.remote.finish().await.unwrap();
                closing.await.unwrap();
            }
        }
    }
    #[tokio::test]
    async fn submitted_reset_does_not_imply_peer_eof() {
        let mut h = crate::session::test_support::harness_on(
            Protocol::Quota,
            Options::tcp(),
            passgo_transport::Carrier::H3,
        )
        .await;
        let closing = reject_observed(&mut h.link, passgo_protocol::Error::Dial);
        tokio::pin!(closing);
        tokio::select! {
            _ = &mut closing => panic!("reset returned before the remote received it"),
            event = h.remote.recv() => assert_eq!(event.unwrap().frame.op, "RESET"),
        }
        let report = closing.await;
        assert!(
            report
                .submitted
                .is_some_and(|delay| delay <= report.elapsed)
        );
        assert!(report.elapsed >= Duration::from_secs(3));
        assert!(matches!(
            report.result,
            Err(crate::Error::Transport(passgo_transport::Error::Timeout))
        ));
    }
    #[tokio::test]
    async fn closing_waits_for_peer_eof_and_bounds_an_unresponsive_peer() {
        for protocol in Protocol::ALL {
            let mut h = harness(protocol, Options::udp(false)).await;
            let closing = finish(&mut h.link);
            tokio::pin!(closing);
            tokio::select! {
                result = &mut closing => panic!("close completed before peer consumed CLOSE: {result:?}"),
                event = h.remote.recv() => assert_eq!(event.unwrap().frame.op, "CLOSE"),
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(20), &mut closing)
                    .await
                    .is_err()
            );
            h.remote.finish().await.unwrap();
            closing.await.unwrap();
        }
        let mut h = harness(Protocol::Anchor, Options::udp(false)).await;
        assert!(matches!(
            finish(&mut h.link).await,
            Err(crate::Error::Transport(passgo_transport::Error::Timeout))
        ));
    }
}
