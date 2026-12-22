#![allow(clippy::unwrap_used)]
use super::*;
use crate::session::{self, test_support::harness};
fn bytes(link: &Link, offset: u64, data: Bytes) -> Input {
    Input::Wire(Event {
        frame: link.bound("BYTES", vec![V::U(offset), V::B(data)]),
        native: false,
    })
}
#[tokio::test]
async fn stalled_peer_feedback_expires_without_pending_socket_writes_and_duplicates_do_not_extend_it()
 {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol, session::Options::tcp()).await;
        let (_, io) = tokio::io::duplex(16);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        state
            .process(Input::Data(Bytes::from_static(b"sent")), &h.link)
            .await
            .unwrap();
        assert_eq!(h.remote.recv().await.unwrap().frame.op, "BYTES");
        assert!(state.pending.is_empty());
        state.feedback_progress = tokio::time::Instant::now() - Duration::from_secs(31);
        let duplicate = if protocol == Protocol::Quota {
            h.link.bound("GRANT", vec![V::U(h.link.n.window as u64)])
        } else {
            h.link.bound(
                "COMMIT",
                if protocol == Protocol::Anchor {
                    vec![V::U(0), V::Bool(false)]
                } else {
                    vec![V::U(0)]
                },
            )
        };
        assert!(matches!(
            state
                .process(
                    Input::Wire(Event {
                        frame: duplicate,
                        native: false
                    }),
                    &h.link
                )
                .await,
            Err(crate::Error::Transport(passgo_transport::Error::Timeout))
        ));
        assert!(matches!(
            state.next(&mut h.link).await,
            Err(crate::Error::Transport(passgo_transport::Error::Timeout))
        ));
    }
}
#[tokio::test]
async fn actual_peer_write_progress_can_refresh_an_expired_feedback_clock() {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol, session::Options::tcp()).await;
        let (_, io) = tokio::io::duplex(16);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        state
            .process(Input::Data(Bytes::from_static(b"sent")), &h.link)
            .await
            .unwrap();
        h.remote.recv().await.unwrap();
        state.feedback_progress = tokio::time::Instant::now() - Duration::from_secs(31);
        let frame = if protocol == Protocol::Quota {
            h.link
                .bound("GRANT", vec![V::U(h.link.n.window as u64 + 4)])
        } else {
            h.link.bound(
                "COMMIT",
                if protocol == Protocol::Anchor {
                    vec![V::U(4), V::Bool(false)]
                } else {
                    vec![V::U(4)]
                },
            )
        };
        state
            .process(
                Input::Wire(Event {
                    frame,
                    native: false,
                }),
                &h.link,
            )
            .await
            .unwrap();
        assert!(!state.awaiting_feedback(&h.link));
    }
}

#[tokio::test]
async fn tiny_frames_bound_storage_and_acknowledge_only_short_writes() {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol, session::Options::tcp()).await;
        let (mut app, io) = tokio::io::duplex(8);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        for i in 0..4096 {
            state
                .process(
                    bytes(&h.link, i, Bytes::copy_from_slice(&[(i % 251) as u8])),
                    &h.link,
                )
                .await
                .unwrap();
        }
        assert!(state.pending.capacity() <= h.link.n.window);
        assert_eq!(state.rx.written, 0);
        assert!(matches!(
            state
                .process(bytes(&h.link, 4096, Bytes::from_static(b"x")), &h.link)
                .await,
            Err(crate::Error::Protocol(Error::Limit))
        ));
        let input = state.next(&mut h.link).await.unwrap();
        assert!(matches!(input, Input::Written(8)));
        state.process(input, &h.link).await.unwrap();
        state.process(Input::Commit, &h.link).await.unwrap();
        let commit = h.remote.recv().await.unwrap().frame;
        let cursor = match protocol {
            Protocol::Anchor => commit.uint(1).unwrap(),
            Protocol::Quota => commit.uint(0).unwrap() - h.link.n.window as u64,
            Protocol::Folio => commit.uint(0).unwrap(),
        };
        assert_eq!(cursor, 8);
        assert_eq!(state.pending.len(), 4088);
        let mut received = [0; 8];
        app.read_exact(&mut received).await.unwrap();
        assert_eq!(received, [0, 1, 2, 3, 4, 5, 6, 7]);
        if protocol == Protocol::Anchor {
            h.link.n.epoch += 1;
            state.resume(0, None, &h.link).await.unwrap();
            assert!(state.pending.is_empty());
            assert_eq!(state.rx.written, 8);
            state
                .process(
                    bytes(&h.link, 0, Bytes::from_static(&[0, 1, 2, 3, 4, 5, 6, 7, 8])),
                    &h.link,
                )
                .await
                .unwrap();
            let input = state.next(&mut h.link).await.unwrap();
            state.process(input, &h.link).await.unwrap();
            assert_eq!(state.rx.written, 9);
            assert_eq!(app.read_u8().await.unwrap(), 8);
        }
    }
}

#[tokio::test]
async fn stalled_write_deadline_precedes_other_ready_work() {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol, session::Options::tcp()).await;
        let (mut app, io) = tokio::io::duplex(1);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        state
            .process(bytes(&h.link, 0, Bytes::from_static(b"blocked")), &h.link)
            .await
            .unwrap();
        let input = state.next(&mut h.link).await.unwrap();
        state.process(input, &h.link).await.unwrap();
        app.write_all(b"x").await.unwrap();
        state.write_progress = tokio::time::Instant::now() - Duration::from_secs(31);
        assert!(matches!(
            state.next(&mut h.link).await,
            Err(crate::Error::Protocol(Error::Timeout))
        ));
        assert_eq!(state.rx.written, 1);
    }
}
