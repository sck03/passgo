//! One zeroed buffer cache per core budget; active leases are never reclaimed.
use std::{
    ops::{Deref, DerefMut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
pub const BUFFER_BYTES: usize = 16 * 1024;
const CACHED_BUFFERS: usize = 8;
const IDLE_TTL: Duration = Duration::from_secs(5);
struct State {
    active: bool,
    free: Vec<Box<[u8]>>,
    last_returned: Instant,
    suppressed_until: Option<Instant>,
    trimming: bool,
}
impl State {
    fn suppressed(&self) -> bool {
        !self.active
            || self
                .suppressed_until
                .is_some_and(|until| until > Instant::now())
    }
}
pub struct Pool {
    state: Mutex<State>,
    used: AtomicUsize,
    // Most transfers never see pressure. Skip the cache lock on that path.
    suppressed: AtomicBool,
    cancel: CancellationToken,
}
impl Pool {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                active: true,
                free: Vec::new(),
                last_returned: Instant::now(),
                suppressed_until: None,
                trimming: false,
            }),
            used: AtomicUsize::new(0),
            suppressed: AtomicBool::new(false),
            cancel: CancellationToken::new(),
        })
    }
    pub fn take(self: &Arc<Self>) -> Buffer {
        let cached = { self.state.lock().expect("buffer cache").free.pop() };
        let bytes = cached.unwrap_or_else(|| vec![0; BUFFER_BYTES].into_boxed_slice());
        self.used.fetch_add(1, Ordering::Relaxed);
        Buffer {
            bytes: Some(bytes),
            pool: self.clone(),
        }
    }
    #[cfg(any(feature = "client", test))]
    pub fn trim(&self) {
        self.state.lock().expect("buffer cache").free.clear();
    }
    pub fn set_active(&self, active: bool) {
        let mut state = self.state.lock().expect("buffer cache");
        state.active = active;
        self.suppressed.store(state.suppressed(), Ordering::Release);
        if !active {
            state.free.clear();
        }
    }
    #[cfg(any(feature = "client", test))]
    pub fn pressure(&self, level: u8) {
        let mut state = self.state.lock().expect("buffer cache");
        state.suppressed_until =
            (level != 0).then(|| Instant::now() + Duration::from_secs(30 * u64::from(level)));
        self.suppressed.store(state.suppressed(), Ordering::Release);
        if level != 0 {
            state.free.clear();
        }
    }
    #[cfg(any(feature = "client", test))]
    pub fn retention_suppressed(&self) -> bool {
        if !self.suppressed.load(Ordering::Acquire) {
            return false;
        }
        let state = self.state.lock().expect("buffer cache");
        let suppressed = state.suppressed();
        if !suppressed {
            self.suppressed.store(false, Ordering::Release);
        }
        suppressed
    }
    #[cfg(any(feature = "client", test))]
    pub fn view(&self) -> passgo_control::MemoryView {
        let state = self.state.try_lock().ok();
        passgo_control::MemoryView {
            cached_bytes: state.as_ref().map(|s| (s.free.len() * BUFFER_BYTES) as u64),
            in_use_bytes: (self.used.load(Ordering::Relaxed) * BUFFER_BYTES) as u64,
            cache_limit_bytes: (CACHED_BUFFERS * BUFFER_BYTES) as u64,
            retention_suppressed: state.as_ref().map(|s| s.suppressed()),
        }
    }
    fn put(self: &Arc<Self>, mut bytes: Box<[u8]>) {
        self.used.fetch_sub(1, Ordering::Relaxed);
        bytes.fill(0);
        let start = {
            let mut state = self.state.lock().expect("buffer cache");
            if state.free.len() >= CACHED_BUFFERS || state.suppressed() {
                return;
            }
            state.free.push(bytes);
            state.last_returned = Instant::now();
            if state.trimming {
                false
            } else {
                state.trimming = true;
                true
            }
        };
        if !start {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            let mut state = self.state.lock().expect("buffer cache");
            state.free.clear();
            state.trimming = false;
            return;
        };
        let weak = Arc::downgrade(self);
        let cancel = self.cancel.clone();
        runtime.spawn(async move {
            loop {
                let Some(pool)=weak.upgrade() else {return};
                let deadline=pool.state.lock().expect("buffer cache").last_returned+IDLE_TTL;drop(pool);
                tokio::select! {biased;_=cancel.cancelled()=>return,_=tokio::time::sleep_until(deadline)=>{}}
                let Some(pool)=weak.upgrade() else {return};let mut state=pool.state.lock().expect("buffer cache");
                if state.free.is_empty() || Instant::now()>=state.last_returned+IDLE_TTL {state.free.clear();state.trimming=false;return;}
            }
        });
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
pub struct Buffer {
    bytes: Option<Box<[u8]>>,
    pool: Arc<Pool>,
}
impl Deref for Buffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.bytes.as_deref().expect("buffer lease")
    }
}
impl DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        self.bytes.as_deref_mut().expect("buffer lease")
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        if let Some(bytes) = self.bytes.take() {
            self.pool.put(bytes);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn reuse_is_zeroed_bounded_and_idle_memory_expires() {
        let pool = Pool::new();
        let mut first = pool.take();
        let pointer = first.as_ptr();
        first.fill(42);
        drop(first);
        let reused = pool.take();
        assert_eq!(reused.as_ptr(), pointer);
        assert!(reused.iter().all(|byte| *byte == 0));
        drop(reused);
        let buffers: Vec<_> = (0..CACHED_BUFFERS + 1).map(|_| pool.take()).collect();
        drop(buffers);
        assert_eq!(
            pool.view().cached_bytes,
            Some((CACHED_BUFFERS * BUFFER_BYTES) as u64)
        );
        tokio::time::advance(IDLE_TTL + Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(pool.view().cached_bytes, Some(0));
    }
    #[tokio::test(start_paused = true)]
    async fn pressure_trims_only_cached_buffers_and_keeps_live_bytes() {
        let pool = Pool::new();
        let mut live = pool.take();
        live[0] = 7;
        drop(pool.take());
        pool.pressure(2);
        assert_eq!(pool.view().cached_bytes, Some(0));
        assert_eq!(live[0], 7);
        assert_eq!(pool.view().in_use_bytes, BUFFER_BYTES as u64);
        drop(live);
        assert_eq!(pool.view().cached_bytes, Some(0));
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(!pool.retention_suppressed());
        drop(pool.take());
        assert_eq!(pool.view().cached_bytes, Some(BUFFER_BYTES as u64));
        pool.trim();
        assert_eq!(pool.view().cached_bytes, Some(0));
    }
    #[tokio::test]
    async fn stopped_cores_do_not_retain_returned_leases() {
        let pool = Pool::new();
        let live = pool.take();
        pool.set_active(false);
        drop(live);
        assert_eq!(pool.view().cached_bytes, Some(0));
        assert_eq!(pool.view().retention_suppressed, Some(true));
        pool.set_active(true);
        drop(pool.take());
        assert_eq!(pool.view().cached_bytes, Some(BUFFER_BYTES as u64));
    }
}
