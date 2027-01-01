//! Runtime adapter for the pure coding state. Core retains socket and budget ownership.
use super::{Link, tcp::TcpState};
use crate::{Result, resources::QueueLease};
use bytes::Bytes;
use passgo_protocol::{
    Error, Kind, checked_add,
    mosaic::{Effects, Encoder, Receiver},
    wire::{Frame, Value as V},
};
use std::{sync::atomic::Ordering, time::Instant};

// Prepaid part of the flow reservation. Extra repair storage is borrowed
// on demand, independently of the TCP credit or UDP packet size.
const INCLUDED: usize = 2 * passgo_protocol::WINDOW;
pub struct MosaicState {
    pub receiver: Receiver,
    encoder: Encoder,
    storage: QueueLease,
    pending_udp: Option<(Instant, Instant)>,
}
impl MosaicState {
    pub fn new(link: &Link) -> Self {
        Self {
            receiver: Receiver::new(link.n.kind, link.n.window.max(INCLUDED), Instant::now()),
            encoder: if link.n.kind == Kind::Udp {
                Encoder::udp()
            } else {
                Encoder::default()
            },
            storage: link.budget.queue_budget().storage(),
            pending_udp: None,
        }
    }
    pub(super) fn pending_udp(&self) -> bool {
        self.pending_udp.is_some()
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.receiver
            .deadline()
            .into_iter()
            .chain(
                self.pending_udp
                    .map(|(opened, _)| opened + super::udp::REPAIR_DELAY),
            )
            .min()
    }
    pub(super) async fn flush_udp_codes(&mut self, link: &Link) -> Result<()> {
        let Some((opened, original)) = self.pending_udp else {
            return Ok(());
        };
        if super::udp::repair_now() < opened + super::udp::REPAIR_DELAY {
            return Ok(());
        }
        self.pending_udp = None;
        let eligible = || {
            link.stream.parity_ready()
                && (link.n.queue_ms == 0
                    || original.elapsed() < std::time::Duration::from_millis(link.n.queue_ms))
        };
        for code in self.encoder.flush_udp_codes_if(eligible) {
            if !eligible() {
                break;
            }
            link.parity(&code).await;
        }
        Ok(())
    }
    fn reserve(&mut self, wanted: usize) -> bool {
        let available = INCLUDED + self.storage.bytes();
        if wanted <= available || self.storage.resize(wanted - INCLUDED).is_ok() {
            self.receiver.set_storage(INCLUDED + self.storage.bytes());
            return true;
        }
        // Prefer a new original over history used only by optional coding.
        // Reclaim a fraction at a time to avoid one failed lease per packet.
        let before = self.receiver.retained();
        self.receiver
            .trim_history((wanted - available).max(before / 8));
        let reduced = wanted - (before - self.receiver.retained());
        if reduced <= available || self.storage.resize(reduced - INCLUDED).is_ok() {
            self.receiver.set_storage(INCLUDED + self.storage.bytes());
            return true;
        }
        self.release_unused();
        false
    }
    fn release_unused(&mut self) {
        let retained = self.receiver.retained();
        debug_assert!(retained <= INCLUDED + self.storage.bytes());
        let _ = self.storage.resize(retained.saturating_sub(INCLUDED));
        self.receiver.set_storage(INCLUDED + self.storage.bytes());
    }
    pub fn input(&mut self, frame: &Frame, link: &Link) -> Result<Effects> {
        if frame.op == "MAP" {
            self.receiver.announce(frame.uint(0)?)?;
            return Ok(Effects::default());
        }
        let now = Instant::now();
        if let Some(sample) = link.stream.path_sample() {
            self.receiver.set_rtt(sample.rtt);
        }
        self.receiver.expire(now);
        let wanted = self.receiver.reservation(frame)?;
        if !self.reserve(wanted) {
            link.stream
                .datagram_counters
                .repair_dropped
                .fetch_add(1, Ordering::Relaxed);
            return Ok(Effects::default());
        }
        let effects = self.receiver.input(frame, now)?;
        link.stream
            .datagram_counters
            .repair_peak_bytes
            .fetch_max(self.receiver.retained(), Ordering::Relaxed);
        self.release_unused();
        Ok(effects)
    }
    pub fn reliable(&mut self, offset: u64, bytes: Bytes) -> Result<Effects> {
        let effects = self.receiver.reliable(offset, bytes)?;
        self.release_unused();
        Ok(effects)
    }
    pub fn tick(&mut self, link: &Link) -> Result<(Effects, Vec<Frame>)> {
        let now = Instant::now();
        self.receiver.expire(now);
        if !self.reserve(self.receiver.tick_reservation()) {
            let skipped = self.receiver.discard_repair();
            link.stream
                .datagram_counters
                .repair_dropped
                .fetch_add(skipped as u64, Ordering::Relaxed);
        }
        let effects = self.receiver.repair(now)?;
        let need = self.receiver.needs(now);
        link.stream
            .datagram_counters
            .repair_peak_bytes
            .fetch_max(self.receiver.retained(), Ordering::Relaxed);
        self.release_unused();
        Ok((effects, need))
    }
    pub async fn send(
        &mut self,
        message: u64,
        bytes: Bytes,
        link: &Link,
        at: Instant,
    ) -> Result<()> {
        if link.n.kind == Kind::Udp && link.n.queue_ms != 0 {
            self.encoder.clear();
            self.pending_udp = None;
        }
        let payload = passgo_protocol::mosaic::payload_limit(link.stream.native_limit());
        if payload < 512 {
            return Err(Error::ModeUnavailable.into());
        }
        if let Some(sample) = link.stream.path_sample() {
            self.encoder.observe(sample);
        }
        if link.n.kind == Kind::Tcp {
            link.send(&link.frame("MAP", vec![V::U(checked_add(message, bytes.len())?)]))
                .await?;
        }
        let count = bytes.len().div_ceil(payload).max(1);
        for index in 0..count {
            let start = index * payload;
            let end = (start + payload).min(bytes.len());
            let (base, offset, total) = if link.n.kind == Kind::Tcp {
                (checked_add(message, start)?, 0, end - start)
            } else {
                (message, start, bytes.len())
            };
            let source = self
                .encoder
                .source(base, offset, total, bytes.slice(start..end))?;
            let submitted = if link.n.kind == Kind::Udp {
                link.packet_status(&source, at).await?
            } else {
                link.native(&source).await?;
                true
            };
            if !submitted {
                self.encoder.clear();
                self.pending_udp = None;
                return Ok(());
            }
            let eligible = || {
                link.stream.parity_ready()
                    && (link.n.kind != Kind::Udp
                        || link.n.queue_ms == 0
                        || at.elapsed() < std::time::Duration::from_millis(link.n.queue_ms))
            };
            for code in self.encoder.codes_if(eligible) {
                if !eligible() {
                    break;
                }
                link.parity(&code).await;
            }
        }
        if link.n.kind == Kind::Udp {
            if self.encoder.pending_udp() {
                self.pending_udp
                    .get_or_insert((super::udp::repair_now(), at));
            } else {
                self.pending_udp = None;
            }
        }
        Ok(())
    }
}

impl TcpState {
    pub(super) async fn mosaic_input(
        &mut self,
        frame: Frame,
        native: bool,
        link: &mut Link,
    ) -> Result<()> {
        match frame.op.as_str() {
            "SOURCE" | "CODE" | "MAP" => {
                if native != (frame.op != "MAP") {
                    return Err(Error::Protocol.into());
                }
                let state = self.mosaic.as_mut().ok_or(Error::Protocol)?;
                state.receiver.set_credit(self.rx_limit);
                let effects = state.input(&frame, link)?;
                for (offset, bytes) in effects.data {
                    self.queue_bytes(offset, bytes, link.n.window)?;
                }
            }
            "NEED" if !native => {
                let mut offset = frame.uint(0)?;
                let end = checked_add(
                    offset,
                    usize::try_from(frame.uint(1)?).map_err(|_| Error::Limit)?,
                )?;
                if end > self.tx.next
                    || end - offset > passgo_protocol::DATA_CHUNK as u64
                    || end == offset
                {
                    return Err(Error::Offset.into());
                }
                offset = offset.max(self.tx.base);
                if offset < end {
                    let bytes = self.tx.range(offset, (end - offset) as usize)?;
                    link.send(&link.frame("FILL_BYTES", vec![V::U(offset), V::B(bytes)]))
                        .await?;
                }
            }
            _ => return Err(Error::Protocol.into()),
        }
        self.finish_receive(link).await
    }
    pub(super) async fn mosaic_tick(&mut self, link: &mut Link) -> Result<()> {
        let (effects, need) = self.mosaic.as_mut().ok_or(Error::Protocol)?.tick(link)?;
        for (offset, bytes) in effects.data {
            self.queue_bytes(offset, bytes, link.n.window)?;
        }
        for need in need {
            link.send(&need).await?;
            let stats = &link.stream.datagram_counters;
            stats.needs.fetch_add(1, Ordering::Relaxed);
            stats.need_bytes.fetch_add(need.uint(1)?, Ordering::Relaxed);
        }
        self.finish_receive(link).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn sparse_udp_reused_request_recovers_after_old_history_expires() {
        let mut options = crate::session::Options::udp(true);
        options.repair = true;
        options.require_repair = true;
        let mut h = crate::session::test_support::harness_on(
            passgo_protocol::Protocol::Mosaic,
            options,
            passgo_transport::Carrier::H3,
        )
        .await;
        h.link.budget.set_rate(0);
        h.remote.activate_datagrams();
        let mut state = crate::session::udp::UdpState::new(&h.link);
        let mut receiver = Receiver::new(Kind::Udp, 256 * 1024, Instant::now());
        receiver.set_rtt(std::time::Duration::from_millis(160));
        for index in 0..8 {
            let data = Bytes::from(vec![index as u8; [1, 512, 0][index as usize % 3]]);
            state
                .send(data.clone(), &h.link)
                .await
                .expect("source send");
            let original = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    let event = h.remote.recv().await.expect("native record");
                    assert!(event.native);
                    if event.frame.op == "SOURCE" {
                        break event;
                    }
                    assert_eq!(event.frame.op, "CODE");
                    assert!(
                        receiver
                            .input(&event.frame, Instant::now())
                            .expect("late optional row")
                            .packets
                            .is_empty()
                    );
                }
            })
            .await
            .expect("source timeout");
            assert_eq!(original.frame.uint(0).expect("source ID"), index);
            let lost = matches!(index, 4 | 6);
            let mut delivered = if lost {
                Vec::new()
            } else {
                receiver
                    .input(&original.frame, Instant::now())
                    .expect("original")
                    .packets
            };
            state
                .mosaic_for_test()
                .encoder
                .observe(passgo_protocol::folio::PathSample {
                    sent_packets: 0,
                    lost_packets: 0,
                    rtt: std::time::Duration::from_millis(160),
                    min_rtt: std::time::Duration::from_millis(160),
                    datagram_mtu: 1200,
                });
            tokio::time::sleep_until(state.deadline()).await;
            state.tick(&h.link).await.expect("sparse timer");
            let code = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    let event = h.remote.recv().await.expect("repair record");
                    assert!(event.native && event.frame.op == "CODE");
                    let start = event.frame.uint(0).expect("coding start");
                    let count = event
                        .frame
                        .get(2)
                        .expect("metadata")
                        .a()
                        .expect("array")
                        .len();
                    if start <= index && index - start < count as u64 {
                        break event;
                    }
                    assert!(
                        receiver
                            .input(&event.frame, Instant::now())
                            .expect("late optional row")
                            .packets
                            .is_empty()
                    );
                }
            })
            .await
            .expect("one available row timeout");
            delivered.extend(
                receiver
                    .input(&code.frame, Instant::now())
                    .expect("repair")
                    .packets,
            );
            assert_eq!(delivered, vec![(index, data)], "sparse message {index}");
            assert!(
                receiver
                    .input(&original.frame, Instant::now())
                    .expect("late original")
                    .packets
                    .is_empty()
            );
            assert!(!state.pending());
            let submitted = h.link.stream.datagram_counters.sent.load(Ordering::Relaxed);
            state.tick(&h.link).await.expect("idle tick");
            tokio::time::sleep(std::time::Duration::from_millis(180)).await;
            assert_eq!(
                h.link.stream.datagram_counters.sent.load(Ordering::Relaxed),
                submitted
            );
        }
    }

    #[tokio::test]
    async fn sparse_udp_timer_repairs_one_source_without_replaying_it_or_generating_idle_codes() {
        for data in [
            Bytes::new(),
            Bytes::from_static(b"x"),
            Bytes::from(vec![7; 512]),
        ] {
            let mut options = crate::session::Options::udp(true);
            options.repair = true;
            options.require_repair = true;
            let mut h = crate::session::test_support::harness_on(
                passgo_protocol::Protocol::Mosaic,
                options,
                passgo_transport::Carrier::H3,
            )
            .await;
            // This checks default unlimited pacing. An explicit rate limiter
            // may intentionally suppress optional repair work under contention.
            h.link.budget.set_rate(0);
            h.remote.activate_datagrams();
            let mut state = crate::session::udp::UdpState::new(&h.link);
            let initial_path = h.link.stream.path_sample();
            state
                .send(data.clone(), &h.link)
                .await
                .expect("original send");
            let original = h.remote.recv().await.expect("held original");
            assert!(original.native && original.frame.op == "SOURCE");
            // Drive the repair policy with a healthy sample independently of
            // handshake scheduling on the native loopback transport.
            state
                .mosaic_for_test()
                .encoder
                .observe(passgo_protocol::folio::PathSample {
                    sent_packets: 0,
                    lost_packets: 0,
                    rtt: std::time::Duration::from_millis(1),
                    min_rtt: std::time::Duration::from_millis(1),
                    datagram_mtu: 1200,
                });
            let sent = || h.link.stream.datagram_counters.sent.load(Ordering::Relaxed);
            assert_eq!(sent(), 1, "send the original once");
            assert!(state.pending());
            tokio::time::sleep_until(state.deadline()).await;
            state.tick(&h.link).await.expect("coding timer");
            let submitted = sent();
            assert!(
                submitted > 1,
                "no repair submitted: path={:?}, payload={}, pending={}, parity_ready={}, too_large={}, send_failed={}, unconfirmed={}",
                initial_path.map(|sample| (sample.rtt.as_micros(), sample.min_rtt.as_micros())),
                data.len(),
                state.pending(),
                h.link.stream.parity_ready(),
                h.link
                    .stream
                    .datagram_counters
                    .too_large
                    .load(Ordering::Relaxed),
                h.link
                    .stream
                    .datagram_counters
                    .send_failed
                    .load(Ordering::Relaxed),
                h.link.budget.metrics().optional_send_unconfirmed
            );
            let mut receiver = Receiver::new(Kind::Udp, 4096, Instant::now());
            // One independent row repairs a single source. Additional optional
            // rows may be shed or lost by native UDP under transport pressure.
            let code = tokio::time::timeout(std::time::Duration::from_secs(2), h.remote.recv())
                .await
                .expect("code timeout")
                .expect("code");
            assert!(code.native && code.frame.op == "CODE");
            let delivered = receiver
                .input(&code.frame, Instant::now())
                .expect("repair")
                .packets;
            assert_eq!(delivered, vec![(0, data)]);
            assert!(
                receiver
                    .input(&original.frame, Instant::now())
                    .expect("late original")
                    .packets
                    .is_empty()
            );
            assert!(!state.pending());
            state.tick(&h.link).await.expect("idle tick");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert_eq!(sent(), submitted, "idle ticks must not submit new records");
        }
    }
    #[tokio::test]
    async fn congested_sparse_udp_keeps_the_original_and_submits_no_idle_repair_records() {
        let mut options = crate::session::Options::udp(true);
        options.repair = true;
        options.require_repair = true;
        let mut h = crate::session::test_support::harness_on(
            passgo_protocol::Protocol::Mosaic,
            options,
            passgo_transport::Carrier::H3,
        )
        .await;
        h.link.budget.set_rate(0);
        h.remote.activate_datagrams();
        let mut state = crate::session::udp::UdpState::new(&h.link);
        state
            .send(Bytes::from_static(b"x"), &h.link)
            .await
            .expect("original send");
        let original = h.remote.recv().await.expect("original");
        assert!(original.native && original.frame.op == "SOURCE");
        state
            .mosaic_for_test()
            .encoder
            .observe(passgo_protocol::folio::PathSample {
                sent_packets: 64,
                lost_packets: 0,
                rtt: std::time::Duration::from_millis(100),
                min_rtt: std::time::Duration::from_millis(1),
                datagram_mtu: 1200,
            });
        assert!(state.pending());
        tokio::time::sleep_until(state.deadline()).await;
        state.tick(&h.link).await.expect("congested timer");
        assert!(!state.pending());
        state.tick(&h.link).await.expect("idle tick");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(
            h.link.stream.datagram_counters.sent.load(Ordering::Relaxed),
            1
        );
        let mut receiver = Receiver::new(Kind::Udp, 4096, Instant::now());
        assert_eq!(
            receiver
                .input(&original.frame, Instant::now())
                .expect("original delivery")
                .packets,
            vec![(0, Bytes::from_static(b"x"))]
        );
    }
    #[tokio::test]
    async fn reliable_progress_survives_exhausted_optional_repair_storage() {
        let mut h = crate::session::test_support::harness_on(
            passgo_protocol::Protocol::Mosaic,
            crate::session::Options::tcp(),
            passgo_transport::Carrier::H3,
        )
        .await;
        h.link.n.window = 512 * 1024;
        let pool = crate::resources::Pool::server(&passgo_runtime::config::ServerResources {
            buffer_bytes: 4 * 1024 * 1024,
            ..Default::default()
        });
        let _held = pool
            .acquire_reserved_with("owner".into(), Kind::Tcp, pool.buffer_limit(), || {})
            .await
            .expect("existing admitted storage");
        h.link.budget.bind_resources(pool);
        let mut state = MosaicState::new(&h.link);
        state.receiver.set_credit(512 * 1024);
        for id in 0..9 {
            let frame = h.link.frame(
                "SOURCE",
                vec![
                    V::U(id),
                    V::U(65536 + id * 16000),
                    V::U(0),
                    V::U(16000),
                    V::B(Bytes::from(vec![7; 16000])),
                ],
            );
            state
                .receiver
                .input(&frame, Instant::now())
                .expect("existing out-of-order sources");
        }
        let map = h.link.frame("MAP", vec![V::U(65536 + 9 * 16000)]);
        state
            .input(&map, &h.link)
            .expect("reliable MAP requires no additional allocation");
        assert!(state.receiver.pending());
        let need = state
            .receiver
            .needs(Instant::now() + std::time::Duration::from_secs(1))
            .into_iter()
            .next()
            .expect("TCP hole remains observable");
        assert_eq!(need.op, "NEED");
        assert_eq!(need.uint(0).expect("hole start"), 0);
    }
}
