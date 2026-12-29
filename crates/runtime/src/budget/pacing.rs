//! Virtual service time in byte-nanoseconds. Keep sub-byte credit between
//! payments. Timer jitter can be recovered without accumulating idle tokens.
use std::time::Duration;
use tokio::time::Instant;

const SECOND: i128 = 1_000_000_000;
// Allow two coarse (~15.6 ms) OS timer ticks of jitter. Bound idle
// credit by the same interval, shared by every payer at this exit.
const CREDIT_NS: i128 = 32_000_000;

pub(super) struct Pacer {
    last: Instant,
    debt: i128,
    rate: u64,
}

impl Pacer {
    pub fn new(now: Instant) -> Self {
        Self {
            last: now,
            debt: 0,
            rate: 0,
        }
    }

    pub fn refresh(&mut self, now: Instant, rate: u64) -> Duration {
        let elapsed = now.duration_since(self.last).as_nanos() as i128;
        self.last = now;
        if rate == 0 || self.rate == 0 {
            self.debt = 0;
        } else {
            let earned = elapsed.saturating_mul(i128::from(self.rate));
            // A lower limit also reduces the credit available immediately.
            self.debt = self
                .debt
                .saturating_sub(earned)
                .max(-CREDIT_NS * i128::from(rate.min(self.rate)));
        }
        self.rate = rate;
        if self.debt <= 0 {
            return Duration::ZERO;
        }
        let wait = (self.debt + i128::from(rate) - 1) / i128::from(rate);
        Duration::from_nanos(wait as u64)
    }

    pub fn charge(&mut self, bytes: usize) {
        if self.rate != 0 {
            self.debt += bytes as i128 * SECOND;
        }
    }
}

// At high rates, serve up to one millisecond of data per turn. At low
// rates keep the latency of a turn below 50 ms (or one byte interval).
pub(super) fn quantum(rate: u64) -> usize {
    if rate == 0 {
        return passgo_protocol::DATA_CHUNK;
    }
    rate.div_ceil(1000)
        .max(rate.div_ceil(20).min(1024))
        .min(passgo_protocol::DATA_CHUNK as u64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_credit_is_bounded_and_debt_survives_rate_changes() {
        let mut now = Instant::now();
        let mut p = Pacer::new(now);
        let rate = 100_000_000;
        assert!(p.refresh(now, rate).is_zero());
        now += Duration::from_secs(60);
        assert!(p.refresh(now, rate).is_zero());
        let mut paid = 0;
        while p.refresh(now, rate).is_zero() {
            paid += quantum(rate);
            p.charge(quantum(rate));
        }
        assert!((3_200_000..=3_200_000 + quantum(rate)).contains(&paid));
        assert!(!p.refresh(now, rate / 2).is_zero());
        assert!(p.refresh(now, 0).is_zero());
        assert!(p.refresh(now, 1000).is_zero());
        p.charge(50);
        now += Duration::from_millis(10);
        assert_eq!(p.refresh(now, 2000), Duration::from_millis(20));
    }
}
