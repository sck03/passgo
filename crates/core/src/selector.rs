//! Candidate ordering uses only bounded observations from application traffic.
use crate::config::Strategy;
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use std::{
    borrow::Borrow,
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
mod tcp;

const LIMIT: usize = 512;
const MIN_SAMPLES: usize = passgo_control::AUTO_MIN_SAMPLES;
const SAMPLE_TTL: Duration = Duration::from_secs(passgo_control::AUTO_SAMPLE_TTL_SECS);
type Path = (Protocol, Carrier);
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Objective {
    Open,
    FirstByte,
    Goodput,
    DatagramCoverage,
}
impl Objective {
    fn improves(self, best: f64, current: f64) -> bool {
        if best >= current * passgo_control::AUTO_COST_RATIO {
            return false;
        }
        match self {
            Self::Open | Self::FirstByte => {
                let tolerance = Duration::from_millis(passgo_control::AUTO_LATENCY_TOLERANCE_MS);
                current > best + tolerance.as_secs_f64()
            }
            Self::Goodput | Self::DatagramCoverage => true,
        }
    }
}
#[derive(Clone, Copy)]
pub(crate) enum Sample {
    FirstByte(Duration),
    Goodput(f64),
    DatagramCoverage(f64),
}

#[derive(Default)]
struct Samples {
    values: [f64; 16],
    times: [Option<Instant>; 16],
    next: usize,
}
impl Samples {
    fn len(&self, now: Instant) -> usize {
        self.times
            .iter()
            .filter(|at| at.is_some_and(|at| now.saturating_duration_since(at) < SAMPLE_TTL))
            .count()
    }
    fn push(&mut self, value: f64, now: Instant) {
        self.times[self.next] = Some(now);
        self.values[self.next] = value;
        self.next = (self.next + 1) % self.values.len();
    }
    fn score(&self, tail: bool, now: Instant) -> Option<f64> {
        let mut data = [0.; 16];
        let mut count = 0;
        for (value, at) in self.values.iter().zip(self.times) {
            if at.is_some_and(|at| now.saturating_duration_since(at) < SAMPLE_TTL) {
                data[count] = *value;
                count += 1;
            }
        }
        if count < MIN_SAMPLES {
            return None;
        }
        let values = &mut data[..count];
        values.sort_unstable_by(f64::total_cmp);
        Some(if tail {
            values[(count * 95).div_ceil(100) - 1]
        } else {
            values[count / 2]
        })
    }
}
#[derive(Default)]
struct Health {
    failures: u32,
    until: Option<Instant>,
    first_confirmation: Option<Instant>,
    open: Samples,
    first_byte: Samples,
    goodput: Samples,
    coverage: Samples,
    touched: Option<Instant>,
    last_probe: Option<Instant>,
    checking: Weak<()>,
    opening: Vec<Weak<()>>,
}
/// A cancelled request releases its reservation without holding the selector lock across I/O.
pub(crate) struct Probe(Option<Arc<()>>);
/// An in-flight OPEN counts toward bootstrap scheduling; cancellation releases it immediately.
pub(crate) struct Opening {
    _hold: Arc<()>,
}
impl Probe {
    pub(crate) fn fresh(&self) -> bool {
        self.0.is_some()
    }
}
impl Health {
    // All scores are costs. For throughput and delivery, lower is still better.
    fn score(&self, objective: Objective, now: Instant) -> Option<f64> {
        match objective {
            Objective::Open => self.open.score(true, now),
            Objective::FirstByte => self.first_byte.score(true, now),
            Objective::Goodput => self
                .goodput
                .score(false, now)
                .map(|rate| 1.0 / rate.max(1.0)),
            Objective::DatagramCoverage => self.coverage.score(false, now).map(|ratio| 1.0 - ratio),
        }
    }
}
pub trait SelectorKey: Clone + Eq + Hash + Borrow<Self::Lookup> {
    type Lookup: ?Sized + Eq + Hash;
    fn owned(key: &Self::Lookup) -> Self;
}
impl SelectorKey for String {
    type Lookup = str;
    fn owned(key: &str) -> Self {
        key.to_owned()
    }
}
pub struct ScopedSelector<K: SelectorKey> {
    health: HashMap<K, Health>,
    choices: HashMap<K, (K, Instant)>,
}
impl<K: SelectorKey> Default for ScopedSelector<K> {
    fn default() -> Self {
        Self {
            health: HashMap::new(),
            choices: HashMap::new(),
        }
    }
}
pub type Selector = ScopedSelector<String>;
impl<K: SelectorKey> ScopedSelector<K> {
    /// Aggregate only: keys may contain private addresses and must never enter a snapshot.
    pub(crate) fn cooldowns(&self, layer: &str, now: Instant) -> passgo_control::CooldownView {
        let mut view = passgo_control::CooldownView {
            layer: layer.into(),
            reason: "SCOPED_REPEATED_FAILURES".into(),
            ..Default::default()
        };
        for health in self.health.values() {
            if let Some(until) = health.until {
                if until > now {
                    view.cooling_scopes += 1;
                    view.max_retry_after_ms = view
                        .max_retry_after_ms
                        .max(until.duration_since(now).as_millis() as u64);
                } else {
                    view.awaiting_confirmation_scopes += 1;
                }
            }
        }
        view
    }

    pub(crate) fn current(&self, scope: &K::Lookup) -> Option<&K::Lookup> {
        self.choices.get(scope).map(|(key, _)| key.borrow())
    }
    /// Only a real OPEN in this observation window can vouch for a fallback.
    /// An in-flight reservation, cached capabilities or an old choice cannot.
    pub(crate) fn unproven_with_fallback(
        &self,
        trial: &K::Lookup,
        fallback: &K::Lookup,
        now: Instant,
    ) -> bool {
        self.health.get(trial).is_none_or(|h| h.open.len(now) == 0)
            && self
                .health
                .get(fallback)
                .is_some_and(|h| h.failures == 0 && h.until.is_none() && h.open.len(now) != 0)
    }
    fn entry(&mut self, key: K, now: Instant) -> &mut Health {
        if self.health.len() >= LIMIT
            && !self.health.contains_key(key.borrow())
            && let Some(oldest) = self
                .health
                .iter()
                .min_by_key(|(_, h)| h.touched)
                .map(|(k, _)| k.clone())
        {
            self.health.remove(oldest.borrow());
        }
        let h = self.health.entry(key).or_default();
        h.touched = Some(now);
        h
    }
    pub(crate) fn rank<T>(
        &self,
        scope: &K::Lookup,
        candidates: &mut Vec<(K, T)>,
        strategy: Strategy,
        goal: Objective,
        now: Instant,
    ) -> &'static str {
        if let Some(reason) = self.filter_candidates(candidates, strategy, now) {
            return reason;
        }
        self.rank_eligible(scope, candidates, goal, now, |_| None)
    }
    pub(crate) fn rank_paths(
        &self,
        scope: &K::Lookup,
        candidates: &mut Vec<(K, Path)>,
        strategy: Strategy,
        goal: Objective,
        first_carrier: Carrier,
        now: Instant,
    ) -> &'static str {
        if let Some(reason) = self.filter_candidates(candidates, strategy, now) {
            return reason;
        }
        let active = if matches!(goal, Objective::FirstByte | Objective::Goodput) {
            self.bootstrap_tcp(candidates, first_carrier, now)
        } else {
            candidates.len()
        };
        self.rank_eligible(scope, &mut candidates[..active], goal, now, |path| {
            Some(*path)
        })
    }
    fn filter_candidates<T>(
        &self,
        candidates: &mut Vec<(K, T)>,
        strategy: Strategy,
        now: Instant,
    ) -> Option<&'static str> {
        if strategy == Strategy::Manual {
            candidates.truncate(1);
            return Some("PINNED");
        }
        candidates.retain(|(k, _)| {
            self.health
                .get(k.borrow())
                .is_none_or(|h| h.until.is_none_or(|t| t <= now))
        });
        (strategy != Strategy::Auto || candidates.len() < 2).then_some("ELIGIBLE_ORDER")
    }
    fn rank_eligible<T>(
        &self,
        scope: &K::Lookup,
        candidates: &mut [(K, T)],
        goal: Objective,
        now: Instant,
        path: fn(&T) -> Option<Path>,
    ) -> &'static str {
        // A fast handshake can mask a stalled download. Keep slow paths available
        // for pre-OPEN fallback, but don't keep sampling them ahead of usable ones.
        let preferred = self.prefer_responsive_tcp(candidates, goal, now, path);
        let reason = self.rank_auto(scope, &mut candidates[..preferred], goal, now);
        if preferred < candidates.len() {
            return "SLOW_TRANSFER";
        }
        reason
    }
    fn prefer_responsive_tcp<T>(
        &self,
        candidates: &mut [(K, T)],
        goal: Objective,
        now: Instant,
        path: fn(&T) -> Option<Path>,
    ) -> usize {
        if !matches!(goal, Objective::FirstByte | Objective::Goodput) {
            return candidates.len();
        }
        // Only eligible paths in this node and flow scope may share evidence.
        let rates: Vec<_> = candidates
            .iter()
            .map(|(key, item)| {
                let rate = self
                    .health
                    .get(key.borrow())
                    .and_then(|h| h.goodput.score(false, now));
                (path(item), rate)
            })
            .collect();
        let fastest = rates
            .iter()
            .filter_map(|(_, rate)| *rate)
            .fold(0., f64::max);
        let cutoff = (fastest / 2.).min((passgo_control::AUTO_SLOW_KIB_PER_SEC * 1024) as f64);
        if cutoff == 0. {
            return candidates.len();
        }
        let mut preferred = candidates.len();
        // Move from the back so earlier indices and both groups' order stay intact.
        for (i, &(path, rate)) in rates.iter().enumerate().rev() {
            let slow = match (path, rate) {
                (_, Some(rate)) => rate < cutoff,
                (Some((_, carrier)), None) => slow_carrier(&rates, carrier, cutoff),
                (None, None) => false,
            };
            if slow {
                candidates[i..preferred].rotate_left(1);
                preferred -= 1;
            }
        }
        preferred
    }
    fn rank_auto<T>(
        &self,
        scope: &K::Lookup,
        candidates: &mut [(K, T)],
        goal: Objective,
        now: Instant,
    ) -> &'static str {
        let score = |key: &K, goal| {
            self.health
                .get(key.borrow())
                .and_then(|h| h.score(goal, now))
        };
        let goal = if candidates.iter().all(|(key, _)| score(key, goal).is_some()) {
            goal
        } else {
            Objective::Open
        };
        if candidates.iter().any(|(key, _)| score(key, goal).is_none()) {
            // Bootstrap using new application flows only, before any target OPEN.
            // Stable ordering preserves configured order among equally unknown paths.
            candidates.sort_by_key(|(key, _)| {
                self.health.get(key.borrow()).map_or(0, |h| {
                    h.open.len(now)
                        + h.opening
                            .iter()
                            .filter(|pending| pending.strong_count() != 0)
                            .count()
                })
            });
            return "PASSIVE_BOOTSTRAP";
        }
        let mut costs = HashMap::with_capacity(candidates.len());
        for (key, _) in candidates.iter() {
            let Some(cost) = score(key, goal) else {
                return "INSUFFICIENT_SAMPLES";
            };
            costs.insert(key.clone(), cost);
        }
        candidates.sort_by(|a, b| costs[a.0.borrow()].total_cmp(&costs[b.0.borrow()]));
        if let Some(current) = self.current(scope)
            && let Some(i) = candidates.iter().position(|(k, _)| k.borrow() == current)
            && !goal.improves(costs[candidates[0].0.borrow()], costs[current])
        {
            candidates[..=i].rotate_right(1);
            return "STABILITY_HOLD";
        }
        match goal {
            Objective::Open => "OPEN_LATENCY",
            Objective::FirstByte => "FIRST_BYTE_P95",
            Objective::Goodput => "APPLICATION_GOODPUT",
            Objective::DatagramCoverage => "UDP_SEQUENCE_COVERAGE",
        }
    }
    pub(crate) fn opening(&mut self, key: &K::Lookup, now: Instant) -> Opening {
        let health = self.entry(K::owned(key), now);
        health.opening.retain(|pending| pending.strong_count() != 0);
        let hold = Arc::new(());
        health.opening.push(Arc::downgrade(&hold));
        Opening { _hold: hold }
    }
    pub(crate) fn success_in(
        &mut self,
        scope: &K::Lookup,
        key: K,
        elapsed: Duration,
        now: Instant,
    ) {
        let h = self.entry(key.clone(), now);
        // An OPEN already in flight when a cooldown began cannot clear the new failure.
        if h.until.is_some() {
            return;
        }
        h.failures = 0;
        h.open.push(elapsed.as_secs_f64(), now);
        if self
            .choices
            .get(scope)
            .is_none_or(|(chosen, _)| *chosen != key)
        {
            if self.choices.len() >= LIMIT
                && !self.choices.contains_key(scope)
                && let Some(oldest) = self
                    .choices
                    .iter()
                    .min_by_key(|(_, (_, at))| *at)
                    .map(|(s, _)| s.clone())
            {
                self.choices.remove(oldest.borrow());
            }
            self.choices.insert(K::owned(scope), (key, now));
        }
    }
    pub(crate) fn observe(&mut self, key: &K::Lookup, sample: Sample) {
        // A late/detached flow cannot recreate state discarded on a network/config change.
        let Some(h) = self.health.get_mut(key) else {
            return;
        };
        let now = Instant::now();
        match sample {
            Sample::FirstByte(t) => h.first_byte.push(t.as_secs_f64(), now),
            Sample::Goodput(rate) => h.goodput.push(rate, now),
            Sample::DatagramCoverage(ratio) => h.coverage.push(ratio, now),
        }
    }
    pub fn failure(&mut self, key: K, now: Instant) {
        let h = self.entry(key, now);
        h.failures = h.failures.saturating_add(1);
        h.first_confirmation = None;
        h.checking = Weak::new();
        if h.failures >= 2 {
            h.until = Some(now + Duration::from_secs(5 << h.failures.min(5)));
            h.open = Samples::default();
            h.first_byte = Samples::default();
            h.goodput = Samples::default();
            h.coverage = Samples::default();
        }
    }
    /// Reserve at most one fresh capabilities request per cooling member per second.
    pub(crate) fn probe(&mut self, key: &K::Lookup, now: Instant) -> Option<Probe> {
        let Some(h) = self.health.get_mut(key) else {
            return Some(Probe(None));
        };
        let Some(until) = h.until else {
            return Some(Probe(None));
        };
        if until > now
            || h.checking.strong_count() > 0
            || h.last_probe
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1))
        {
            return None;
        }
        h.last_probe = Some(now);
        let reservation = Arc::new(());
        h.checking = Arc::downgrade(&reservation);
        Some(Probe(Some(reservation)))
    }
    /// Two authenticated, uncached capability reads from separate demands, a second apart.
    pub(crate) fn confirmed(&mut self, key: &K::Lookup, ticket: &Probe, now: Instant) -> bool {
        let Some(h) = self.health.get_mut(key) else {
            return !ticket.fresh();
        };
        let Some(until) = h.until else {
            return true;
        };
        if until > now
            || !ticket
                .0
                .as_ref()
                .is_some_and(|id| h.checking.ptr_eq(&Arc::downgrade(id)))
        {
            return false;
        }
        h.checking = Weak::new();
        let first = *h.first_confirmation.get_or_insert(now);
        if now.saturating_duration_since(first) < Duration::from_secs(1) {
            return false;
        }
        h.until = None;
        h.failures = 0;
        h.first_confirmation = None;
        true
    }
    pub fn network_changed(&mut self) {
        self.health.clear();
        self.choices.clear();
    }
    pub(crate) fn path_reachable(&mut self, key: &K::Lookup) {
        self.health.remove(key);
    }
}
impl Selector {
    pub fn order(&self, keys: &[String], strategy: Strategy, now: Instant) -> Vec<String> {
        let mut candidates: Vec<_> = keys.iter().map(|k| (k.clone(), ())).collect();
        self.rank("", &mut candidates, strategy, Objective::Open, now);
        candidates.into_iter().map(|(k, _)| k).collect()
    }
    pub fn success(&mut self, key: String, elapsed: Duration, now: Instant) {
        self.success_in("", key, elapsed, now);
    }
}

// Protocols can share a carrier connection. Defer unmeasured paths only
// when two distinct protocols are slow and no measured peer contradicts them.
fn slow_carrier(rates: &[(Option<Path>, Option<f64>)], carrier: Carrier, cutoff: f64) -> bool {
    let mut first = None;
    let mut corroborated = false;
    for &entry in rates {
        let (Some((protocol, c)), Some(rate)) = entry else {
            continue;
        };
        if c != carrier {
            continue;
        }
        if rate >= cutoff {
            return false;
        }
        corroborated |= *first.get_or_insert(protocol) != protocol;
    }
    corroborated
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn carrier_trial_requires_fresh_success_without_subsequent_failure() {
        let now = Instant::now();
        let mut s = Selector::default();
        let trial = |s: &Selector, at| s.unproven_with_fallback("b", "a", at);
        let _pending = s.opening("a", now);
        assert!(!trial(&s, now));
        s.success("a".into(), Duration::ZERO, now);
        assert!(trial(&s, now));
        assert!(!trial(&s, now + SAMPLE_TTL));
        s.failure("a".into(), now);
        assert!(!trial(&s, now));
        s.success("a".into(), Duration::ZERO, now);
        s.success("b".into(), Duration::ZERO, now);
        assert!(!trial(&s, now));
        s.network_changed();
        assert!(!trial(&s, now));
    }
    #[test]
    fn concurrent_bootstrap_counts_inflight_opens_and_cancellation_releases_their_place() {
        let now = Instant::now();
        let mut selector = Selector::default();
        let rank = |selector: &Selector| {
            let mut candidates = vec![("a".into(), ()), ("b".into(), ())];
            selector.rank(
                "scope",
                &mut candidates,
                Strategy::Auto,
                Objective::FirstByte,
                now,
            );
            candidates[0].0.clone()
        };
        assert_eq!(rank(&selector), "a");
        let a = selector.opening("a", now);
        assert_eq!(rank(&selector), "b");
        let b = selector.opening("b", now);
        drop(a);
        assert_eq!(rank(&selector), "a");
        drop(b);
        assert_eq!(rank(&selector), "a");
        assert!(
            selector
                .health
                .values()
                .all(|health| health.open.len(now) == 0)
        );
    }
    #[test]
    fn passive_bootstrap_samples_each_candidate_and_expires_stale_results() {
        let mut selector = Selector::default();
        let now = Instant::now();
        let keys = vec!["a".into(), "b".into(), "c".into()];
        for _ in 0..MIN_SAMPLES {
            for expected in &keys {
                let ordered = selector.order(&keys, Strategy::Auto, now);
                assert_eq!(&ordered[0], expected);
                selector.success(expected.clone(), Duration::from_millis(10), now);
            }
        }
        let later = now + SAMPLE_TTL;
        selector.success("a".into(), Duration::from_millis(10), later);
        assert_eq!(selector.order(&keys, Strategy::Auto, later)[0], "b");
        assert_eq!(selector.order(&keys, Strategy::Manual, later), vec!["a"]);
        assert_eq!(selector.order(&keys, Strategy::Fallback, later), keys);
    }
    #[test]
    fn cooldown_diagnostics_do_not_expose_keys_or_change_probe_state() {
        let mut selector = Selector::default();
        let now = Instant::now();
        selector.failure("private-address".into(), now);
        selector.failure("private-address".into(), now);
        let first = selector.cooldowns("address", now);
        assert_eq!(first.cooling_scopes, 1);
        assert_eq!(first.max_retry_after_ms, 20_000);
        let expired = selector.cooldowns("address", now + Duration::from_secs(21));
        assert_eq!(expired.awaiting_confirmation_scopes, 1);
        assert!(
            !serde_json::to_string(&expired)
                .expect("view")
                .contains("private-address")
        );
    }
    #[test]
    fn unknown_candidates_keep_configured_order_and_contexts_do_not_share_failures() {
        let mut selector = Selector::default();
        let now = Instant::now();
        for _ in 0..5 {
            selector.success("tcp-v4".into(), Duration::from_millis(5), now);
        }
        selector.network_changed();
        for _ in 0..5 {
            selector.success("udp-v6".into(), Duration::from_millis(1), now);
        }
        let keys = vec!["tcp-v4".into(), "udp-v6".into()];
        assert_eq!(
            selector.order(&keys, Strategy::Auto, now + Duration::from_secs(31)),
            keys
        );
        selector.failure("udp-v6".into(), now);
        selector.failure("udp-v6".into(), now);
        assert_eq!(
            selector.order(&keys, Strategy::Fallback, now),
            vec!["tcp-v4"]
        );
        assert_eq!(
            selector.order(&["new-network-udp-v6".into()], Strategy::Fallback, now),
            vec!["new-network-udp-v6"]
        );
    }
    #[test]
    fn observations_from_old_configurations_are_bounded() {
        let mut selector = Selector::default();
        let now = Instant::now();
        for i in 0..2048 {
            selector.failure(i.to_string(), now + Duration::from_millis(i));
        }
        assert_eq!(selector.health.len(), 512);
    }

    #[test]
    fn auto_switches_on_material_improvement_without_waiting_for_a_timer() {
        let now = Instant::now();
        let mut selector = Selector::default();
        for _ in 0..MIN_SAMPLES {
            for (key, latency, rate, coverage) in [("a", 90, 100., 0.95), ("b", 10, 50., 0.7)] {
                selector.success_in(key, key.into(), Duration::from_millis(20), now);
                selector.observe(key, Sample::FirstByte(Duration::from_millis(latency)));
                selector.observe(key, Sample::Goodput(rate));
                selector.observe(key, Sample::DatagramCoverage(coverage));
            }
        }
        let first = |scope, goal, secs| {
            let mut members = vec![(String::from("a"), ()), (String::from("b"), ())];
            let reason = selector.rank(
                scope,
                &mut members,
                Strategy::Auto,
                goal,
                now + Duration::from_secs(secs),
            );
            (members.remove(0).0, reason)
        };
        assert_eq!(
            first("a", Objective::FirstByte, 1),
            ("b".into(), "FIRST_BYTE_P95")
        );
        assert_eq!(
            first("b", Objective::Goodput, 1),
            ("a".into(), "APPLICATION_GOODPUT")
        );
        assert_eq!(
            first("a", Objective::FirstByte, 31),
            ("b".into(), "FIRST_BYTE_P95")
        );
        assert_eq!(
            first("b", Objective::Goodput, 31),
            ("a".into(), "APPLICATION_GOODPUT")
        );
        assert_eq!(
            first("b", Objective::DatagramCoverage, 31),
            ("a".into(), "UDP_SEQUENCE_COVERAGE")
        );
        assert_eq!(
            first("b", Objective::Open, 31),
            ("b".into(), "STABILITY_HOLD")
        );
    }

    #[test]
    fn latency_requires_both_absolute_and_relative_improvement() {
        for goal in [Objective::Open, Objective::FirstByte] {
            assert!(!goal.improves(0.050, 0.100));
            assert!(!goal.improves(0.400, 0.500));
            assert!(!goal.improves(0.010, 0.040));
            assert!(goal.improves(0.049, 0.100));
        }
        assert!(Objective::Goodput.improves(0.001, 0.002));
        assert!(Objective::DatagramCoverage.improves(0.001, 0.002));
    }

    #[test]
    fn slow_threshold_is_strict_and_preserves_unknown_and_fallback_order() {
        let now = Instant::now();
        let mut s = Selector::default();
        let rates = [("low", 15.), ("half", 50.), ("lower", 10.), ("best", 100.)];
        for (key, kib) in rates {
            s.success(key.into(), Duration::ZERO, now);
            for _ in 0..MIN_SAMPLES {
                s.observe(key, Sample::Goodput(kib * 1024.));
            }
        }
        let mut paths = ["low", "unknown", "half", "lower", "best"].map(|k| (k.to_string(), ()));
        assert_eq!(
            s.prefer_responsive_tcp(&mut paths, Objective::FirstByte, now, |_| None),
            3
        );
        assert_eq!(
            paths.map(|p| p.0),
            ["unknown", "half", "best", "low", "lower"]
        );
        for (key, kib) in [("usable", 64.), ("faster", 200.)] {
            s.success(key.into(), Duration::ZERO, now);
            for _ in 0..MIN_SAMPLES {
                s.observe(key, Sample::Goodput(kib * 1024.));
            }
        }
        let mut paths = [("usable".into(), ()), ("faster".into(), ())];
        assert_eq!(
            s.prefer_responsive_tcp(&mut paths, Objective::Goodput, now, |_| None),
            2
        );
    }

    #[test]
    fn carrier_evidence_needs_two_slow_protocols_in_the_same_eligible_set() {
        for (shared, other) in [(Carrier::H3, Carrier::H2), (Carrier::H2, Carrier::H3)] {
            let now = Instant::now();
            let mut s = Selector::default();
            let rank = |s: &Selector, goal, strategy, at| {
                let mut paths = vec![
                    ("trial".into(), (Protocol::Anchor, shared)),
                    ("q".into(), (Protocol::Quota, shared)),
                    ("f".into(), (Protocol::Folio, shared)),
                    ("fast".into(), (Protocol::Anchor, other)),
                ];
                s.rank_paths("node", &mut paths, strategy, goal, shared, at);
                paths.into_iter().map(|(key, _)| key).collect::<Vec<_>>()
            };
            let auto = |s: &Selector| rank(s, Objective::FirstByte, Strategy::Auto, now);
            let measure = |s: &mut Selector, key: &str, kib: f64| {
                s.success(key.into(), Duration::ZERO, now);
                for _ in 0..MIN_SAMPLES {
                    s.observe(key, Sample::Goodput(kib * 1024.));
                }
            };
            measure(&mut s, "fast", 120.);
            measure(&mut s, "q", 20.);
            assert_eq!(auto(&s)[0], "trial");
            measure(&mut s, "f", 30.);
            assert_eq!(auto(&s), ["fast", "trial", "q", "f"]);
            assert_eq!(rank(&s, Objective::Goodput, Strategy::Auto, now)[0], "fast");
            assert_eq!(
                rank(&s, Objective::DatagramCoverage, Strategy::Auto, now)[0],
                "trial"
            );
            assert_eq!(
                rank(&s, Objective::FirstByte, Strategy::Manual, now),
                ["trial"]
            );
            assert_eq!(
                rank(&s, Objective::FirstByte, Strategy::Fallback, now)[0],
                "trial"
            );
            let expired = Instant::now() + SAMPLE_TTL;
            assert_eq!(
                rank(&s, Objective::FirstByte, Strategy::Auto, expired)[0],
                "trial"
            );
            measure(&mut s, "trial", 100.);
            assert_eq!(auto(&s)[0], "trial", "own evidence takes precedence");
            s.path_reachable("trial");
            for _ in 0..2 {
                s.failure("q".into(), now);
            }
            assert_eq!(auto(&s), ["trial", "fast", "f"]);
            s.network_changed();
            assert_eq!(auto(&s), ["trial", "q", "f", "fast"]);
        }
    }

    #[test]
    fn sustained_slow_tcp_yields_even_during_bootstrap_but_remains_a_fallback() {
        let now = Instant::now();
        let mut selector = Selector::default();
        let rank = |s: &Selector, goal, strategy, at| {
            let mut paths = vec![("slow".into(), ()), ("fast".into(), ())];
            let reason = s.rank("scope", &mut paths, strategy, goal, at);
            (paths.into_iter().map(|p| p.0).collect::<Vec<_>>(), reason)
        };
        for (key, kib) in [("slow", 20.), ("fast", 100.)] {
            selector.success_in("scope", key.into(), Duration::from_millis(1), now);
            for _ in 0..MIN_SAMPLES - 1 {
                selector.observe(key, Sample::Goodput(kib * 1024.));
            }
        }
        let tcp = Objective::FirstByte;
        let auto = Strategy::Auto;
        selector.observe("slow", Sample::Goodput(20. * 1024.));
        assert_eq!(rank(&selector, tcp, auto, now).1, "PASSIVE_BOOTSTRAP");
        selector.observe("fast", Sample::Goodput(100. * 1024.));
        assert_eq!(
            rank(&selector, tcp, auto, now),
            (vec!["fast".into(), "slow".into()], "SLOW_TRANSFER")
        );
        assert_eq!(rank(&selector, tcp, Strategy::Fallback, now).0[0], "slow");
        assert_eq!(rank(&selector, tcp, Strategy::Manual, now).0, ["slow"]);
        assert_eq!(
            rank(&selector, Objective::DatagramCoverage, auto, now).0[0],
            "slow"
        );
        let expired = Instant::now() + SAMPLE_TTL;
        assert_eq!(rank(&selector, tcp, auto, expired).1, "PASSIVE_BOOTSTRAP");
        selector.network_changed();
        assert_eq!(rank(&selector, tcp, auto, now).0[0], "slow");
    }

    #[test]
    fn recovery_reservations_reject_stale_cached_concurrent_and_cancelled_reads() {
        let mut selector = Selector::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let stale = selector.probe("a", start).expect("healthy");
        for _ in 0..2 {
            selector.failure("a".into(), start);
        }
        selector.success("a".into(), Duration::ZERO, start);
        assert!(selector.probe("a", at(19)).is_none());
        let cancelled = selector.probe("a", at(20)).expect("due");
        assert!(selector.probe("a", at(22)).is_none());
        drop(cancelled);
        let first = selector.probe("a", at(22)).expect("released");
        assert!(!selector.confirmed("a", &stale, at(22)));
        assert!(!selector.confirmed("a", &first, at(22)));
        assert!(!selector.confirmed("a", &first, at(23)));
        let second = selector.probe("a", at(24)).expect("second demand");
        selector.failure("a".into(), at(24));
        assert!(!selector.confirmed("a", &second, at(70)));
        let current = selector.probe("a", at(70)).expect("new cooldown");
        assert!(!selector.confirmed("a", &current, at(70)));
        let next = selector.probe("a", at(71)).expect("separate demand");
        assert!(selector.confirmed("a", &next, at(71)));
        assert!(!selector.probe("a", at(71)).expect("available").fresh());
    }
}
