#[cfg(test)]
use super::Selector;
use super::{Carrier, Instant, Path, ScopedSelector, SelectorKey};

impl<K: SelectorKey> ScopedSelector<K> {
    /// Compare the protocols on the configured first carrier before spending
    /// application flows on an unmeasured alternative. Always retain the tail
    /// for pre-OPEN fallback. The input may already have been ranked once.
    pub(super) fn bootstrap_tcp(
        &self,
        paths: &mut [(K, Path)],
        first: Carrier,
        now: Instant,
    ) -> usize {
        let floor = (passgo_control::AUTO_TRIAL_KIB_PER_SEC * 1024) as f64;
        let mut active = paths.len();
        for i in (0..paths.len()).rev() {
            let (key, (_, carrier)) = &paths[i];
            if *carrier == first
                || self
                    .health
                    .get(key.borrow())
                    .is_some_and(|h| h.open.len(now) != 0 || h.goodput.score(false, now).is_some())
            {
                continue;
            }
            // At most three protocols and two carriers. Never consult a path
            // filtered out by a rule, feature requirement or cooldown.
            // One slow protocol does not make the whole first carrier slow.
            // Its other eligible protocols must be considered before a fresh
            // alternate; the tail remains available for pre-OPEN fallback.
            let defer = paths.iter().any(|(primary, (_, c))| {
                *c == first
                    && self.health.get(primary.borrow()).is_none_or(|h| {
                        h.failures == 0
                            && h.until.is_none()
                            && h.goodput.score(false, now).is_none_or(|rate| rate >= floor)
                    })
            });
            if defer {
                paths[i..active].rotate_left(1);
                active -= 1;
            }
        }
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selector::{MIN_SAMPLES, Objective, Protocol, SAMPLE_TTL, Sample, Strategy};
    use std::time::Duration;

    fn paths(first: Carrier, other: Carrier) -> Vec<(String, Path)> {
        use Protocol::*;
        vec![
            ("a".into(), (Anchor, first)),
            ("a2".into(), (Anchor, other)),
            ("q".into(), (Quota, first)),
            ("q2".into(), (Quota, other)),
            ("f".into(), (Folio, first)),
            ("f2".into(), (Folio, other)),
        ]
    }

    #[test]
    fn fresh_tcp_compares_protocols_before_unmeasured_carriers_in_either_order() {
        for (first, other) in [(Carrier::H2, Carrier::H3), (Carrier::H3, Carrier::H2)] {
            let now = Instant::now();
            let mut s = Selector::default();
            let mut held = Vec::new();
            for next in ["a", "q", "f", "a"] {
                let mut candidates = paths(first, other);
                for _ in 0..2 {
                    s.rank_paths(
                        "n",
                        &mut candidates,
                        Strategy::Auto,
                        Objective::FirstByte,
                        first,
                        now,
                    );
                    assert_eq!(candidates[0].0, next);
                    assert_eq!(candidates.len(), 6);
                    assert!(candidates[3..].iter().all(|(_, (_, c))| *c == other));
                }
                held.push(s.opening(next, now));
            }
            drop(held);
            for key in ["a", "q", "f"] {
                for _ in 0..MIN_SAMPLES {
                    s.success_in("n", key.into(), Duration::from_millis(100), now);
                    let ms = if key == "q" { 100 } else { 250 };
                    s.observe(key, Sample::FirstByte(Duration::from_millis(ms)));
                }
            }
            let mut candidates = paths(first, other);
            assert_eq!(
                s.rank_paths(
                    "n",
                    &mut candidates,
                    Strategy::Auto,
                    Objective::FirstByte,
                    first,
                    now
                ),
                "FIRST_BYTE_P95"
            );
            assert_eq!(candidates[0].0, "q");
            assert_eq!(s.bootstrap_tcp(&mut candidates, first, now + SAMPLE_TTL), 3);
            // UDP must still try the unobserved carriers.
            s.rank_paths(
                "n",
                &mut candidates,
                Strategy::Auto,
                Objective::DatagramCoverage,
                first,
                now,
            );
            assert_eq!(candidates[0].1.1, other);
        }
    }

    #[test]
    fn alternate_can_compete_after_sustained_slow_progress_failure_or_fallback() {
        let now = Instant::now();
        let mut s = Selector::default();
        let first = Carrier::H2;
        let rank = |s: &Selector, at| {
            let mut candidates = paths(first, Carrier::H3);
            s.rank_paths(
                "n",
                &mut candidates,
                Strategy::Auto,
                Objective::Goodput,
                first,
                at,
            );
            candidates.into_iter().map(|p| p.0).collect::<Vec<_>>()
        };
        let floor = (passgo_control::AUTO_TRIAL_KIB_PER_SEC * 1024) as f64;
        for key in ["a", "q", "f"] {
            s.success(key.into(), Duration::ZERO, now);
            for _ in 0..MIN_SAMPLES - 1 {
                s.observe(key, Sample::Goodput(floor - 1.));
            }
        }
        assert_eq!(rank(&s, now)[0], "a");
        s.observe("a", Sample::Goodput(floor - 1.));
        assert_eq!(rank(&s, now)[0], "a");
        for key in ["q", "f"] {
            s.observe(key, Sample::Goodput(floor - 1.));
        }
        assert_eq!(rank(&s, now)[0], "a2");
        for _ in 0..MIN_SAMPLES {
            s.observe("a", Sample::Goodput(floor));
        }
        assert_eq!(rank(&s, now)[0], "a");
        s.failure("q".into(), now);
        assert_eq!(rank(&s, now)[0], "a");
        s.failure("q".into(), now);
        let after_failure = rank(&s, now);
        assert_eq!(after_failure[0], "a");
        assert!(!after_failure.iter().any(|k| k == "q"));
        for key in ["a", "f"] {
            s.failure(key.into(), now);
            s.failure(key.into(), now);
        }
        assert_eq!(rank(&s, now)[0], "a2");
        s.network_changed();
        s.success("f2".into(), Duration::ZERO, now);
        let mut candidates = paths(first, Carrier::H3);
        assert_eq!(s.bootstrap_tcp(&mut candidates, first, now), 4);
        assert_eq!(s.bootstrap_tcp(&mut candidates, first, now + SAMPLE_TTL), 3);
    }

    #[test]
    fn one_slow_protocol_does_not_force_an_unmeasured_carrier_ahead_of_usable_protocols() {
        for (first, other) in [(Carrier::H2, Carrier::H3), (Carrier::H3, Carrier::H2)] {
            let now = Instant::now();
            let mut s = Selector::default();
            let floor = (passgo_control::AUTO_TRIAL_KIB_PER_SEC * 1024) as f64;
            for key in ["a", "q", "f"] {
                for _ in 0..MIN_SAMPLES {
                    s.success(key.into(), Duration::ZERO, now);
                    s.observe(
                        key,
                        Sample::Goodput(if key == "q" { floor / 2. } else { floor * 4. }),
                    );
                }
            }
            let mut candidates = paths(first, other);
            assert_eq!(
                s.rank_paths(
                    "n",
                    &mut candidates,
                    Strategy::Auto,
                    Objective::Goodput,
                    first,
                    now
                ),
                "SLOW_TRANSFER"
            );
            assert_eq!(candidates[0].1.1, first);
            assert_ne!(candidates[0].0, "q");
            assert_eq!(candidates.len(), 6);
            s.failure("q".into(), now);
            let mut candidates = paths(first, other);
            s.rank_paths(
                "n",
                &mut candidates,
                Strategy::Auto,
                Objective::Goodput,
                first,
                now,
            );
            assert_eq!(candidates[0].1.1, first);
        }
    }
}
