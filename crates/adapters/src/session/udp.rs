use super::Link;
use crate::Result;
use bytes::Bytes;
use passgo_protocol::folio::{AdaptiveRepair, PathSample, Repairs, fold_parity};
use passgo_protocol::{anchor::ReplayWindow, wire::Value as V, *};
use passgo_runtime::budget::Budget;
use passgo_runtime::resources::{QueueBudget, QueueLease};
use passgo_transport::Event;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub(super) const REPAIR_DELAY: Duration = Duration::from_millis(5);
const PARITY_GAP: Duration = Duration::from_millis(2);
pub(super) const MAX_LATE: Duration = Duration::from_millis(30);
const PARITY_WAIT: Duration = Duration::from_millis(2);

// Use the same monotonic clock as the timers driving the session. Only
// plain instants cross the boundary into the protocol state machine.
pub(super) fn repair_now() -> Instant {
    tokio::time::Instant::now().into_std()
}

// Separate optional records on longer paths without extending the original
// send window. A queueing spike must not increase the separation.
pub(super) fn repair_gap(sample: Option<PathSample>, minimum: Duration) -> Duration {
    sample
        .filter(|s| s.sent_packets != 0 && s.min_rtt <= s.rtt)
        .map_or(minimum, |s| s.min_rtt / 8)
        .clamp(minimum, MAX_LATE / 2)
}

pub(super) async fn send_repair(frame: &wire::Frame, expires: Instant, link: &Link) -> bool {
    let until = expires.min(repair_now() + PARITY_WAIT);
    let eligible = || repair_now() < until && link.stream.parity_ready();
    if !eligible() {
        return false;
    }
    // A ready budget may win a poll at its timeout. Check again before
    // submission and never reschedule an ambiguous delivery.
    tokio::time::timeout_at(until.into(), async {
        let Ok(body) = link.charge_native(frame).await else {
            return false;
        };
        eligible()
            && link
                .submit_native(frame, body, Some(until.into()))
                .await
                .unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

fn useful_done(sample: Option<PathSample>) -> bool {
    // Unknown and short paths keep cancellation. A transient queueing spike
    // alone is not evidence that the round trip cannot fit the send window.
    sample.is_none_or(|s| {
        s.sent_packets == 0 || s.min_rtt < PARITY_GAP + MAX_LATE || s.rtt < s.min_rtt
    })
}

struct Pending {
    page: u64,
    base: u64,
    lengths: [u16; 8],
    count: usize,
    due: Instant,
    expires: Instant,
    bytes: Bytes,
    _storage: QueueLease,
}
impl Pending {
    async fn send(self, link: &Link) -> bool {
        let frame = passgo_protocol::folio::parity_frame(
            self.page,
            self.base,
            self.lengths[..self.count]
                .iter()
                .map(|&length| u64::from(length)),
            self.bytes,
        );
        send_repair(&frame, self.expires, link).await
    }
}

/// Delayed redundancy borrows from the shared pool. No work on idle flows.
#[derive(Default)]
struct ParityQueue {
    entries: VecDeque<Pending>,
    gap: Duration,
}
impl ParityQueue {
    fn observe(&mut self, sample: Option<PathSample>) {
        self.gap = repair_gap(sample, PARITY_GAP);
    }
    fn reclaim(&mut self) {
        if self.entries.len() < self.entries.capacity() / 4 {
            self.entries.shrink_to_fit();
        }
    }
    fn expire(&mut self, now: Instant) -> usize {
        let before = self.entries.len();
        while self.entries.pop_front_if(|p| now >= p.expires).is_some() {}
        self.reclaim();
        before - self.entries.len()
    }
    fn schedule(
        &mut self,
        budget: &QueueBudget,
        page: u64,
        base: u64,
        lengths: &[u16],
        bytes: Bytes,
        now: Instant,
    ) -> bool {
        if lengths.is_empty() || lengths.len() > 8 {
            return false;
        }
        let metadata = std::mem::size_of::<Pending>() * 4;
        let Ok(storage) = budget.try_reserve(bytes.len() + metadata) else {
            return false;
        };

        let mut table = [0; 8];
        table[..lengths.len()].copy_from_slice(lengths);
        let due = now + self.gap.max(PARITY_GAP);
        self.entries.push_back(Pending {
            page,
            base,
            lengths: table,
            count: lengths.len(),
            _storage: storage,
            // Preserve FIFO when a new RTT minimum shortens the gap.
            due: self.entries.back().map_or(due, |p| due.max(p.due)),
            expires: now + PARITY_GAP + MAX_LATE,
            bytes,
        });
        true
    }
    fn deadline(&self) -> Option<Instant> {
        self.entries.front().map(|p| p.due)
    }
    fn ready(&mut self, now: Instant) -> Option<Pending> {
        let ready = self.entries.pop_front_if(|p| p.due <= now);
        self.reclaim();
        ready
    }
    fn done(&mut self, id: u64) {
        if let Some(index) = self.entries.iter().position(|p| p.page == id) {
            self.entries.remove(index);
            self.reclaim();
        }
    }
}

// An ordered association needs only a cursor. Allocate a map and a
// budget owner on the first gap, preserving the epoch's loss sample.
#[derive(Default)]
struct History {
    next: u64,
    sparse: Option<Box<(ReplayWindow, QueueLease)>>,
}
impl History {
    fn accept(&mut self, seq: u64, budget: &Budget) -> bool {
        if seq > MAX_COUNTER || seq < self.next {
            return false;
        }
        if self.sparse.is_none() && seq == self.next {
            self.next += 1;
            return true;
        }
        let (window, storage) = self
            .sparse
            .get_or_insert_with(|| {
                Box::new((
                    ReplayWindow::ordered(self.next),
                    budget.queue_budget().storage(),
                ))
            })
            .as_mut();
        let fresh = window.accept(seq, |bytes| storage.resize(bytes).is_ok());
        if storage.bytes() > window.retained() {
            let _ = storage.resize(window.retained());
        }
        fresh
    }

    #[cfg(any(feature = "client", test))]
    fn settled_count(&self) -> Option<u32> {
        match &self.sparse {
            Some(state) => state.0.settled_count(),
            None => (self.next >= 64).then_some(32),
        }
    }
}

pub struct UdpState {
    mosaic: Option<Box<super::mosaic::MosaicState>>,
    seq: u64,
    seen: History,
    repair: Option<Box<UdpRepair>>,
    local_next: bool,
    pub closed: bool,
}

pub enum UdpIo<T> {
    Wire(passgo_transport::Result<Event>),
    Local(T),
}

/// Keep the common single datagram inline. Folio already owns a bounded
/// vector of sequenced effects; consume that storage rather than repacking it.
pub enum Packets {
    Single(Option<Bytes>),
    Repaired(std::vec::IntoIter<(u64, Bytes)>),
}

impl Packets {
    pub const EMPTY: Self = Self::Single(None);

    fn repaired(mut data: Vec<(u64, Bytes)>, seen: &mut History, budget: &Budget) -> Self {
        data.retain(|(seq, _)| seen.accept(*seq, budget));
        Self::Repaired(data.into_iter())
    }

    #[cfg(any(feature = "client", test))]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Single(packet) => packet.is_none(),
            Self::Repaired(packets) => packets.len() == 0,
        }
    }
}

impl Iterator for Packets {
    type Item = Bytes;

    fn next(&mut self) -> Option<Bytes> {
        match self {
            Self::Single(packet) => packet.take(),
            Self::Repaired(packets) => packets.next().map(|(_, packet)| packet),
        }
    }
}

// Only negotiated Folio native UDP flows need the page maps and timers.
struct UdpRepair {
    page: u64,
    base: u64,
    lengths: [u16; 8],
    count: usize,
    xor: Bytes,
    opened: Option<Instant>,
    storage: QueueBudget,
    table: QueueLease,
    pending_parity: ParityQueue,
    repairs: Repairs,
    adaptive: AdaptiveRepair,
    sampled_done: Instant,
}
impl UdpRepair {
    fn new(link: &Link) -> Self {
        let now = repair_now();
        let sample = link.stream.path_sample();
        let mut repairs = Repairs::new(Kind::Udp, link.n.max_packet);
        repairs.set_udp_done(useful_done(sample));
        let mut adaptive = AdaptiveRepair::udp();
        let storage = link.budget.queue_budget();
        let mut pending_parity = ParityQueue::default();
        pending_parity.observe(sample);
        if let Some(sample) = sample {
            adaptive.observe(sample, now);
        }
        Self {
            page: 0,
            base: 0,
            lengths: [0; 8],
            count: 0,
            xor: Bytes::new(),
            opened: None,
            table: storage.storage(),
            storage,
            pending_parity,
            repairs,
            adaptive,
            sampled_done: now,
        }
    }
    fn expire(&mut self, link: &Link, now: Instant) {
        for _ in 0..self.pending_parity.expire(now) {
            link.budget.optional_unconfirmed();
        }
    }
    fn release_unused(&mut self, link: &Link) {
        let held = self.repairs.retained();
        debug_assert!(held <= self.table.bytes());
        let _ = self.table.resize(held);
        link.stream
            .datagram_counters
            .repair_peak_bytes
            .fetch_max(held, std::sync::atomic::Ordering::Relaxed);
    }
}
impl UdpState {
    #[cfg(test)]
    pub(super) fn mosaic_for_test(&mut self) -> &mut super::mosaic::MosaicState {
        self.mosaic.as_deref_mut().expect("Mosaic repair state")
    }
    pub fn new(link: &Link) -> Self {
        Self {
            seq: 0,
            mosaic: (link.n.p == Protocol::Mosaic && link.n.repair)
                .then(|| Box::new(super::mosaic::MosaicState::new(link))),
            seen: History::default(),
            repair: (link.n.p == Protocol::Folio && link.n.repair)
                .then(|| Box::new(UdpRepair::new(link))),
            local_next: false,
            closed: false,
        }
    }
    /// Both drivers must drain replies while uploads remain ready, and vice
    /// versa. Prefer the opposite side after each successful poll. No batching
    /// limit, extra buffer or background task is needed.
    pub async fn next_io<T>(
        &mut self,
        stream: &mut passgo_transport::Stream,
        local: impl Future<Output = T>,
    ) -> UdpIo<T> {
        let event = if self.local_next {
            tokio::select! { biased;
                packet = local => UdpIo::Local(packet),
                event = stream.recv() => UdpIo::Wire(event),
            }
        } else {
            tokio::select! { biased;
                event = stream.recv() => UdpIo::Wire(event),
                packet = local => UdpIo::Local(packet),
            }
        };
        self.local_next = matches!(event, UdpIo::Wire(_));
        event
    }
    #[cfg(any(feature = "client", test))]
    pub fn settled_count(&self) -> Option<u32> {
        self.seen.settled_count()
    }
    pub fn reset_epoch(&mut self) {
        self.seq = 0;
        self.local_next = false;
        self.seen = History::default();
    }
    pub fn pending(&self) -> bool {
        if let Some(state) = &self.mosaic {
            return state.receiver.pending() || state.pending_udp();
        }
        self.repair.as_ref().is_some_and(|r| {
            r.opened.is_some() || r.pending_parity.deadline().is_some() || r.repairs.pending()
        })
    }
    pub fn deadline(&self) -> tokio::time::Instant {
        if let Some(state) = &self.mosaic {
            return state
                .deadline()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(120))
                .into();
        }
        let deadline = self.repair.as_ref().and_then(|r| {
            [
                r.opened.map(|at| at + REPAIR_DELAY),
                r.pending_parity.deadline(),
                r.repairs.deadline(),
            ]
            .into_iter()
            .flatten()
            .min()
        });
        deadline
            .unwrap_or_else(|| repair_now() + Duration::from_secs(120))
            .into()
    }
    pub async fn send(&mut self, data: Bytes, link: &Link) -> Result<()> {
        self.send_at(data, link, Instant::now()).await
    }
    pub async fn send_at(&mut self, data: Bytes, link: &Link, at: Instant) -> Result<()> {
        if data.len() > link.n.max_packet {
            return Err(Error::TooLarge.into());
        }
        let seq = self.seq;
        self.seq = checked_add(self.seq, 1)?;
        if let Some(state) = &mut self.mosaic {
            return state.send(seq, data, link, at).await;
        }
        let Some(repair) = &mut self.repair else {
            return link
                .packet(&link.bound("PACKET", vec![V::U(seq), V::B(data)]), at)
                .await;
        };
        repair.send(seq, data, link).await
    }
}
impl UdpRepair {
    async fn send(&mut self, seq: u64, data: Bytes, link: &Link) -> Result<()> {
        if self.count == 0 {
            let now = repair_now();
            if self.adaptive.needs_sample(now)
                && let Some(sample) = link.stream.path_sample()
            {
                self.adaptive.observe(sample, now);
                self.pending_parity.observe(Some(sample));
                self.repairs.set_udp_done(useful_done(Some(sample)));
                self.sampled_done = now;
            }
            self.base = seq;
            self.opened = Some(now)
        }
        let i = self.count;
        let length = u16::try_from(data.len()).map_err(|_| Error::TooLarge)?;
        *self.lengths.get_mut(i).ok_or(Error::Protocol)? = length;
        link.native(&link.frame(
            "SYMBOL",
            vec![
                V::U(self.page),
                V::U(i as u64),
                V::U(seq),
                V::U(u64::from(length)),
                V::B(data.clone()),
            ],
        ))
        .await?;
        let small = data.len() <= super::NATIVE_PACKET / 2;
        self.count += 1;
        if self.adaptive.parity_allowed() {
            self.xor = fold_parity(std::mem::take(&mut self.xor), data)?;
        }
        if self.count == self.adaptive.sources() {
            self.seal(link).await?;
        } else if small && self.adaptive.parity_allowed() {
            // Let the QUIC driver drain small original symbols between sends.
            // This is only a scheduling hint, not a packet boundary guarantee.
            tokio::task::yield_now().await;
        }
        Ok(())
    }
    async fn seal(&mut self, link: &Link) -> Result<()> {
        let count = self.count;
        if count == 0 {
            return Ok(());
        }
        link.send(&link.frame(
            "SEAL",
            vec![
                V::U(self.page),
                V::U(self.base),
                V::A(self.lengths[..count].iter().map(|&n| V::U(u64::from(n))).collect()),
                V::from("udp"),
            ],
        ))
        .await?;
        let xor = std::mem::take(&mut self.xor);
        if self.adaptive.parity_allowed() {
            let now = repair_now();
            self.expire(link, now);
            if !self.pending_parity.schedule(
                &self.storage,
                self.page,
                self.base,
                &self.lengths[..count],
                xor,
                now,
            ) {
                link.budget.optional_unconfirmed();
            }
        }
        self.count = 0;
        self.opened = None;
        self.page = checked_add(self.page, 1)?;
        Ok(())
    }
    async fn tick(&mut self, link: &Link) -> Result<()> {
        if self
            .opened
            .is_some_and(|t| repair_now().duration_since(t) >= REPAIR_DELAY)
        {
            self.seal(link).await?;
        }
        let now = repair_now();
        self.expire(link, now);
        if let Some(p) = self.pending_parity.ready(now)
            && (!self.adaptive.parity_allowed() || !p.send(link).await)
        {
            link.budget.optional_unconfirmed();
        }
        Ok(())
    }
}
impl UdpState {
    pub async fn tick(&mut self, link: &Link) -> Result<Packets> {
        if let Some(state) = &mut self.mosaic {
            state.flush_udp_codes(link).await;
            let (effects, _) = state.tick(link)?;
            return Ok(Packets::repaired(
                effects.packets,
                &mut self.seen,
                &link.budget,
            ));
        }
        let Some(repair) = &mut self.repair else {
            return Ok(Packets::EMPTY);
        };
        let effects = repair.repairs.tick(repair_now())?;
        repair.release_unused(link);
        for f in effects.control {
            link.send(&f).await?;
        }
        repair.tick(link).await?;
        Ok(Packets::repaired(
            effects.data,
            &mut self.seen,
            &link.budget,
        ))
    }
    pub async fn receive(&mut self, event: Event, link: &Link) -> Result<Packets> {
        let f = event.frame;
        if f.protocol != link.n.p {
            return Err(Error::Protocol.into());
        }
        if let Some(state) = &mut self.mosaic
            && ["SOURCE", "CODE"].contains(&f.op.as_str())
        {
            if !event.native {
                return Err(Error::Protocol.into());
            }
            let effects = state.input(&f, link)?;
            return Ok(Packets::repaired(
                effects.packets,
                &mut self.seen,
                &link.budget,
            ));
        }
        if let Some(r) = &mut self.repair
            && ["SYMBOL", "SEAL", "PARITY"].contains(&f.op.as_str())
        {
            let now = repair_now();
            // A one-way stream may never start another local page. Refresh
            // cancellation on incoming seals without changing a live send page.
            if f.op == "SEAL" && now.duration_since(r.sampled_done) >= Duration::from_millis(500) {
                r.repairs
                    .set_udp_done(useful_done(link.stream.path_sample()));
                r.sampled_done = now;
            }
            let wanted = r.repairs.reservation();
            // A reliable SEAL must advance even if only receipt space remains.
            // Count actual state-machine discards, never a failed preflight.
            if r.table.resize(wanted).is_err() {
                let _ = r.table.resize(r.repairs.receipt_reservation());
            }
            r.repairs
                .set_udp_storage(r.table.bytes(), r.storage.share());
            let effects = r.repairs.input(&f, event.native, now)?;
            r.release_unused(link);
            if effects.storage_dropped {
                link.stream
                    .datagram_counters
                    .repair_dropped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            for f in effects.control {
                link.send(&f).await?;
            }
            return Ok(Packets::repaired(
                effects.data,
                &mut self.seen,
                &link.budget,
            ));
        }
        let fields = link.fields(&f)?;
        match f.op.as_str() {
            "PACKET" => {
                if event.native != (link.n.mode == Mode::NativeDgram) {
                    return Err(Error::Protocol.into());
                }
                let seq = fields[0].u()?;
                let b = fields[1].b()?;
                if b.len() > link.n.max_packet {
                    return Err(Error::TooLarge.into());
                }
                Ok(Packets::Single(
                    self.seen.accept(seq, &link.budget).then(|| b.clone()),
                ))
            }
            "DONE" if !event.native => {
                let r = self.repair.as_mut().ok_or(Error::Protocol)?;
                r.pending_parity.done(fields[0].u()?);
                Ok(Packets::EMPTY)
            }
            "CLOSE" if !event.native => {
                if fields[0].t()? != "NORMAL" {
                    return Err(Error::parse(fields[0].t()?).into());
                }
                self.closed = true;
                Ok(Packets::EMPTY)
            }
            "RESET" if !event.native => Err(Error::parse(fields[0].t()?).into()),
            _ => Err(Error::Protocol.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use passgo_protocol::folio::parity;

    async fn congested_h3() -> (super::super::test_support::Harness, wire::Frame) {
        let mut h = super::super::test_support::harness_on(
            Protocol::Quota,
            super::super::Options::udp(true),
            passgo_transport::Carrier::H3,
        )
        .await;
        h.link.budget.set_rate(0);
        h.link.n.queue_ms = 10;
        let frame = h
            .link
            .bound("PACKET", vec![V::U(0), V::B(Bytes::from(vec![1; 900]))]);
        // Do not yield to the driver until the real QUIC sender reports
        // backpressure. The number of datagrams depends on the connection.
        tokio::time::pause();
        let start = Instant::now();
        loop {
            let mut next = std::pin::pin!(h.link.stream.send_native(&frame));
            match next
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
            {
                std::task::Poll::Ready(result) => result.expect("fill native sender"),
                std::task::Poll::Pending => break,
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "no sender backpressure"
            );
        }
        (h, frame)
    }

    #[tokio::test]
    async fn native_credit_wait_cancelled_before_submission_is_not_sent() {
        let (h, frame) = congested_h3().await;
        let before = h.link.budget.metrics();
        {
            let mut sending = std::pin::pin!(h.link.packet_status(&frame, repair_now()));
            assert!(
                sending
                    .as_mut()
                    .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                    .is_pending()
            );
        }
        let after = h.link.budget.metrics();
        assert_eq!(after.encoded_data_bytes, before.encoded_data_bytes);
        assert_eq!(after.pending_jobs, 0);
        assert_eq!(
            after.udp_expired_before_send,
            before.udp_expired_before_send
        );
        assert_eq!(
            after.optional_send_unconfirmed,
            before.optional_send_unconfirmed
        );
    }

    #[tokio::test]
    async fn rejected_native_frame_does_not_consume_submission_bytes() {
        let h = super::super::test_support::harness_on(
            Protocol::Quota,
            super::super::Options::udp(true),
            passgo_transport::Carrier::H3,
        )
        .await;
        let size = h.link.stream.native_limit() + 1;
        let frame = h
            .link
            .bound("PACKET", vec![V::U(0), V::B(Bytes::from(vec![7; size]))]);
        let before = h.link.budget.metrics();
        assert!(h.link.native(&frame).await.is_err());
        let after = h.link.budget.metrics();
        assert_eq!(after.encoded_data_bytes, before.encoded_data_bytes);
        assert_eq!(
            after.udp_expired_before_send,
            before.udp_expired_before_send
        );
        let counters = &h.link.stream.datagram_counters;
        assert_eq!(counters.sent.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(
            counters
                .too_large
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn native_credit_wait_expiry_wins_over_late_sender_readiness() {
        let (h, frame) = congested_h3().await;
        let before = h.link.budget.metrics();
        let sent = || {
            h.link
                .stream
                .datagram_counters
                .sent
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let submitted = sent();
        let mut sending = std::pin::pin!(h.link.packet_status(&frame, repair_now()));
        assert!(
            sending
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        tokio::time::advance(Duration::from_millis(11)).await;
        // A later wake can see credit and the expired timer in the same poll.
        tokio::task::yield_now().await;
        assert!(!sending.await.expect("expiry is local"));
        assert_eq!(sent(), submitted);
        let after = h.link.budget.metrics();
        assert_eq!(after.encoded_data_bytes, before.encoded_data_bytes);
        assert_eq!(
            after.udp_expired_before_send,
            before.udp_expired_before_send + 1
        );
        assert_eq!(
            after.optional_send_unconfirmed,
            before.optional_send_unconfirmed
        );
        assert_eq!(after.pending_jobs, 0);
        // The same request remains usable for a different fresh sequence.
        tokio::time::resume();
        let next = h.link.bound("PACKET", vec![V::U(1), V::B(Bytes::new())]);
        h.link.native(&next).await.expect("later send");
        assert_eq!(sent(), submitted + 1);
        assert_eq!(
            h.link.budget.metrics().encoded_data_bytes - before.encoded_data_bytes,
            next.prepare().expect("native size").body_len() as u64 + 8
        );
    }

    #[tokio::test]
    async fn busy_wire_and_local_udp_sources_both_progress_on_the_same_request() {
        for protocol in Protocol::ALL {
            let mut h = super::super::test_support::harness_on(
                protocol,
                super::super::Options::udp(true),
                passgo_transport::Carrier::H3,
            )
            .await;
            let mut state = UdpState::new(&h.link);
            h.link.stream.activate_datagrams();
            for i in 0..32 {
                let frame = h.link.bound("PACKET", vec![V::U(i), V::B(Bytes::new())]);
                h.remote
                    .send_native(&frame)
                    .await
                    .expect("queue wire packet");
            }
            tokio::time::timeout(Duration::from_secs(2), async {
                while h
                    .link
                    .stream
                    .datagram_counters
                    .enqueued
                    .load(std::sync::atomic::Ordering::Relaxed)
                    < 32
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("both sources ready");
            for i in 0..32 {
                let next = state
                    .next_io(&mut h.link.stream, std::future::ready(i))
                    .await;
                assert!(matches!(next, UdpIo::Wire(Ok(_))), "{protocol:?} wire {i}");
                let next = state
                    .next_io(&mut h.link.stream, std::future::ready(i))
                    .await;
                assert!(
                    matches!(next, UdpIo::Local(n) if n == i),
                    "{protocol:?} local {i}"
                );
            }
            assert_eq!(
                h.link
                    .stream
                    .datagram_counters
                    .queued_bytes
                    .load(std::sync::atomic::Ordering::Relaxed),
                0
            );
            // The other direction being idle must not stall an available side.
            for i in 0..4 {
                assert!(
                    matches!(state.next_io(&mut h.link.stream, std::future::ready(i)).await, UdpIo::Local(n) if n == i)
                );
            }
        }
    }

    #[tokio::test]
    async fn folio_native_metadata_recovers_while_reliable_seal_is_delayed() {
        let mut options = super::super::Options::udp(true);
        options.repair = true;
        options.require_repair = true;
        let mut h = super::super::test_support::harness_on(
            Protocol::Folio,
            options,
            passgo_transport::Carrier::H3,
        )
        .await;
        h.link.budget.set_rate(0);
        h.remote.activate_datagrams();
        let mut state = UdpState::new(&h.link);
        let data = Bytes::from(vec![7; 512]);
        state.send(data.clone(), &h.link).await.expect("original");
        let original = tokio::time::timeout(Duration::from_secs(2), h.remote.recv())
            .await
            .expect("original timeout")
            .expect("original record");
        assert!(original.native && original.frame.op == "SYMBOL");
        tokio::time::sleep_until(state.deadline()).await;
        state.tick(&h.link).await.expect("seal timer");
        let seal = tokio::time::timeout(Duration::from_secs(2), h.remote.recv())
            .await
            .expect("seal timeout")
            .expect("seal record");
        assert!(!seal.native && seal.frame.op == "SEAL");
        tokio::time::sleep_until(state.deadline()).await;
        state.tick(&h.link).await.expect("parity timer");
        let code = tokio::time::timeout(Duration::from_secs(2), h.remote.recv())
            .await
            .expect("parity timeout")
            .expect("parity record");
        assert!(code.native && code.frame.op == "PARITY");
        let now = Instant::now();
        let mut receiver = Repairs::new(Kind::Udp, h.link.n.max_packet);
        assert_eq!(
            receiver
                .input(&code.frame, true, now)
                .expect("repair before seal")
                .data,
            vec![(0, data)]
        );
        let late = now + Duration::from_millis(1100);
        assert!(receiver.tick(late).expect("idle").data.is_empty());
        assert!(
            receiver
                .input(&seal.frame, false, late)
                .expect("late reliable metadata")
                .data
                .is_empty()
        );
        assert!(
            receiver
                .input(&original.frame, true, late)
                .expect("late original")
                .data
                .is_empty()
        );
        assert_eq!(
            state.repair.as_ref().expect("Folio state").storage.used(),
            0
        );
        assert!(!state.pending());
        let submitted = h
            .link
            .stream
            .datagram_counters
            .sent
            .load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(submitted, 2);
        state.tick(&h.link).await.expect("idle tick");
        assert_eq!(
            h.link
                .stream
                .datagram_counters
                .sent
                .load(std::sync::atomic::Ordering::Relaxed),
            submitted
        );
    }

    #[test]
    fn repair_reuses_storage_and_filters_before_delivery_in_wire_order() {
        let budget = Budget::new(0);
        let mut seen = History::default();
        assert!(seen.accept(2, &budget));
        let data = [3, 2, 1, 3, 4]
            .map(|n| (n, Bytes::from(vec![n as u8])))
            .to_vec();
        let storage = data.as_ptr();
        let mut packets = Packets::repaired(data, &mut seen, &budget);
        assert!(matches!(&packets, Packets::Repaired(it) if it.as_slice().as_ptr() == storage));
        assert!(!packets.is_empty());
        assert!(!seen.accept(4, &budget));
        assert!(packets.by_ref().map(|b| b[0]).eq([3, 1, 4]));
        assert!(packets.is_empty());
        assert!(Packets::repaired(vec![(3, Bytes::new())], &mut seen, &budget).is_empty());
    }

    #[tokio::test]
    async fn plain_packets_are_inline_and_an_empty_payload_is_not_a_drop() {
        let peer = super::super::test_support::harness(
            Protocol::Anchor,
            super::super::Options::udp(false),
        )
        .await;
        let link = &peer.link;
        let mut state = UdpState::new(link);
        let event = |data| Event {
            frame: link.bound("PACKET", vec![V::U(7), V::B(data)]),
            native: false,
        };
        let oversized = Bytes::from(vec![0; link.n.max_packet + 1]);
        assert!(matches!(
            state.receive(event(oversized), link).await,
            Err(crate::Error::Protocol(Error::TooLarge))
        ));
        let mut first = state
            .receive(event(Bytes::new()), link)
            .await
            .expect("first");
        assert!(matches!(first, Packets::Single(Some(_))));
        assert!(!first.is_empty());
        assert_eq!(first.next(), Some(Bytes::new()));
        assert!(first.is_empty());
        assert_eq!(first.next(), None);
        assert!(
            state
                .receive(event(Bytes::new()), link)
                .await
                .expect("duplicate")
                .is_empty()
        );
    }

    #[test]
    fn ordinary_udp_does_not_embed_repair_state() {
        eprintln!(
            "UDP state: {} B, negotiated repair extra: {} B",
            size_of::<UdpState>(),
            size_of::<UdpRepair>()
        );
        assert!(size_of::<UdpState>() <= 64);
    }

    #[test]
    fn cancellation_is_only_suppressed_for_a_known_long_path() {
        let sample = |min, rtt| PathSample {
            sent_packets: 4,
            lost_packets: 0,
            rtt: Duration::from_millis(rtt),
            min_rtt: Duration::from_millis(min),
            datagram_mtu: 1200,
        };
        assert!(useful_done(None));
        assert!(useful_done(Some(sample(0, 100))));
        assert!(useful_done(Some(sample(100, 0))));
        assert!(useful_done(Some(PathSample {
            sent_packets: 0,
            ..sample(100, 100)
        })));
        assert!(useful_done(Some(sample(1, 1))));
        assert!(useful_done(Some(sample(31, 100))));
        assert!(!useful_done(Some(sample(32, 32))));
        assert!(!useful_done(Some(sample(100, 150))));
    }

    #[test]
    fn long_paths_space_parity_without_extending_expiry_or_reordering_pages() {
        let pool = passgo_runtime::resources::Pool::client(&Default::default());
        let budget = pool.queue(false);
        let mut q = ParityQueue::default();
        let now = Instant::now();
        q.observe(Some(PathSample {
            sent_packets: 50,
            lost_packets: 1,
            min_rtt: Duration::from_millis(160),
            rtt: Duration::from_millis(200),
            datagram_mtu: 1200,
        }));
        assert!(q.schedule(&budget, 1, 0, &[0], Bytes::new(), now));
        let first = now + Duration::from_millis(15);
        assert_eq!(q.deadline(), Some(first));
        q.observe(None);
        assert!(q.schedule(&budget, 2, 1, &[0], Bytes::new(), now + PARITY_GAP));
        assert!(q.ready(now + Duration::from_millis(10)).is_none());
        assert_eq!(q.ready(first).expect("earlier page").page, 1);
        assert_eq!(q.deadline(), Some(first));
        assert_eq!(q.expire(now + PARITY_GAP * 2 + MAX_LATE), 1);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn stale_parity_releases_shared_storage_even_for_empty_records() {
        let pool = passgo_runtime::resources::Pool::client(&Default::default());
        let budget = pool.queue(false);
        let mut q = ParityQueue::default();
        let now = Instant::now();
        let end = now + PARITY_GAP + MAX_LATE;
        for id in 0..64 {
            assert!(q.schedule(&budget, id, id, &[0], Bytes::new(), now));
        }
        let used = budget.used();
        assert!(used > 0);
        assert!(q.schedule(&budget, 64, 64, &[0], Bytes::new(), now + PARITY_GAP));
        assert_eq!(q.expire(end - Duration::from_nanos(1)), 0);
        assert_eq!(q.expire(end), 64);
        assert!(budget.used() < used);
        assert_eq!(q.ready(end).expect("fresh parity").page, 64);
        assert!(q.ready(end).is_none());
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn delayed_parity_yields_to_pressure_and_done_cancels_only_its_own_page() {
        let pool =
            passgo_runtime::resources::Pool::client(&passgo_runtime::config::ClientResources {
                buffer_bytes: 4 << 20,
                ..Default::default()
            });
        let budget = pool.queue(false);
        let now = Instant::now();
        let mut queue = ParityQueue::default();
        let sources = [Bytes::from_static(b"abc"), Bytes::from_static(b"de")];
        for id in 0..32 {
            assert!(queue.schedule(
                &budget,
                id,
                id * 2,
                &[3, 2],
                parity(&sources).expect("parity"),
                now
            ));
        }
        let pressure = pool
            .queue(false)
            .try_reserve_storage((4 << 20) - budget.used())
            .expect("fill remaining pool");
        assert!(!queue.schedule(
            &budget,
            100,
            200,
            &[3, 2],
            parity(&sources).expect("parity"),
            now
        ));
        drop(pressure);
        queue.done(1);
        queue.done(1);
        queue.done(100);
        assert!(queue.ready(now).is_none());
        assert_eq!(queue.deadline(), Some(now + PARITY_GAP));
        for id in (0..32).filter(|id| *id != 1) {
            let pending = queue.ready(now + PARITY_GAP).expect("due");
            assert_eq!(pending.page, id);
            assert_eq!(pending.bytes, parity(&sources).expect("parity"));
        }
        assert!(queue.deadline().is_none());
        assert_eq!(budget.used(), 0);
    }
}
