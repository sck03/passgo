//! Wake only for a configured deadline or a relevant lifecycle/config edit.
//! A shorter interval takes effect relative to the last attempt, not the edit.
use super::{Arc, CancellationToken, Client, ClientState, Duration};
use tokio::time::Instant;

#[derive(Clone, Copy)]
enum Update {
    Rules,
    Subscription,
}

pub(super) fn settings(state: &ClientState) -> [u32; 2] {
    if !state.running {
        return [0, 0];
    }
    [
        state.config.routing.updates.interval_hours,
        state
            .config
            .subscription
            .as_ref()
            .map_or(0, |s| s.interval_hours),
    ]
}

#[derive(Default)]
struct Schedule {
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Schedule {
    fn deadline(&mut self, hours: u32, now: Instant) -> Option<Instant> {
        if hours == 0 {
            *self = Self::default();
            return None;
        }
        Some(match self.last {
            Some(at) => at + Duration::from_secs(u64::from(hours) * 3600),
            None => *self.first.get_or_insert(now + Duration::from_secs(30)),
        })
    }
}

impl Client {
    pub async fn run_rule_updates(self: Arc<Self>, stop: CancellationToken) {
        self.periodic(Update::Rules, stop).await;
    }
    pub async fn run_subscription_updates(self: Arc<Self>, stop: CancellationToken) {
        self.periodic(Update::Subscription, stop).await;
    }

    async fn periodic(self: Arc<Self>, kind: Update, stop: CancellationToken) {
        let mut changed = self.schedule.subscribe();
        let mut timer = Schedule::default();
        loop {
            changed.borrow_and_update();
            let hours = settings(&self.state())[kind as usize];
            let deadline = timer.deadline(hours, Instant::now());
            tokio::select! { biased;
                _ = stop.cancelled() => return,
                _ = changed.changed() => continue,
                _ = async {
                    if let Some(at) = deadline { tokio::time::sleep_until(at).await; }
                    else { std::future::pending::<()>().await; }
                } => {}
            }
            let state = self.state();
            if settings(&state)[kind as usize] != hours {
                continue;
            }
            timer.last = Some(Instant::now());
            match kind {
                Update::Rules => self.start_rule_update(state.generation).await,
                Update::Subscription => self.start_subscription_update(state.generation).await,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changing_period_preserves_anchor_and_disable_resets_it() {
        let t = Instant::now();
        let mut timer = Schedule::default();
        let first = t + Duration::from_secs(30);
        assert_eq!(timer.deadline(24, t), Some(first));
        assert_eq!(timer.deadline(2, t + Duration::from_secs(10)), Some(first));
        timer.last = Some(first);
        let later = first + Duration::from_secs(7200);
        assert!(timer.deadline(24, later).expect("deadline") > later);
        assert!(timer.deadline(1, later).expect("deadline") < later);
        assert!(timer.deadline(0, later).is_none());
        assert_eq!(
            timer.deadline(1, later),
            Some(later + Duration::from_secs(30))
        );
    }
}
