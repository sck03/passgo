//! Runtime adapter for the pure coding state. Core retains socket and budget ownership.
use super::{
    Link,
    tcp::TcpState,
    udp::{self, repair_now},
};
use crate::{
    Result,
    resources::{QueueBudget, QueueLease},
};
use bytes::Bytes;
use passgo_protocol::{
    Error, Kind, checked_add,
    mosaic::{Effects, Encoder, Receiver},
    wire::{Frame, Value as V},
};
use std::{
    collections::VecDeque,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

// Prepaid part of the flow reservation. Extra repair storage is borrowed
// on demand, independently of the TCP credit or UDP packet size.
const INCLUDED: usize = 2 * passgo_protocol::WINDOW;

struct DelayedCode {
    frame: Frame,
    due: Instant,
    expires: Instant,
    _storage: QueueLease,
}
impl DelayedCode {
    fn storage(frame: &Frame) -> usize {
        fn heap(value: &V) -> usize {
            match value {
                V::A(values) => values
                    .capacity()
                    .saturating_mul(std::mem::size_of::<V>())
                    .saturating_add(values.iter().map(heap).sum()),
                V::B(bytes) => bytes.len().saturating_add(std::mem::size_of::<Bytes>()),
                V::T(text) => text.capacity(),
                _ => 0,
            }
        }
        // Include deque growth and every generated metadata allocation, even
        // when an empty business message produces a zero-byte coding row.
        (4 * std::mem::size_of::<Self>())
            .saturating_add(frame.fields.capacity() * std::mem::size_of::<V>())
            .saturating_add(frame.fields.iter().map(heap).sum())
    }
}

fn may_send(link: &Link, original: Instant) -> bool {
    let remaining = (link.n.kind == Kind::Udp).then(|| {
        if link.n.queue_ms == 0 {
            udp::MAX_LATE
        } else {
            Duration::from_millis(link.n.queue_ms)
                .saturating_sub(repair_now().saturating_duration_since(original))
                .min(udp::MAX_LATE)
        }
    });
    link.stream.parity_ready(remaining)
}

struct UdpInterval {
    due: Instant,
    original: Instant,
}

pub struct MosaicState {
    pub receiver: Receiver,
    encoder: Encoder,
    storage: QueueLease,
    udp_interval: Option<UdpInterval>,
    code_budget: QueueBudget,
    delayed_codes: VecDeque<DelayedCode>,
    code_gap: Duration,
}
impl MosaicState {
    pub fn new(link: &Link) -> Self {
        let code_budget = link.budget.queue_budget();
        Self {
            receiver: Receiver::new(link.n.kind, link.n.window.max(INCLUDED), Instant::now()),
            encoder: if link.n.kind == Kind::Udp {
                Encoder::udp()
            } else {
                Encoder::default()
            },
            storage: code_budget.storage(),
            code_budget,
            udp_interval: None,
            delayed_codes: VecDeque::new(),
            code_gap: udp::REPAIR_DELAY,
        }
    }
    pub(super) fn pending_udp(&self) -> bool {
        self.udp_interval.is_some() || !self.delayed_codes.is_empty()
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.receiver
            .deadline()
            .into_iter()
            .chain(self.udp_interval.as_ref().map(|interval| interval.due))
            .chain(self.delayed_codes.front().map(|code| code.due))
            .min()
    }
    async fn send_codes(&mut self, codes: Vec<Frame>, link: &Link, original: Instant) {
        let limit = repair_now() + udp::MAX_LATE;
        let expires = if link.n.queue_ms == 0 {
            limit
        } else {
            limit.min(original + Duration::from_millis(link.n.queue_ms))
        };
        for (row, frame) in codes.into_iter().enumerate() {
            if !may_send(link, original) {
                break;
            }
            if link.n.kind != Kind::Udp {
                link.parity(&frame).await;
            } else if row == 0 {
                if !udp::send_repair(&frame, expires, link).await {
                    link.budget.optional_unconfirmed();
                }
            } else {
                // Space the second row from the actual submission of the first.
                // Never sleep on the original data path or create a task per row.
                let due = repair_now() + self.code_gap;
                let due = self
                    .delayed_codes
                    .back()
                    .map_or(due, |old| due.max(old.due));
                if due >= expires {
                    link.budget.optional_unconfirmed();
                    continue;
                }
                let Ok(storage) = self.code_budget.try_reserve(DelayedCode::storage(&frame)) else {
                    link.budget.optional_unconfirmed();
                    continue;
                };
                self.delayed_codes.push_back(DelayedCode {
                    frame,
                    due,
                    expires,
                    _storage: storage,
                });
            }
        }
    }
    pub(super) async fn flush_udp_codes(&mut self, link: &Link) {
        let now = repair_now();
        // Deadlines are ordered and always precede expiry. Do not scan every
        // live row on each tick. At most one optional send waits on transport.
        while let Some(code) = self.delayed_codes.pop_front_if(|code| code.due <= now) {
            if now >= code.expires || !self.encoder.parity_allowed() {
                link.budget.optional_unconfirmed();
                continue;
            }
            if !udp::send_repair(&code.frame, code.expires, link).await {
                link.budget.optional_unconfirmed();
            }
            break;
        }
        if self.delayed_codes.len() < self.delayed_codes.capacity() / 4 {
            self.delayed_codes.shrink_to_fit();
        }
        self.finish_udp_interval(link).await;
    }
    async fn finish_udp_interval(&mut self, link: &Link) {
        if let Some(interval) = self
            .udp_interval
            .take_if(|interval| repair_now() >= interval.due)
        {
            let codes = self
                .encoder
                .flush_udp_codes_if(|| may_send(link, interval.original));
            if !codes.is_empty() {
                self.send_codes(codes, link, interval.original).await;
            }
        }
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
        let now = Instant::now();
        // A TCP MAP carries the range of the whole batch. One RTT sample there
        // avoids querying the QUIC connection lock for every source and row.
        if (frame.op == "MAP" || link.n.kind == Kind::Udp)
            && let Some(sample) = link.stream.path_sample()
        {
            self.receiver.set_rtt(sample.rtt);
        }
        if frame.op == "MAP" {
            self.receiver.announce(frame.uint(0)?, now)?;
            return Ok(Effects::default());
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
        self.send_on_path(message, bytes, link, at, link.stream.path_sample())
            .await
    }
    async fn send_on_path(
        &mut self,
        message: u64,
        bytes: Bytes,
        link: &Link,
        at: Instant,
        path: Option<passgo_protocol::folio::PathSample>,
    ) -> Result<()> {
        if link.n.kind == Kind::Udp {
            if link.n.queue_ms != 0 {
                self.encoder.clear();
                self.udp_interval = None;
            } else {
                // A new source and the interval timer can wake together.
                self.finish_udp_interval(link).await;
            }
        }
        let continuing_tail = self.encoder.pending_udp();
        let payload = passgo_protocol::mosaic::payload_limit(link.stream.native_limit());
        if payload < 512 {
            return Err(Error::ModeUnavailable.into());
        }
        if let Some(sample) = path {
            self.encoder.observe(sample);
            self.code_gap = udp::repair_gap(Some(sample), udp::REPAIR_DELAY);
        }
        // Validate the entire range before the first native submission.
        let tcp_end = if link.n.kind == Kind::Tcp {
            Some(checked_add(message, bytes.len())?)
        } else {
            None
        };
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
                self.udp_interval = None;
                return Ok(());
            }
            let codes = self.encoder.codes_if(|| may_send(link, at));
            if !codes.is_empty() {
                self.send_codes(codes, link, at).await;
            }
        }
        // Reliable MAP closes a batch after local native submission. A blocked
        // send cannot announce unsent originals as immediately recoverable.
        if let Some(end) = tcp_end {
            link.send(&link.frame("MAP", vec![V::U(end)])).await?;
        } else if !continuing_tail || !self.encoder.pending_udp() {
            // Keep a sparse tail's original deadline. An exact boundary only
            // schedules retirement of overlap, never another coding row.
            self.udp_interval = Some(UdpInterval {
                due: repair_now() + udp::REPAIR_DELAY,
                original: at,
            });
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
    use super::super::{test_support::Harness, udp::UdpState};
    use super::*;
    use passgo_protocol::folio::PathSample;

    fn sample(rtt_ms: u64) -> PathSample {
        PathSample {
            sent_packets: 80,
            lost_packets: 0,
            rtt: Duration::from_millis(rtt_ms),
            min_rtt: Duration::from_millis(160),
            datagram_mtu: 1200,
        }
    }

    async fn native() -> Harness {
        let mut options = crate::session::Options::udp(true);
        options.repair = true;
        options.require_repair = true;
        let h = crate::session::test_support::harness_on(
            passgo_protocol::Protocol::Mosaic,
            options,
            passgo_transport::Carrier::H3,
        )
        .await;
        h.link.budget.set_rate(0);
        h.remote.activate_datagrams();
        h
    }

    async fn finish_healthy_interval(state: &mut UdpState, link: &Link) {
        // Drive both send opportunities before waiting for any datagram.
        // Waiting for row 0 first would leave row 1 unscheduled if row 0
        // were lost. Keep healthy-path policy independent of host load.
        tokio::time::pause();
        tokio::time::advance(udp::REPAIR_DELAY).await;
        state.tick(link).await.expect("sparse timer");
        if state.pending() {
            let gap = state
                .deadline()
                .saturating_duration_since(tokio::time::Instant::now());
            tokio::time::advance(gap).await;
            state.tick(link).await.expect("delayed code timer");
        }
        tokio::time::resume();
        assert!(!state.pending());
        assert_eq!(state.mosaic_for_test().code_budget.used(), 0);
    }

    #[tokio::test]
    async fn complete_udp_bursts_release_history_and_repair_with_one_fresh_row() {
        let mut h = native().await;
        let mut state = UdpState::new(&h.link);
        let mut receiver = Receiver::new(Kind::Udp, 256 * 1024, Instant::now());
        receiver.set_rtt(Duration::from_millis(160));
        let path = PathSample {
            lost_packets: 2,
            ..sample(160)
        };
        let sent = || h.link.stream.datagram_counters.sent.load(Ordering::Relaxed);
        tokio::time::pause();
        // Three bursts, the middle one begins on a timer boundary before the
        // old timer can be polled. The last follows an explicit idle tick.
        for base in [0, 4, 8] {
            for seq in base..base + 4 {
                let data = Bytes::from(vec![seq as u8; if seq == 4 { 0 } else { 512 }]);
                state
                    .mosaic_for_test()
                    .send_on_path(seq, data, &h.link, repair_now(), Some(path))
                    .await
                    .expect("source");
            }
            assert!(!state.mosaic_for_test().encoder.pending_udp());
            if base == 4 {
                tokio::time::advance(udp::REPAIR_DELAY).await;
                state.tick(&h.link).await.expect("retire full interval");
            }
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        state.tick(&h.link).await.expect("retire final interval");
        assert!(!state.pending());
        assert_eq!(state.mosaic_for_test().code_budget.used(), 0);
        let final_count = sent();
        state.tick(&h.link).await.expect("idle");
        assert_eq!(sent(), final_count);
        tokio::time::resume();
        // Collect by ID. Native delivery can reorder sources and optional rows.
        let mut sources = std::collections::BTreeMap::new();
        let mut codes = std::collections::BTreeMap::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            while sources.len() < 12 || codes.len() < 3 {
                let event = h.remote.recv().await.expect("native record");
                assert!(event.native);
                let frame = event.frame;
                let start = frame.uint(0).expect("source or code start");
                if frame.op == "SOURCE" {
                    assert!(sources.insert(start, frame).is_none());
                } else {
                    assert_eq!(frame.op, "CODE");
                    let count = frame.get(2).expect("metadata").a().expect("array").len() as u64;
                    codes.entry(start + count).or_insert(frame);
                }
            }
        })
        .await
        .expect("at least one healthy row per burst");
        let now = Instant::now();
        for base in [0, 4, 8] {
            let at = now + Duration::from_secs(base / 4);
            receiver.expire(at);
            for seq in base + 1..base + 4 {
                assert_eq!(
                    receiver
                        .input(&sources[&seq], at)
                        .expect("source")
                        .packets
                        .len(),
                    1
                );
            }
            let first = &sources[&base];
            let recovered = receiver
                .input(&codes[&(base + 4)], at)
                .expect("repair")
                .packets;
            assert_eq!(
                recovered,
                vec![(
                    base,
                    first.get(4).expect("payload").b().expect("bytes").clone()
                )]
            );
            assert!(receiver.input(first, at).expect("late").packets.is_empty());
        }
    }

    #[tokio::test]
    async fn spaced_row_alone_recovers_after_a_burst_loses_source_and_first_code() {
        let mut h = native().await;
        let mut state = UdpState::new(&h.link);
        let sent = || h.link.stream.datagram_counters.sent.load(Ordering::Relaxed);
        let data = Bytes::from(vec![17; 512]);
        state.send(data.clone(), &h.link).await.expect("source");
        let original = h.remote.recv().await.expect("held source");
        assert_eq!(original.frame.op, "SOURCE");
        let m = state.mosaic_for_test();
        m.encoder.observe(sample(160));
        m.code_gap = udp::repair_gap(Some(sample(160)), udp::REPAIR_DELAY);
        tokio::time::pause();
        tokio::time::advance(udp::REPAIR_DELAY).await;
        state.tick(&h.link).await.expect("first coding timer");
        assert_eq!(sent(), 2);
        let due = state.deadline();
        assert_eq!(due - tokio::time::Instant::now(), Duration::from_millis(15));
        assert!(state.mosaic_for_test().code_budget.used() > data.len());
        tokio::time::advance(Duration::from_millis(14)).await;
        state.tick(&h.link).await.expect("inside loss burst");
        assert_eq!(sent(), 2);
        tokio::time::advance(Duration::from_millis(1)).await;
        state.tick(&h.link).await.expect("after loss burst");
        assert_eq!(sent(), 3);
        assert!(!state.pending());
        assert_eq!(state.mosaic_for_test().code_budget.used(), 0);
        tokio::time::resume();
        let second = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let code = h.remote.recv().await.expect("code");
                assert!(code.native && code.frame.op == "CODE");
                if code.frame.uint(1).expect("row") == 1 {
                    break code;
                }
            }
        })
        .await
        .expect("second row on healthy loopback");
        let now = Instant::now();
        let mut rx = Receiver::new(Kind::Udp, 4096, now);
        assert_eq!(
            rx.input(&second.frame, now).expect("repair").packets,
            vec![(0, data)]
        );
        for late in [original.frame, second.frame] {
            assert!(
                rx.input(&late, now)
                    .expect("late duplicate")
                    .packets
                    .is_empty()
            );
        }
        state.tick(&h.link).await.expect("idle");
        assert_eq!(sent(), 3);
    }

    #[tokio::test]
    async fn delayed_empty_codes_release_credit_on_pressure_expiry_congestion_and_cancel() {
        let mut h = native().await;
        let pool = crate::resources::Pool::client(&passgo_runtime::config::ClientResources {
            buffer_bytes: 4 << 20,
            ..Default::default()
        });
        h.link.budget.bind_resources(pool.clone());
        tokio::time::pause();
        for case in ["pressure", "expired", "congestion", "cancel", "age"] {
            let mut state = UdpState::new(&h.link);
            let budget = state.mosaic_for_test().code_budget.clone();
            h.link.n.queue_ms = if case == "age" { 10 } else { 0 };
            let held = (case == "pressure").then(|| {
                pool.queue(false)
                    .try_reserve_storage(pool.buffer_limit())
                    .expect("saturate storage")
            });
            let sent = || h.link.stream.datagram_counters.sent.load(Ordering::Relaxed);
            let before = sent();
            state
                .send_at(Bytes::new(), &h.link, repair_now())
                .await
                .expect("source");
            let m = state.mosaic_for_test();
            m.encoder.observe(sample(160));
            m.code_gap = Duration::from_millis(15);
            tokio::time::advance(udp::REPAIR_DELAY).await;
            state.tick(&h.link).await.expect("seal interval");
            assert_eq!(sent(), before + 2, "{case}");
            if matches!(case, "pressure" | "age") {
                assert!(!state.pending(), "{case}");
            } else {
                assert!(budget.used() > 0, "{case}");
                assert!(state.pending());
                if case != "cancel" {
                    if case == "congestion" {
                        state.mosaic_for_test().encoder.observe(sample(300));
                        tokio::time::advance(Duration::from_millis(15)).await;
                    } else {
                        tokio::time::advance(udp::MAX_LATE).await;
                    }
                    state.tick(&h.link).await.expect("discard");
                    assert!(!state.pending());
                }
            }
            drop(state);
            drop(held);
            assert_eq!(sent(), before + 2, "{case}");
            assert_eq!(budget.used(), 0, "{case}");
        }
    }
    #[tokio::test]
    async fn sparse_udp_reused_request_recovers_after_old_history_expires() {
        let mut h = native().await;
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
            state.mosaic_for_test().encoder.observe(sample(160));
            finish_healthy_interval(&mut state, &h.link).await;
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
            let mut h = native().await;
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
            finish_healthy_interval(&mut state, &h.link).await;
            let submitted = sent();
            assert!(
                submitted > 1,
                "no repair submitted: path={:?}, payload={}, pending={}, parity_ready={}, too_large={}, send_failed={}, unconfirmed={}",
                initial_path.map(|sample| (sample.rtt.as_micros(), sample.min_rtt.as_micros())),
                data.len(),
                state.pending(),
                may_send(&h.link, repair_now()),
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
            let submitted = sent();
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
    async fn tcp_never_announces_an_invalid_or_cancelled_native_batch() {
        let mut opts = crate::session::Options::tcp();
        opts.repair = true;
        opts.require_repair = true;
        let h = crate::session::test_support::harness_on(
            passgo_protocol::Protocol::Mosaic,
            opts,
            passgo_transport::Carrier::H3,
        )
        .await;
        h.remote.activate_datagrams();
        let mut state = MosaicState::new(&h.link);
        let data = Bytes::from(vec![1; 3900]);
        let counters = &h.link.stream.datagram_counters;
        assert!(
            state
                .send(u64::MAX - 3000, data.clone(), &h.link, Instant::now())
                .await
                .is_err()
        );
        assert_eq!(counters.sent.load(Ordering::Relaxed), 0);
        assert_eq!(h.link.budget.submitted_bytes(), 0);

        // A cancelled request with a blocked source must not have published
        // the full range to a peer which could already be asking for fills.
        h.link.budget.set_rate(1);
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                state.send(0, data, &h.link, Instant::now())
            )
            .await
            .is_err()
        );
        let stats = h.link.budget.metrics();
        assert_eq!(stats.pending_jobs, 0);
        assert_eq!(stats.control_bytes, 0);
        assert_eq!(h.link.budget.submitted_bytes(), stats.encoded_data_bytes);
    }

    #[tokio::test]
    async fn tcp_map_write_failure_keeps_original_submission_distinct() {
        let mut opts = crate::session::Options::tcp();
        opts.repair = true;
        opts.require_repair = true;
        let mut h = crate::session::test_support::harness_on(
            passgo_protocol::Protocol::Mosaic,
            opts,
            passgo_transport::Carrier::H3,
        )
        .await;
        h.remote.activate_datagrams();
        h.link.budget.set_rate(0);
        let mut state = MosaicState::new(&h.link);
        // Force reliable MAP rejection independently of native credit.
        h.link.n.max_record = 1;
        assert!(
            state
                .send(0, Bytes::from_static(b"first"), &h.link, Instant::now())
                .await
                .is_err()
        );
        assert_eq!(
            h.link.stream.datagram_counters.sent.load(Ordering::Relaxed),
            1
        );
        let stats = h.link.budget.metrics();
        assert!(stats.encoded_data_bytes > 0);
        assert_eq!(h.link.budget.submitted_bytes(), stats.encoded_data_bytes);
        assert_eq!(stats.pending_jobs, 0);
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
