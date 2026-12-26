//! Bounded reconstructible values with fixed expiry and invalidation of in-flight preparation.
use std::{
    borrow::Borrow,
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, Weak},
    time::{Duration, Instant},
};

struct Entry<K, V> {
    key: K,
    value: V,
    bytes: usize,
    until: Instant,
}
struct State<K, V> {
    entries: VecDeque<Entry<K, V>>,
    generation: u64,
    worker: bool,
    suppressed: Option<Instant>,
}
struct Wake {
    closed: Mutex<bool>,
    changed: Condvar,
}
pub(crate) struct Cache<K, V> {
    state: Arc<Mutex<State<K, V>>>,
    wake: Arc<Wake>,
    items: usize,
    bytes: usize,
    ttl: Duration,
}
impl<K: Eq + Send + 'static, V: Clone + Send + 'static> Cache<K, V> {
    pub(crate) fn new(items: usize, bytes: usize, ttl: Duration) -> Self {
        assert!(items > 0);
        Self {
            state: Arc::new(Mutex::new(State {
                entries: VecDeque::new(),
                generation: 0,
                worker: false,
                suppressed: None,
            })),
            wake: Arc::new(Wake {
                closed: Mutex::new(false),
                changed: Condvar::new(),
            }),
            items,
            bytes,
            ttl,
        }
    }
    pub(crate) fn generation(&self) -> u64 {
        self.state.lock().expect("cache").generation
    }
    pub(crate) fn get<Q: Eq + ?Sized>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let mut state = self.state.lock().expect("cache");
        state.entries.retain(|entry| entry.until > Instant::now());
        state
            .entries
            .iter()
            .find(|entry| entry.key.borrow() == key)
            .map(|entry| entry.value.clone())
    }
    pub(crate) fn clear(&self) {
        let mut state = self.state.lock().expect("cache");
        state.entries.clear();
        state.generation = state.generation.wrapping_add(1);
        self.wake.changed.notify_one();
    }
    #[cfg(any(feature = "client", test))]
    pub(crate) fn suppress(&self, duration: Duration) {
        let mut state = self.state.lock().expect("cache");
        if !duration.is_zero() {
            state.entries.clear();
            state.generation = state.generation.wrapping_add(1);
        }
        state.suppressed = (!duration.is_zero()).then(|| Instant::now() + duration);
        self.wake.changed.notify_one();
    }
    pub(crate) fn insert(&self, key: K, value: V, bytes: usize, generation: u64) {
        let start = {
            let mut state = self.state.lock().expect("cache");
            if generation != state.generation
                || bytes > self.bytes
                || state.suppressed.is_some_and(|until| until > Instant::now())
            {
                return;
            }
            state
                .entries
                .retain(|entry| entry.key != key && entry.until > Instant::now());
            while state.entries.len() >= self.items
                || state
                    .entries
                    .iter()
                    .map(|entry| entry.bytes)
                    .sum::<usize>()
                    .saturating_add(bytes)
                    > self.bytes
            {
                state.entries.pop_front();
            }
            state.entries.push_back(Entry {
                key,
                value,
                bytes,
                until: Instant::now() + self.ttl,
            });
            let start = !state.worker;
            state.worker = true;
            start
        };
        self.wake.changed.notify_one();
        if start {
            let state = Arc::downgrade(&self.state);
            let wake = self.wake.clone();
            // One transient expiry worker per cache, never one thread per entry.
            // It holds no cached values while parked and exits when empty or dropped.
            if std::thread::Builder::new()
                .name("passgo-cache".into())
                .stack_size(128 * 1024)
                .spawn(move || expire(state, wake))
                .is_err()
            {
                let mut state = self.state.lock().expect("cache");
                state.entries.clear();
                state.worker = false;
            }
        }
    }
}
fn expire<K, V>(state: Weak<Mutex<State<K, V>>>, wake: Arc<Wake>) {
    loop {
        let Some(shared) = state.upgrade() else {
            return;
        };
        let deadline = {
            let mut state = shared.lock().expect("cache");
            state.entries.retain(|entry| entry.until > Instant::now());
            let Some(deadline) = state.entries.iter().map(|entry| entry.until).min() else {
                state.worker = false;
                return;
            };
            deadline
        };
        drop(shared);
        let closed = wake.closed.lock().expect("cache wake");
        if *closed {
            return;
        }
        let (closed, _) = wake
            .changed
            .wait_timeout(closed, deadline.saturating_duration_since(Instant::now()))
            .expect("cache wait");
        if *closed {
            return;
        }
    }
}
impl<K, V> Drop for Cache<K, V> {
    fn drop(&mut self) {
        *self.wake.closed.lock().expect("cache wake") = true;
        self.wake.changed.notify_one();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_fixed_expiry_releases_values_without_another_read() {
        let cache = Cache::new(2, 8, Duration::from_millis(100));
        let value = Arc::new(vec![1; 4]);
        let weak = Arc::downgrade(&value);
        cache.insert("first", value, 4, 0);
        cache.insert("second", Arc::new(vec![2; 4]), 4, 0);
        cache.insert("third", Arc::new(vec![3; 4]), 4, 0);
        assert!(weak.upgrade().is_none());
        let held = cache.get("third").expect("cached");
        let weak = Arc::downgrade(&held);
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(2);
        while weak.upgrade().is_some() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    fn reclamation_rejects_inflight_values_and_pressure_never_takes_live_references() {
        let cache = Cache::new(2, 8, Duration::from_secs(30));
        let before = cache.generation();
        let value = Arc::new(vec![7; 4]);
        cache.insert("live", value.clone(), 4, before);
        cache.suppress(Duration::from_secs(30));
        cache.insert("late", value.clone(), 4, before);
        assert!(cache.get("live").is_none());
        assert!(cache.get("late").is_none());
        assert_eq!(value[0], 7);
        cache.suppress(Duration::ZERO);
        cache.insert("fresh", value, 4, cache.generation());
        assert!(cache.get("fresh").is_some());
        cache.clear();
        assert!(cache.get("fresh").is_none());
    }
}
