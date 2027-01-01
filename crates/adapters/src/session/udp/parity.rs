//! One reservation follows a Folio UDP page from the first symbol through
//! its optional delayed submission. No queue work exists between pages.

use super::{Link, MAX_LATE, PARITY_GAP, repair_gap, send_repair};
use crate::Result;
use bytes::Bytes;
use passgo_protocol::folio::{PathSample, fold_parity};
use passgo_runtime::resources::{QueueBudget, QueueLease};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

struct Accumulator {
    bytes: Bytes,
    storage: QueueLease,
}

pub(super) struct Pending {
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
    pub(super) async fn send(self, link: &Link) -> bool {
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
pub(super) struct ParityQueue {
    open: Option<Accumulator>,
    entries: VecDeque<Pending>,
    gap: Duration,
}
impl ParityQueue {
    pub(super) fn observe(&mut self, sample: Option<PathSample>) {
        self.gap = repair_gap(sample, PARITY_GAP);
    }
    fn reclaim(&mut self) {
        if self.entries.len() < self.entries.capacity() / 4 {
            self.entries.shrink_to_fit();
        }
    }
    pub(super) fn expire(&mut self, now: Instant) -> usize {
        let before = self.entries.len();
        while self.entries.pop_front_if(|p| now >= p.expires).is_some() {}
        self.reclaim();
        before - self.entries.len()
    }
    /// Start coding only at the first symbol. A missed reservation abandons
    /// this page, never just a prefix of the XOR. Originals and SEAL continue.
    pub(super) fn symbol(
        &mut self,
        budget: &QueueBudget,
        index: usize,
        data: Bytes,
        eligible: impl FnOnce() -> bool,
    ) -> Result<()> {
        if index == 0 {
            debug_assert!(self.open.is_none());
            if eligible() {
                // Charge the delayed queue slot and its allocation overhead
                // up front, including for an empty source.
                let metadata = std::mem::size_of::<Pending>() * 4;
                if let Ok(storage) = budget.try_reserve(data.len() + metadata) {
                    self.open = Some(Accumulator {
                        bytes: data,
                        storage,
                    });
                }
            }
        } else if let Some(mut open) = self.open.take() {
            let growth = data.len().saturating_sub(open.bytes.len());
            if growth != 0 && open.storage.resize(open.storage.bytes() + growth).is_err() {
                return Ok(());
            }
            open.bytes = fold_parity(open.bytes, data)?;
            self.open = Some(open);
        }
        Ok(())
    }

    pub(super) fn schedule(&mut self, page: u64, base: u64, lengths: &[u16], now: Instant) -> bool {
        let Some(Accumulator { bytes, storage }) = self.open.take() else {
            return false;
        };
        if lengths.is_empty()
            || lengths.len() > 8
            || lengths.iter().copied().max().map(usize::from) != Some(bytes.len())
        {
            return false;
        }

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
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.entries.front().map(|p| p.due)
    }
    pub(super) fn ready(&mut self, now: Instant) -> Option<Pending> {
        let ready = self.entries.pop_front_if(|p| p.due <= now);
        self.reclaim();
        ready
    }
    pub(super) fn done(&mut self, id: u64) {
        if let Some(index) = self.entries.iter().position(|p| p.page == id) {
            self.entries.remove(index);
            self.reclaim();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use passgo_protocol::folio::parity;

    fn empty(
        q: &mut ParityQueue,
        budget: &QueueBudget,
        page: u64,
        base: u64,
        now: Instant,
    ) -> bool {
        q.symbol(budget, 0, Bytes::new(), || true)
            .expect("queue empty page");
        q.schedule(page, base, &[0], now)
    }

    #[test]
    fn suppressed_page_cannot_start_in_the_middle_or_leak_into_the_next_page() {
        let pool = passgo_runtime::resources::Pool::client(&Default::default());
        let budget = pool.queue(false);
        let mut q = ParityQueue::default();
        let now = Instant::now();
        q.symbol(&budget, 0, Bytes::from_static(b"lost"), || false)
            .expect("skip first symbol");
        q.symbol(&budget, 1, Bytes::from_static(b"tail"), || {
            panic!("mid-page restart")
        })
        .expect("ignore unfinished suffix");
        assert!(!q.schedule(0, 0, &[4, 4], now));
        assert!(q.deadline().is_none());
        assert_eq!(budget.used(), 0);
        assert!(empty(&mut q, &budget, 1, 2, now));
        let pending = q.ready(now + PARITY_GAP).expect("next empty repair");
        assert!(pending.bytes.is_empty());
        assert!(budget.used() > 0);
        drop(pending);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn active_page_and_delayed_row_share_one_growing_reservation() {
        let pool = passgo_runtime::resources::Pool::client(&Default::default());
        let budget = pool.queue(false);
        let mut q = ParityQueue::default();
        let now = Instant::now();
        let sources = [
            Bytes::new(),
            Bytes::from_static(b"abcde"),
            Bytes::from_static(b"yz"),
        ];
        q.symbol(&budget, 0, sources[0].clone(), || true)
            .expect("begin charged page");
        let base = budget.used();
        assert!(base > 0);
        for (i, data) in sources.iter().enumerate().skip(1) {
            q.symbol(&budget, i, data.clone(), || panic!("second reservation"))
                .expect("fold next symbol");
            assert_eq!(budget.used(), base + 5);
        }
        assert!(q.schedule(0, 0, &[0, 5, 2], now));
        assert_eq!(budget.peak(), base + 5);
        let pending = q.ready(now + PARITY_GAP).expect("scheduled page");
        assert_eq!(pending.bytes, parity(&sources).expect("expected parity"));
        assert_eq!(budget.used(), base + 5);
        drop(pending);
        assert_eq!(budget.used(), 0);
        q.symbol(&budget, 0, Bytes::new(), || true)
            .expect("begin next page");
        assert_eq!(budget.used(), base);
        drop(q);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn failed_growth_releases_partial_page_and_waits_for_a_new_base() {
        let pool =
            passgo_runtime::resources::Pool::client(&passgo_runtime::config::ClientResources {
                buffer_bytes: 4 << 20,
                ..Default::default()
            });
        let budget = pool.queue(false);
        let mut q = ParityQueue::default();
        let now = Instant::now();
        q.symbol(&budget, 0, Bytes::from_static(b"a"), || true)
            .expect("start one-byte page");
        let held = budget.used();
        assert!(held > 0);
        let load = pool
            .queue(false)
            .try_reserve_storage((4 << 20) - held)
            .expect("fill remaining shared storage");
        q.symbol(&budget, 1, Bytes::from_static(b"more"), || true)
            .expect("decline optional growth");
        assert_eq!(budget.used(), 0);
        drop(load);
        q.symbol(&budget, 2, Bytes::from_static(b"last"), || true)
            .expect("skip final symbol");
        assert!(!q.schedule(0, 0, &[1, 4, 4], now));
        assert!(empty(&mut q, &budget, 1, 3, now));
        q.done(1);
        assert_eq!(budget.used(), 0);
        assert!(q.deadline().is_none());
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
        assert!(empty(&mut q, &budget, 1, 0, now));
        let first = now + Duration::from_millis(15);
        assert_eq!(q.deadline(), Some(first));
        q.observe(None);
        assert!(empty(&mut q, &budget, 2, 1, now + PARITY_GAP));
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
            assert!(empty(&mut q, &budget, id, id, now));
        }
        let used = budget.used();
        assert!(used > 0);
        assert!(empty(&mut q, &budget, 64, 64, now + PARITY_GAP));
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
        let mut schedule = |id| {
            for (index, symbol) in sources.iter().enumerate() {
                queue
                    .symbol(&budget, index, symbol.clone(), || true)
                    .expect("accumulate page");
            }
            queue.schedule(id, id * 2, &[3, 2], now)
        };
        for id in 0..32 {
            assert!(schedule(id));
        }
        let pressure = pool
            .queue(false)
            .try_reserve_storage((4 << 20) - budget.used())
            .expect("fill remaining pool");
        assert!(!schedule(100));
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
