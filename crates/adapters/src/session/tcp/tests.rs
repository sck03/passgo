#![allow(clippy::unwrap_used)]
use super::*;
use crate::session::{self, test_support::harness};
use passgo_protocol::wire::Frame;

#[tokio::test]
async fn reliable_accounting_requires_local_writer_completion() {
    use passgo_transport::Carrier;
    for carrier in [Carrier::H2, Carrier::H3] {
        let mut h =
            session::test_support::harness_on(Protocol::Quota, session::Options::tcp(), carrier)
                .await;
        let (_app, io) = tokio::io::duplex(32);
        let mut state = TcpState::new(Box::new(io), &h.link).unwrap();
        let payload = h
            .link
            .bound("BYTES", vec![V::U(0), V::B(Bytes::from_static(b"abc"))]);
        let fin = h.link.bound("FIN", vec![V::U(3)]);
        let owner = h.link.n.budget_owner.clone();
        let size = payload.record().unwrap().len() as u64;
        let overhead = fin.record().unwrap().len() as u64;
        let before = h.link.budget.metrics();
        state
            .send_reliable(payload.clone(), &mut h.link)
            .await
            .unwrap();
        session::send_control(&h.link.stream, &h.link.budget, owner.clone(), &fin)
            .await
            .unwrap();
        assert_eq!(h.remote.recv().await.unwrap().frame.op, "BYTES");
        assert_eq!(h.remote.recv().await.unwrap().frame.op, "FIN");
        let complete = h.link.budget.metrics();
        assert_eq!(
            complete.encoded_data_bytes - before.encoded_data_bytes,
            size
        );
        assert_eq!(complete.control_bytes - before.control_bytes, overhead);

        h.link.stream.finish().await.unwrap();
        assert!(h.link.send(&fin).await.is_err());
        assert!(
            session::send_control(&h.link.stream, &h.link.budget, owner, &fin)
                .await
                .is_err()
        );
        assert!(state.send_reliable(payload, &mut h.link).await.is_err());
        let failed = h.link.budget.metrics();
        assert_eq!(failed.encoded_data_bytes, complete.encoded_data_bytes);
        assert_eq!(failed.control_bytes, complete.control_bytes);
        assert_eq!(failed.pending_jobs, 0);
    }
}

fn bytes(link: &Link, offset: u64, data: Bytes) -> Input {
    Input::Wire(Event {
        frame: link.bound("BYTES", vec![V::U(offset), V::B(data)]),
        native: false,
    })
}

struct ShutdownGate {
    ready: std::sync::atomic::AtomicBool,
    waker: std::sync::Mutex<Option<std::task::Waker>>,
}
struct DelayedShutdown {
    io: tokio::io::DuplexStream,
    gate: std::sync::Arc<ShutdownGate>,
}
impl tokio::io::AsyncRead for DelayedShutdown {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_read(cx, buf)
    }
}
impl tokio::io::AsyncWrite for DelayedShutdown {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        *self.gate.waker.lock().unwrap() = Some(cx.waker().clone());
        if self.gate.ready.load(std::sync::atomic::Ordering::Acquire) {
            std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
        } else {
            std::task::Poll::Pending
        }
    }
}

#[tokio::test]
async fn backpressured_shutdown_keeps_reverse_reads_and_delays_fin_ack() {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol, session::Options::tcp()).await;
        let (mut app, io) = tokio::io::duplex(32);
        let gate = std::sync::Arc::new(ShutdownGate {
            ready: false.into(),
            waker: std::sync::Mutex::new(None),
        });
        let mut state = TcpState::new(
            Box::new(DelayedShutdown {
                io,
                gate: gate.clone(),
            }),
            &h.link,
        )
        .unwrap();
        let fin = Input::Wire(Event {
            frame: h.link.bound("FIN", vec![V::U(0)]),
            native: false,
        });
        tokio::time::timeout(Duration::from_secs(1), state.process(fin, &mut h.link))
            .await
            .expect("FIN processing cannot await the socket shutdown")
            .unwrap();
        assert!(state.rx.fin.is_none());
        app.write_all(b"reverse").await.unwrap();
        let input = tokio::time::timeout(Duration::from_secs(1), state.next(&mut h.link))
            .await
            .expect("reverse reads continue during shutdown")
            .unwrap();
        assert!(matches!(&input, Input::Data(data) if data.as_ref() == b"reverse"));
        state.process(input, &mut h.link).await.unwrap();
        assert_eq!(h.remote.recv().await.unwrap().frame.op, "BYTES");
        assert!(state.rx.fin.is_none());
        assert!(gate.waker.lock().unwrap().is_some());
        gate.ready.store(true, std::sync::atomic::Ordering::Release);
        gate.waker.lock().unwrap().take().unwrap().wake();
        let input = state.next(&mut h.link).await.unwrap();
        assert!(matches!(input, Input::Shutdown));
        state.process(input, &mut h.link).await.unwrap();
        assert_eq!(state.rx.fin, Some(0));
        assert_eq!(h.remote.recv().await.unwrap().frame.op, "FIN_ACK");
    }
}

#[tokio::test]
async fn backpressured_shutdown_deadline_starts_once_and_cannot_be_extended() {
    for protocol in Protocol::ALL {
        let mut h = harness(protocol, session::Options::tcp()).await;
        let (mut app, io) = tokio::io::duplex(32);
        let gate = std::sync::Arc::new(ShutdownGate {
            ready: false.into(),
            waker: std::sync::Mutex::new(None),
        });
        let mut state = TcpState::new(Box::new(DelayedShutdown { io, gate }), &h.link).unwrap();
        state.write_progress = tokio::time::Instant::now() - Duration::from_secs(31);
        let fin = h.link.bound("FIN", vec![V::U(0)]);
        state
            .process(
                Input::Wire(Event {
                    frame: fin.clone(),
                    native: false,
                }),
                &mut h.link,
            )
            .await
            .unwrap();
        tokio::time::pause();
        assert!(
            tokio::time::timeout(Duration::from_secs(10), state.next(&mut h.link))
                .await
                .is_err(),
            "shutdown gets a fresh deadline after an idle write direction"
        );
        tokio::time::resume();
        state
            .process(
                Input::Wire(Event {
                    frame: fin,
                    native: false,
                }),
                &mut h.link,
            )
            .await
            .unwrap();
        app.write_all(b"reverse").await.unwrap();
        let input = state.next(&mut h.link).await.unwrap();
        assert!(matches!(&input, Input::Data(data) if data.as_ref() == b"reverse"));
        state.process(input, &mut h.link).await.unwrap();
        assert_eq!(h.remote.recv().await.unwrap().frame.op, "BYTES");
        tokio::time::pause();
        assert!(
            tokio::time::timeout(Duration::from_secs(19), state.next(&mut h.link))
                .await
                .is_err()
        );
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), state.next(&mut h.link))
                .await
                .expect("repeated FIN and reverse traffic cannot extend shutdown"),
            Err(crate::Error::Protocol(Error::Timeout))
        ));
        assert!(state.rx.fin.is_none());
        tokio::time::resume();
    }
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
