//! A terminal UDP close is independent of transport recovery and discards late payloads.
use crate::{Result, session::Link};
use passgo_protocol::wire::Value;
use std::time::Duration;

pub(crate) async fn finish(link: &mut Link) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), async {
        link.send(&link.bound("CLOSE", vec![Value::from("NORMAL")]))
            .await?;
        respond_inner(link).await
    })
    .await
    .map_err(|_| passgo_transport::Error::Timeout)?
}
pub(crate) async fn respond(link: &mut Link) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(3), respond_inner(link))
        .await
        .map_err(|_| passgo_transport::Error::Timeout)?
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
