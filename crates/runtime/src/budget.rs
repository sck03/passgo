//! One paced, byte-charged scheduler shared by all protocols and address families.
mod adaptive;
mod metrics;
mod pacing;
use pacing::{Pacer, quantum};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, Semaphore, mpsc, oneshot},
    time::{Instant, sleep_until},
};

#[cfg(test)]
const QUANTUM: usize = 1024;
const MAX_WAITERS: usize = 256;
const WEIGHTS: [usize; 4] = [1, 2, 4, 4];

fn bulk_limit(rate: u64, permille: u64) -> u64 {
    if rate == 0 {
        0
    } else {
        ((rate as u128 * permille as u128 / 1000) as u64).max(1)
    }
}

/// A local payer is shared, not allocated for every payload or control record.
pub fn local_owner() -> Arc<str> {
    static OWNER: std::sync::LazyLock<Arc<str>> = std::sync::LazyLock::new(|| Arc::from("local"));
    Arc::clone(&OWNER)
}

#[derive(Clone, Copy)]
pub enum Traffic {
    Bulk,
    Normal,
    Interactive,
    Control,
}
impl From<passgo_protocol::quota::Class> for Traffic {
    fn from(class: passgo_protocol::quota::Class) -> Self {
        match class {
            passgo_protocol::quota::Class::Bulk => Self::Bulk,
            passgo_protocol::quota::Class::Normal => Self::Normal,
            passgo_protocol::quota::Class::Interactive => Self::Interactive,
        }
    }
}
struct Job {
    owner: Arc<str>,
    class: usize,
    remaining: usize,
    done: oneshot::Sender<()>,
}
struct Device {
    owner: Arc<str>,
    queues: [VecDeque<Job>; 4],
    deficit: [usize; 4],
    cursor: usize,
    bulk_deferred: bool,
}
#[derive(Default)]
struct Schedule(VecDeque<Device>);
impl Schedule {
    fn prune(&mut self) {
        for device in &mut self.0 {
            for queue in &mut device.queues {
                queue.retain(|job| !job.done.is_closed());
            }
        }
        self.0.retain(|d| d.queues.iter().any(|q| !q.is_empty()));
    }
    fn push(&mut self, job: Job) {
        self.prune();
        if let Some(device) = self.0.iter_mut().find(|d| d.owner == job.owner) {
            device.queues[job.class].push_back(job);
        } else {
            let mut device = Device {
                owner: job.owner.clone(),
                queues: std::array::from_fn(|_| VecDeque::new()),
                deficit: [0; 4],
                cursor: 0,
                bulk_deferred: false,
            };
            device.queues[job.class].push_back(job);
            self.0.push_back(device);
        }
    }
    #[cfg(test)]
    fn charge(&mut self, bulk_allowed: bool) -> (usize, bool) {
        self.charge_with_quantum(bulk_allowed, QUANTUM)
    }
    fn charge_with_quantum(&mut self, bulk_allowed: bool, quantum: usize) -> (usize, bool) {
        // Canceled middle entries are removed on insertion or when reaching the
        // head. Do not scan every waiting job for each service turn.
        for device in &mut self.0 {
            for queue in &mut device.queues {
                while queue.front().is_some_and(|job| job.done.is_closed()) {
                    queue.pop_front();
                }
            }
        }
        self.0
            .retain(|device| device.queues.iter().any(|queue| !queue.is_empty()));
        if !bulk_allowed {
            let Some(index) = self
                .0
                .iter()
                .position(|d| d.queues[1..].iter().any(|q| !q.is_empty()))
            else {
                return (0, false);
            };
            self.0.rotate_left(index);
        }
        let Some(mut device) = self.0.pop_front() else {
            return (0, false);
        };
        // Rotate devices every byte quantum. Opening more streams or requesting
        // interactive priority cannot increase a device's share of the exit.
        loop {
            // When a bulk turn was skipped, resume it as soon as its own
            // clock permits. Keep the other classes' place in the rotation.
            let resume = bulk_allowed && device.bulk_deferred && !device.queues[0].is_empty();
            let i = if resume { 0 } else { device.cursor };
            let queue = &mut device.queues[i];
            if i == 0 {
                device.bulk_deferred = !bulk_allowed && !queue.is_empty();
            }
            if queue.is_empty() || i == 0 && !bulk_allowed {
                device.deficit[i] = 0;
                device.cursor = (i + 1) % 4;
                continue;
            }
            if device.deficit[i] == 0 {
                device.deficit[i] = WEIGHTS[i] * quantum;
            }
            let mut job = queue.pop_front().expect("nonempty queue");
            let n = job.remaining.min(quantum).min(device.deficit[i]);
            device.deficit[i] -= n;
            job.remaining -= n;
            if job.remaining == 0 {
                let _ = job.done.send(());
            } else {
                queue.push_back(job);
            }
            if device.deficit[i] == 0 || queue.is_empty() {
                device.deficit[i] = 0;
                if !resume {
                    device.cursor = (i + 1) % 4;
                }
            }
            if device.queues.iter().any(|q| !q.is_empty()) {
                self.0.push_back(device);
            }
            return (n, i == 0);
        }
    }
}

pub struct Budget {
    resources: OnceLock<Arc<crate::resources::Pool>>,
    memory: Arc<crate::memory::Pool>,
    metrics: metrics::Metrics,
    rate: Arc<AtomicU64>,
    pub charged: Arc<AtomicU64>,
    changed: Arc<Notify>,
    slots: Semaphore,
    sender: OnceLock<mpsc::Sender<Job>>,
    bulk_rate: Arc<AtomicU64>,
    adaptive: Mutex<adaptive::Controller>,
    adaptive_network: AtomicU64,
}
impl Budget {
    pub fn new(rate: u64) -> Arc<Self> {
        Arc::new(Self {
            resources: OnceLock::new(),
            memory: crate::memory::Pool::new(),
            metrics: metrics::Metrics::default(),
            rate: Arc::new(AtomicU64::new(rate)),
            charged: Arc::new(AtomicU64::new(0)),
            changed: Arc::new(Notify::new()),
            slots: Semaphore::new(MAX_WAITERS),
            sender: OnceLock::new(),
            bulk_rate: Arc::new(AtomicU64::new(rate)),
            adaptive: Mutex::new(adaptive::Controller::default()),
            adaptive_network: AtomicU64::new(0),
        })
    }
    pub fn set_rate(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
        self.publish_bulk_rate(self.adaptive.lock().expect("adaptive budget").permille);
    }
    pub fn bind_resources(&self, resources: Arc<crate::resources::Pool>) {
        self.resources
            .set(resources)
            .unwrap_or_else(|_| panic!("one resource owner per budget"));
    }
    pub fn window_reservation(&self) -> Option<crate::resources::WindowReservation> {
        self.resources.get().map(|pool| pool.window())
    }
    pub fn buffer(&self) -> crate::memory::Buffer {
        self.memory.take()
    }
    #[cfg(any(feature = "client", test))]
    pub fn memory_view(&self) -> passgo_control::MemoryView {
        self.memory.view()
    }
    #[cfg(any(feature = "client", test))]
    pub fn trim_memory(&self) {
        self.memory.trim();
    }
    pub fn set_memory_active(&self, active: bool) {
        self.memory.set_active(active);
    }
    #[cfg(any(feature = "client", test))]
    pub fn memory_pressure(&self, level: u8) {
        self.memory.pressure(level);
    }
    #[cfg(any(feature = "client", test))]
    pub fn under_memory_pressure(&self) -> bool {
        self.memory.retention_suppressed()
    }
    /// Generation zero disables sampling. Serialize resets and rate publication
    /// with observations, including completions of old, still draining streams.
    pub fn set_adaptive(&self, enabled: bool, generation: u64) {
        let network = if enabled { generation } else { 0 };
        let mut controller = self.adaptive.lock().expect("adaptive budget");
        if self.adaptive_network.swap(network, Ordering::AcqRel) != network {
            *controller = adaptive::Controller::default();
            controller.enable(network != 0);
            self.publish_bulk_rate(controller.permille);
        }
    }
    pub fn bulk_bytes_per_second(&self) -> u64 {
        self.bulk_rate.load(Ordering::Relaxed)
    }
    fn publish_bulk_rate(&self, factor: u64) {
        self.bulk_rate.store(
            bulk_limit(self.rate.load(Ordering::Relaxed), factor),
            Ordering::Relaxed,
        );
        self.changed.notify_one();
    }
    pub fn observe_path(
        &self,
        generation: u64,
        elapsed: Duration,
        sample: impl FnOnce() -> Option<passgo_protocol::folio::PathSample>,
    ) {
        if generation == 0 || self.adaptive_network.load(Ordering::Acquire) != generation {
            return;
        }
        let Some(path) = sample() else { return };
        let mut controller = self.adaptive.lock().expect("adaptive budget");
        if self.adaptive_network.load(Ordering::Relaxed) == generation
            && controller.observe_path(elapsed, Some(path), std::time::Instant::now())
        {
            self.publish_bulk_rate(controller.permille);
        }
    }
    fn sender(&self) -> &mpsc::Sender<Job> {
        self.sender.get_or_init(|| {
            let (tx, mut rx) = mpsc::channel::<Job>(MAX_WAITERS);
            let (rate, charged, changed) = (
                self.rate.clone(),
                self.charged.clone(),
                self.changed.clone(),
            );
            let bulk_rate = self.bulk_rate.clone();
            // Created only inside an async acquisition; constructing a Client does
            // not require a runtime. The task exits when the owning Budget drops.
            tokio::spawn(async move {
                let mut schedule = Schedule::default();
                let mut total = Pacer::new(Instant::now());
                let mut bulk = Pacer::new(Instant::now());
                let mut turns = 0;
                loop {
                    if schedule.0.is_empty() {
                        let Some(job) = rx.recv().await else { break };
                        schedule.push(job);
                    }
                    // Admit competing devices even when a large transfer has
                    // already earned enough credit to complete several frames.
                    for _ in 0..8 {
                        let Ok(job) = rx.try_recv() else { break };
                        schedule.push(job);
                    }
                    let now = Instant::now();
                    let limit = rate.load(Ordering::Relaxed);
                    let bulk_limit = bulk_rate.load(Ordering::Relaxed);
                    let mut wait = total.refresh(now, limit);
                    let bulk_wait = bulk.refresh(now, bulk_limit);
                    let bulk_allowed = bulk_limit >= limit || bulk_wait.is_zero();
                    if !bulk_allowed
                        && !schedule
                            .0
                            .iter()
                            .any(|d| d.queues[1..].iter().any(|q| !q.is_empty()))
                    {
                        wait = wait.max(bulk_wait);
                    }
                    if !wait.is_zero() {
                        turns = 0;
                        tokio::select! {
                            job = rx.recv() => match job {
                                Some(job) => schedule.push(job),
                                None => break,
                            },
                            _ = changed.notified() => {},
                            _ = sleep_until(now + wait) => {},
                        }
                        continue;
                    }
                    // Use the same byte quantum across classes while bulk traffic
                    // is competing, including turns skipped for its slower clock.
                    let competing =
                        bulk_limit < limit && schedule.0.iter().any(|d| !d.queues[0].is_empty());
                    let chunk = quantum(if competing { bulk_limit } else { limit });
                    let (n, is_bulk) = schedule.charge_with_quantum(bulk_allowed, chunk);
                    if n != 0 {
                        total.charge(n);
                        if is_bulk {
                            bulk.charge(n);
                        }
                        charged.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    turns += 1;
                    if turns == 32 {
                        tokio::task::yield_now().await;
                        turns = 0;
                    }
                }
            });
            tx
        })
    }
    pub async fn acquire(&self, n: usize) {
        self.acquire_for(n, local_owner(), Traffic::Normal).await;
    }
    pub async fn acquire_for(&self, n: usize, owner: Arc<str>, class: Traffic) {
        if n == 0 {
            return;
        }
        let _wait = self.wait_for_budget();
        let _slot = self.slots.acquire().await.expect("budget stays open");
        let (done, wait) = oneshot::channel();
        if self
            .sender()
            .send(Job {
                owner,
                class: class as usize,
                remaining: n,
                done,
            })
            .await
            .is_ok()
        {
            let _ = wait.await;
        }
        // Dropping the receiver cancels the unscheduled remainder. No global
        // lock is held during pacing, transport backpressure, or socket I/O.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_payments_share_one_backing_allocation() {
        // Keep all handles live: an allocator cannot recycle a freed address.
        // Measures owner storage only, not whole-transfer allocations or speed.
        let distinct = |owners: Vec<Arc<str>>| {
            owners
                .iter()
                .map(|s| s.as_ptr())
                .collect::<std::collections::HashSet<_>>()
                .len()
        };
        assert_eq!(
            distinct((0..1024).map(|_| Arc::from("local")).collect()),
            1024
        );
        assert_eq!(distinct((0..1024).map(|_| local_owner()).collect()), 1);
    }
    fn job(owner: &str, class: Traffic, bytes: usize) -> (Job, oneshot::Receiver<()>) {
        let (done, wait) = oneshot::channel();
        (
            Job {
                owner: Arc::from(owner),
                class: class as usize,
                remaining: bytes,
                done,
            },
            wait,
        )
    }
    #[test]
    fn device_fairness_priority_and_cancellation() {
        let mut s = Schedule::default();
        let (a, _a) = job("a", Traffic::Bulk, 16 * QUANTUM);
        let (b, _b) = job("a", Traffic::Interactive, 16 * QUANTUM);
        let (c, _c) = job("b", Traffic::Normal, 32 * QUANTUM);
        s.push(a);
        s.push(b);
        s.push(c);
        for _ in 0..10 {
            assert_eq!(s.charge(true).0, QUANTUM);
        }
        let a = s.0.iter().find(|d| d.owner.as_ref() == "a").expect("a");
        assert_eq!(a.queues[0][0].remaining, 15 * QUANTUM);
        assert_eq!(a.queues[2][0].remaining, 12 * QUANTUM);
        let b = s.0.iter().find(|d| d.owner.as_ref() == "b").expect("b");
        assert_eq!(b.queues[1][0].remaining, 27 * QUANTUM);
        let (cancelled, wait) = job("cancel", Traffic::Control, QUANTUM);
        s.push(cancelled);
        drop(wait);
        s.prune();
        assert_eq!(s.0.len(), 2);
    }
    #[tokio::test(start_paused = true)]
    async fn earned_credit_does_not_wait_for_another_timer_tick() {
        let budget = Budget::new(100_000_000);
        budget.acquire(1).await;
        tokio::time::advance(Duration::from_micros(10)).await;
        let now = Instant::now();
        budget.acquire(1).await;
        assert_eq!(now.elapsed(), Duration::ZERO);
        assert_eq!(budget.charged.load(Ordering::Relaxed), 2);
    }
    #[tokio::test(start_paused = true)]
    async fn pacing_rate_update_and_cancel_do_not_leak_budget() {
        let budget = Budget::new(1000);
        let start = Instant::now();
        budget.acquire(1000).await;
        assert_eq!(start.elapsed(), Duration::from_millis(950));
        // Drop a request before its first turn. It must not consume a byte.
        assert!(
            tokio::time::timeout(Duration::from_millis(10), budget.acquire(65536))
                .await
                .is_err()
        );
        budget.set_rate(2000);
        budget.acquire(100).await;
        assert_eq!(start.elapsed(), Duration::from_millis(980));
        assert_eq!(budget.charged.load(Ordering::Relaxed), 1100);
        budget.set_rate(0);
        budget.acquire(8192).await;
        assert_eq!(start.elapsed(), Duration::from_millis(980));
    }
    #[test]
    fn network_change_clears_backoff_and_skips_stale_or_disabled_samples() {
        let budget = Budget::new(10_000);
        let unexpected = || panic!("sampled an inactive path");
        budget.observe_path(1, Duration::ZERO, unexpected);
        budget.set_adaptive(true, 1);
        budget.adaptive.lock().expect("controller").permille = 400;
        budget.set_rate(10_000);
        budget.set_adaptive(true, 1);
        assert_eq!(budget.bulk_bytes_per_second(), 4000);
        budget.set_adaptive(true, 2);
        budget.observe_path(1, Duration::ZERO, unexpected);
        budget.observe_path(2, Duration::ZERO, || None);
        assert_eq!(budget.bulk_bytes_per_second(), 10_000);
        budget.set_adaptive(false, 2);
        budget.observe_path(2, Duration::ZERO, unexpected);
    }
    #[tokio::test(start_paused = true)]
    async fn bulk_backoff_keeps_control_service_and_shared_total_budget() {
        let budget = Budget::new(1024);
        budget.set_adaptive(true, 1);
        {
            let mut c = budget.adaptive.lock().expect("controller");
            c.permille = 100;
        }
        budget.set_rate(1024);
        assert_eq!(budget.bulk_bytes_per_second(), 102);
        budget
            .acquire_for(1024, Arc::from("a"), Traffic::Bulk)
            .await;
        let start = Instant::now();
        let bulk = tokio::spawn({
            let budget = budget.clone();
            async move {
                budget
                    .acquire_for(1024, Arc::from("a"), Traffic::Bulk)
                    .await;
            }
        });
        budget
            .acquire_for(1024, Arc::from("a"), Traffic::Control)
            .await;
        assert!(
            (Duration::from_millis(940)..=Duration::from_millis(1100)).contains(&start.elapsed())
        );
        assert!(!bulk.is_finished());
        bulk.await.expect("bulk");
        assert!(
            (Duration::from_millis(9900)..=Duration::from_millis(10300)).contains(&start.elapsed()),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(budget.charged.load(Ordering::Relaxed), 3072);
    }
}
