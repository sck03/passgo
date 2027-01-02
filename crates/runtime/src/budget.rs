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
    sync::{Notify, oneshot},
    time::{Instant, sleep_until},
};

#[cfg(test)]
const QUANTUM: usize = 1024;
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
struct Schedule {
    devices: VecDeque<Device>,
    total: Pacer,
    bulk: Pacer,
}
impl Default for Schedule {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            devices: VecDeque::new(),
            total: Pacer::new(now),
            bulk: Pacer::new(now),
        }
    }
}
// A payment is part of the live flow/handshake's prepaid task metadata.
// The caller cannot enqueue more work while awaiting its own payment. Dropping
// the future unlinks its job even when the exit is asleep at a very low rate.
struct Payment<'a> {
    schedule: &'a Mutex<Schedule>,
    wait: oneshot::Receiver<()>,
    paid: bool,
}
impl Drop for Payment<'_> {
    fn drop(&mut self) {
        if !self.paid {
            let mut schedule = self.schedule.lock().expect("exit scheduler");
            self.wait.close();
            schedule.prune();
        }
    }
}
impl Schedule {
    /// A complete uncontested turn needs neither a job allocation nor a wakeup.
    /// Use the same two service clocks as the driver, under the same lock.
    fn pay_now(&mut self, n: usize, class: Traffic, rate: u64, bulk_rate: u64) -> bool {
        let bulk = matches!(class, Traffic::Bulk);
        let turn = quantum(if bulk { rate.min(bulk_rate) } else { rate });
        if !self.devices.is_empty() || n > turn {
            return false;
        }
        let now = Instant::now();
        let wait = self.total.refresh(now, rate);
        let bulk_wait = self.bulk.refresh(now, bulk_rate);
        if !wait.is_zero() || bulk && bulk_rate < rate && !bulk_wait.is_zero() {
            return false;
        }
        self.total.charge(n);
        if bulk {
            self.bulk.charge(n);
        }
        true
    }
    fn prune(&mut self) {
        for device in &mut self.devices {
            for queue in &mut device.queues {
                queue.retain(|job| !job.done.is_closed());
            }
        }
        self.devices
            .retain(|d| d.queues.iter().any(|q| !q.is_empty()));
    }
    fn push(&mut self, job: Job) {
        if let Some(device) = self.devices.iter_mut().find(|d| d.owner == job.owner) {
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
            self.devices.push_back(device);
        }
    }
    #[cfg(test)]
    fn charge(&mut self, bulk_allowed: bool) -> (usize, bool) {
        self.charge_with_quantum(bulk_allowed, QUANTUM)
    }
    fn charge_with_quantum(&mut self, bulk_allowed: bool, quantum: usize) -> (usize, bool) {
        if !bulk_allowed {
            let Some(index) = self
                .devices
                .iter()
                .position(|d| d.queues[1..].iter().any(|q| !q.is_empty()))
            else {
                return (0, false);
            };
            self.devices.rotate_left(index);
        }
        let Some(mut device) = self.devices.pop_front() else {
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
                self.devices.push_back(device);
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
    schedule: Arc<Mutex<Schedule>>,
    driver: OnceLock<tokio::task::JoinHandle<()>>,
    bulk_rate: Arc<AtomicU64>,
    adaptive: Mutex<adaptive::Controller>,
    adaptive_network: AtomicU64,
}
impl Drop for Budget {
    fn drop(&mut self) {
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }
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
            schedule: Default::default(),
            driver: OnceLock::new(),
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
    pub fn queue_budget(&self) -> crate::resources::QueueBudget {
        self.resources
            .get_or_init(|| crate::resources::Pool::client(&Default::default()))
            .queue(false)
    }
    pub fn activate_datagrams(&self, stream: &passgo_transport::Stream) {
        if stream.native_limit() == 0 {
            return;
        }
        if let Some(pool) = self.resources.get() {
            stream.activate_with_budget(pool.queue(false).datagram_budget());
        } else {
            stream.activate_datagrams();
        }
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
    fn start_driver(&self) {
        self.driver.get_or_init(|| {
            let (rate, charged, changed) = (
                self.rate.clone(),
                self.charged.clone(),
                self.changed.clone(),
            );
            let bulk_rate = self.bulk_rate.clone();
            let queue = self.schedule.clone();
            tokio::spawn(async move {
                let mut turns = 0;
                loop {
                    let (idle, now, wait) = {
                        let mut schedule = queue.lock().expect("exit scheduler");
                        let now = Instant::now();
                        let limit = rate.load(Ordering::Relaxed);
                        let bulk_limit = bulk_rate.load(Ordering::Relaxed);
                        let mut wait = schedule.total.refresh(now, limit);
                        let bulk_wait = schedule.bulk.refresh(now, bulk_limit);
                        let bulk_allowed = bulk_limit >= limit || bulk_wait.is_zero();
                        let idle = schedule.devices.is_empty();
                        if !idle {
                            if !bulk_allowed
                                && !schedule
                                    .devices
                                    .iter()
                                    .any(|d| d.queues[1..].iter().any(|q| !q.is_empty()))
                            {
                                wait = wait.max(bulk_wait);
                            }
                            if wait.is_zero() {
                                let competing = bulk_limit < limit
                                    && schedule.devices.iter().any(|d| !d.queues[0].is_empty());
                                let chunk = quantum(if competing { bulk_limit } else { limit });
                                let (n, is_bulk) =
                                    schedule.charge_with_quantum(bulk_allowed, chunk);
                                schedule.total.charge(n);
                                if is_bulk {
                                    schedule.bulk.charge(n);
                                }
                                charged.fetch_add(n as u64, Ordering::Relaxed);
                            }
                        }
                        (idle, now, wait)
                    };
                    if idle {
                        turns = 0;
                        changed.notified().await;
                    } else if !wait.is_zero() {
                        turns = 0;
                        tokio::select! {
                            _ = changed.notified() => {},
                            _ = sleep_until(now + wait) => {},
                        }
                    } else {
                        turns += 1;
                        if turns == 32 {
                            tokio::task::yield_now().await;
                            turns = 0;
                        }
                    }
                }
            })
        });
    }
    pub async fn acquire(&self, n: usize) {
        self.acquire_for(n, local_owner(), Traffic::Normal).await;
    }
    pub async fn acquire_for(&self, n: usize, owner: Arc<str>, class: Traffic) {
        if n == 0 {
            return;
        }
        if self.rate.load(Ordering::Relaxed) == 0 {
            self.charged.fetch_add(n as u64, Ordering::Relaxed);
            return;
        }
        let _wait = self.wait_for_budget();
        let wait = {
            let mut schedule = self.schedule.lock().expect("exit scheduler");
            if schedule.pay_now(
                n,
                class,
                self.rate.load(Ordering::Relaxed),
                self.bulk_rate.load(Ordering::Relaxed),
            ) {
                self.charged.fetch_add(n as u64, Ordering::Relaxed);
                return;
            }
            let (done, wait) = oneshot::channel();
            schedule.push(Job {
                owner,
                class: class as usize,
                remaining: n,
                done,
            });
            wait
        };
        self.start_driver();
        let mut payment = Payment {
            schedule: &self.schedule,
            wait,
            paid: false,
        };
        self.changed.notify_one();
        payment.paid = (&mut payment.wait).await.is_ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn payments_follow_active_tasks_and_cancel_without_waiting_for_credit() {
        let budget = Budget::new(1);
        let mut pending = tokio::task::JoinSet::new();
        for _ in 0..512 {
            let budget = budget.clone();
            pending.spawn(async move { budget.acquire(1024).await });
        }
        while budget.metrics().pending_jobs < 512 {
            tokio::task::yield_now().await;
        }
        let before = Instant::now();
        pending.shutdown().await;
        assert_eq!(budget.metrics().pending_jobs, 0);
        assert_eq!(before.elapsed(), Duration::ZERO);
        budget.set_rate(0);
        budget.acquire(100).await;
        assert!(budget.charged.load(Ordering::Relaxed) >= 100);
    }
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
        let a = s
            .devices
            .iter()
            .find(|d| d.owner.as_ref() == "a")
            .expect("a");
        assert_eq!(a.queues[0][0].remaining, 15 * QUANTUM);
        assert_eq!(a.queues[2][0].remaining, 12 * QUANTUM);
        let b = s
            .devices
            .iter()
            .find(|d| d.owner.as_ref() == "b")
            .expect("b");
        assert_eq!(b.queues[1][0].remaining, 27 * QUANTUM);
        let (cancelled, wait) = job("cancel", Traffic::Control, QUANTUM);
        s.push(cancelled);
        drop(wait);
        s.prune();
        assert_eq!(s.devices.len(), 2);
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
        assert!(budget.driver.get().is_none());
    }
    #[tokio::test(start_paused = true)]
    async fn fast_payment_shares_debt_and_never_overtakes_waiting_peers() {
        let mut s = Schedule::default();
        assert!(s.pay_now(5, Traffic::Bulk, 1000, 100));
        assert!(!s.pay_now(1, Traffic::Control, 1000, 100));
        tokio::time::advance(Duration::from_millis(5)).await;
        assert!(!s.pay_now(1, Traffic::Bulk, 1000, 100));
        assert!(s.pay_now(1, Traffic::Control, 1000, 100));
        let (job, mut ack) = job("other", Traffic::Normal, 5);
        s.push(job);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!s.pay_now(1, Traffic::Interactive, 1000, 100));
        assert_eq!(s.charge(true), (5, false));
        assert!(ack.try_recv().is_ok());
        assert!(!s.pay_now(quantum(1000) + 1, Traffic::Normal, 1000, 100));
        assert!(s.pay_now(5, Traffic::Bulk, 1000, 100));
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
