#![allow(clippy::unwrap_used)]
use super::*;
use crate::session::{self, test_support::harness};
use passgo_protocol::wire::Frame;
fn bytes(link: &Link, offset: u64, data: Bytes) -> Input {
    Input::Wire(Event {
        frame: link.bound("BYTES", vec![V::U(offset), V::B(data)]),
        native: false,
    })
}

#[tokio::test]
async fn peer_repair_symbols_can_exceed_the_local_transmit_mtu_without_false_acknowledgement() {
    let mut h = session::test_support::harness_on(
        Protocol::Folio,
        session::Options::tcp(),
        passgo_transport::Carrier::H3,
    )
    .await;
    h.link.n.repair = true;
    let size = h.link.stream.native_limit() + 32;
    assert!(size < 4096);
    let (_app, io) = tokio::io::duplex(1);
    let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
    state
        .process(
            Input::Wire(Event {
                native: true,
                frame: h.link.frame(
                    "SYMBOL",
                    vec![
                        V::U(0),
                        V::U(0),
                        V::U(0),
                        V::U(size as u64),
                        V::B(Bytes::from(vec![7; size])),
                    ],
                ),
            }),
            &mut h.link,
        )
        .await
        .unwrap();
    state
        .process(
            Input::Wire(Event {
                native: false,
                frame: h.link.frame(
                    "SEAL",
                    vec![
                        V::U(0),
                        V::U(0),
                        V::A(vec![V::U(size as u64)]),
                        V::from("tcp"),
                    ],
                ),
            }),
            &mut h.link,
        )
        .await
        .unwrap();
    assert_eq!(state.pending.len(), size);
    assert_eq!(state.rx.written, 0);
    assert_eq!(h.remote.recv().await.unwrap().frame.op, "DONE");
}

#[tokio::test]
async fn opposing_full_windows_drain_wire_credit_without_acknowledging_unwritten_bytes() {
    use passgo_transport::Carrier;
    // Both sides fill their byte window before either application reads. The
    // encoded records exceed HTTP stream credit even though the payload fits.
    async fn fill(link: &mut Link) {
        let (_app, io) = tokio::io::duplex(1);
        let mut state = TcpState::new(Box::new(io), link).unwrap();
        let chunk = Bytes::from(vec![1; 64]);
        for _ in 0..WINDOW / chunk.len() {
            state
                .process(Input::Data(chunk.clone()), link)
                .await
                .unwrap();
        }
        while state.pending.len() < WINDOW {
            let event = link.stream.recv().await.unwrap();
            state.process(Input::Wire(event), link).await.unwrap();
        }
        assert_eq!(state.rx.written, 0);
        assert_eq!(state.committed_upload(&link.n), 0);
        assert!(!state.commit_pending);
        assert_eq!(state.pending.len(), WINDOW);
        assert!(state.pending.iter().all(|&byte| byte == 2));
    }
    for (protocol, carrier) in Protocol::ALL
        .into_iter()
        .flat_map(|p| [(p, Carrier::H2), (p, Carrier::H3)])
    {
        let mut h =
            session::test_support::harness_on(protocol, session::Options::tcp(), carrier).await;
        h.link.n.window = WINDOW;
        h.link.n.rx_grant = WINDOW as u64;
        h.link.n.tx_grant = WINDOW as u64;
        let epoch = h.link.n.epoch;
        tokio::time::timeout(Duration::from_secs(5), async {
            let peer = async {
                let chunk = Bytes::from(vec![2; 64]);
                for offset in (0..WINDOW).step_by(chunk.len()) {
                    let mut fields = vec![V::U(offset as u64), V::B(chunk.clone())];
                    if protocol == Protocol::Anchor {
                        fields.insert(0, V::U(epoch));
                    }
                    h.remote
                        .send(&Frame::new(protocol, "BYTES", fields))
                        .await
                        .unwrap();
                }
                for _ in 0..WINDOW / chunk.len() {
                    assert_eq!(h.remote.recv().await.unwrap().frame.op, "BYTES");
                }
            };
            tokio::join!(fill(&mut h.link), peer);
        })
        .await
        .expect("opposite senders cannot wait for each other's HTTP credit");
    }
}
#[tokio::test]
async fn reverse_records_validate_binding_and_never_commit_a_queued_replay() {
    let mut h = harness(Protocol::Anchor, session::Options::tcp()).await;
    let (_app, io) = tokio::io::duplex(1);
    let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
    let frame = h
        .link
        .bound("BYTES", vec![V::U(0), V::B(Bytes::from_static(b"abc"))]);
    let mut stale = frame.clone();
    stale.fields[0] = V::U(h.link.n.epoch + 1);
    assert!(matches!(
        state.receive_reliable(&stale, &h.link.n),
        Err(crate::Error::Protocol(Error::StaleEpoch))
    ));
    let wrong = Frame::new(Protocol::Quota, "GRANT", vec![V::U(4096)]);
    assert!(matches!(
        state.receive_reliable(&wrong, &h.link.n),
        Err(crate::Error::Protocol(Error::Protocol))
    ));
    for _ in 0..2 {
        state.receive_reliable(&frame, &h.link.n).unwrap();
    }
    assert_eq!(state.pending.len(), 3);
    assert!(state.commit_pending);
    let ahead = h.link.bound("FIN", vec![V::U(4)]);
    assert!(matches!(
        state.receive_reliable(&ahead, &h.link.n),
        Err(crate::Error::Protocol(Error::Offset))
    ));
    let fin = h.link.bound("FIN", vec![V::U(3)]);
    state.receive_reliable(&fin, &h.link.n).unwrap();
    state.process(Input::Commit, &mut h.link).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), h.remote.recv())
        .await
        .unwrap()
        .unwrap()
        .frame;
    assert_eq!(reply.op, "COMMIT");
    assert_eq!(reply.uint(1).unwrap(), 0);
    assert!(!reply.fields[2].boolean().unwrap());
    assert!(state.rx.fin.is_none());
}

#[tokio::test]
async fn stalled_peer_feedback_expires_without_pending_socket_writes_and_duplicates_do_not_extend_it()
 {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol, session::Options::tcp()).await;
        let (_, io) = tokio::io::duplex(16);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        state
            .process(Input::Data(Bytes::from_static(b"sent")), &mut h.link)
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
                    &mut h.link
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
            .process(Input::Data(Bytes::from_static(b"sent")), &mut h.link)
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
                &mut h.link,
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
                    &mut h.link,
                )
                .await
                .unwrap();
        }
        assert!(state.pending.capacity() <= h.link.n.window);
        assert_eq!(state.rx.written, 0);
        assert!(matches!(
            state
                .process(bytes(&h.link, 4096, Bytes::from_static(b"x")), &mut h.link)
                .await,
            Err(crate::Error::Protocol(Error::Limit))
        ));
        let input = state.next(&mut h.link).await.unwrap();
        assert!(matches!(input, Input::Written(8)));
        state.process(input, &mut h.link).await.unwrap();
        state.process(Input::Commit, &mut h.link).await.unwrap();
        let commit = h.remote.recv().await.unwrap().frame;
        let cursor = match protocol {
            Protocol::Anchor => commit.uint(1).unwrap(),
            Protocol::Quota => commit.uint(0).unwrap() - h.link.n.window as u64,
            Protocol::Folio | Protocol::Weave | Protocol::Mosaic => commit.uint(0).unwrap(),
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
                    &mut h.link,
                )
                .await
                .unwrap();
            let input = state.next(&mut h.link).await.unwrap();
            state.process(input, &mut h.link).await.unwrap();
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
            .process(
                bytes(&h.link, 0, Bytes::from_static(b"blocked")),
                &mut h.link,
            )
            .await
            .unwrap();
        let input = state.next(&mut h.link).await.unwrap();
        state.process(input, &mut h.link).await.unwrap();
        app.write_all(b"x").await.unwrap();
        state.write_progress = tokio::time::Instant::now() - Duration::from_secs(31);
        assert!(matches!(
            state.next(&mut h.link).await,
            Err(crate::Error::Protocol(Error::Timeout))
        ));
        assert_eq!(state.rx.written, 1);
    }
}
