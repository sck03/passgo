//! Request ownership keeps silent live streams separate from idle connections.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

#[derive(Default)]
pub(crate) struct Lifetime {
    active: AtomicUsize,
    changed: Notify,
}
pub(crate) struct Active(Arc<Lifetime>);
impl Lifetime {
    pub fn request(self: &Arc<Self>) -> Active {
        self.active.fetch_add(1, Ordering::Relaxed);
        self.changed.notify_one();
        Active(self.clone())
    }
    pub async fn idle(&self) {
        loop {
            let changed = self.changed.notified();
            if self.active.load(Ordering::Relaxed) == 0 {
                if tokio::time::timeout(std::time::Duration::from_secs(30), changed)
                    .await
                    .is_err()
                {
                    return;
                }
            } else {
                changed.await;
            }
        }
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
        self.0.changed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn quiet_requests_keep_the_connection_alive_and_last_drop_starts_idle_reclamation() {
        let life = Arc::new(Lifetime::default());
        let request = life.request();
        let idle = life.idle();
        tokio::pin!(idle);
        assert!(futures_util::poll!(&mut idle).is_pending());
        tokio::time::advance(std::time::Duration::from_secs(60)).await;
        assert!(futures_util::poll!(&mut idle).is_pending());
        drop(request);
        assert!(futures_util::poll!(&mut idle).is_pending());
        tokio::time::advance(std::time::Duration::from_secs(29)).await;
        assert!(futures_util::poll!(&mut idle).is_pending());
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        idle.await;
    }
}
