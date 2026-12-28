//! One bounded admission owner, with optional identity quotas and cancellable FIFO waits.
#[cfg(any(feature = "client", test))]
use crate::config::ClientResources;
use crate::{NATIVE_PACKET, Negotiated, STREAM_PACKET};
use crate::{Result, config::ServerResources};
use passgo_protocol::{Error as Reject, Kind, Mode, Protocol, WINDOW};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default, Clone, Copy)]
struct Counts {
    used: usize,
    bytes: usize,
    connection_bytes: usize,
    opening: usize,
    tcp: usize,
    udp: usize,
    detached: usize,
}
impl Counts {
    fn phase(&mut self, kind: Kind, phase: u8, add: bool) {
        let n = match phase {
            0 => &mut self.opening,
            2 => &mut self.detached,
            _ if kind == Kind::Tcp => &mut self.tcp,
            _ => &mut self.udp,
        };
        if add {
            *n += 1;
        } else {
            *n -= 1;
        }
    }
}
struct Waiting {
    id: u64,
    key: Arc<str>,
    bytes: usize,
}
#[derive(Default)]
struct State {
    total: Counts,
    #[cfg(any(feature = "client", test))]
    ingress_bytes: usize,
    groups: HashMap<Arc<str>, Counts>,
    waiting: VecDeque<Waiting>,
    next: u64,
}
pub struct Pool {
    limit: usize,
    buffer_limit: usize,
    group_limit: Option<usize>,
    overrides: BTreeMap<String, usize>,
    pending_limit: usize,
    group_pending: usize,
    timeout: Duration,
    state: Mutex<State>,
    changed: Notify,
}
pub struct Permit {
    pool: Arc<Pool>,
    key: Arc<str>,
    kind: Kind,
    bytes: usize,
    phase: AtomicU8,
}
/// Ingress queues and control sockets may exist before a target is known.
/// They share the client byte budget, but cannot consume the half kept for forwarding.
#[cfg(any(feature = "client", test))]
pub struct IngressReservation {
    pool: Arc<Pool>,
    bytes: usize,
}
pub struct ConnectionReservation {
    pool: Arc<Pool>,
    bytes: usize,
}
/// Incremental storage for credit published by a live flow. It never consumes
/// another flow/device count and remains owned until that flow has closed.
pub struct WindowReservation {
    pool: Arc<Pool>,
    bytes: usize,
}
impl WindowReservation {
    pub fn grow_window(&mut self, requested: usize, initial: usize, weight: usize) -> usize {
        let desired = requested.saturating_sub(initial).saturating_mul(weight);
        let mut state = self.pool.state.lock().expect("resource state");
        if self.pool.first_ready(&state).is_some() {
            return initial + self.bytes / weight;
        }
        let next =
            desired.min(self.bytes + self.pool.buffer_limit.saturating_sub(state.total.bytes));
        let next = next - next % weight;
        if next > self.bytes {
            state.total.bytes += next - self.bytes;
            self.bytes = next;
        }
        initial + self.bytes / weight
    }
    pub fn resize(&mut self, bytes: usize) -> bool {
        if bytes >= self.bytes {
            return self.grow(bytes);
        }
        let mut state = self.pool.state.lock().expect("resource state");
        state.total.bytes -= self.bytes - bytes;
        self.bytes = bytes;
        drop(state);
        self.pool.changed.notify_waiters();
        true
    }
    pub fn grow(&mut self, bytes: usize) -> bool {
        let additional = bytes.saturating_sub(self.bytes);
        if additional == 0 {
            return true;
        }
        let mut state = self.pool.state.lock().expect("resource state");
        if additional > self.pool.buffer_limit.saturating_sub(state.total.bytes)
            || self.pool.first_ready(&state).is_some()
        {
            return false;
        }
        state.total.bytes += additional;
        self.bytes = bytes;
        true
    }
}
impl Drop for WindowReservation {
    fn drop(&mut self) {
        let mut state = self.pool.state.lock().expect("resource state");
        state.total.bytes -= self.bytes;
        drop(state);
        self.pool.changed.notify_waiters();
    }
}
impl Drop for ConnectionReservation {
    fn drop(&mut self) {
        let mut state = self.pool.state.lock().expect("resource state");
        state.total.bytes -= self.bytes;
        state.total.connection_bytes -= self.bytes;
        drop(state);
        self.pool.changed.notify_waiters();
    }
}
#[cfg(any(feature = "client", test))]
impl Drop for IngressReservation {
    fn drop(&mut self) {
        let mut s = self.pool.state.lock().expect("resource state");
        s.total.bytes -= self.bytes;
        s.ingress_bytes -= self.bytes;
        drop(s);
        self.pool.changed.notify_waiters();
    }
}
struct Ticket {
    pool: Arc<Pool>,
    id: u64,
    armed: bool,
}
impl Drop for Ticket {
    fn drop(&mut self) {
        if self.armed {
            self.pool
                .state
                .lock()
                .expect("resource state")
                .waiting
                .retain(|w| w.id != self.id);
            self.pool.changed.notify_waiters();
        }
    }
}
impl Pool {
    pub fn buffer_limit(&self) -> usize {
        self.buffer_limit
    }
    pub fn window(self: &Arc<Self>) -> WindowReservation {
        WindowReservation {
            pool: self.clone(),
            bytes: 0,
        }
    }
    #[cfg(any(feature = "client", test))]
    pub fn client(c: &ClientResources) -> Arc<Self> {
        Self::new(
            c.flows,
            None,
            BTreeMap::new(),
            c.pending,
            c.pending,
            c.queue_ms,
            c.buffer_limit(),
        )
    }
    pub fn server(c: &ServerResources) -> Arc<Self> {
        Self::new(
            c.flows,
            c.device_flows,
            c.device_overrides.clone(),
            c.pending,
            if c.device_pending == 0 {
                c.pending
            } else {
                c.device_pending
            },
            c.queue_ms,
            c.buffer_limit(),
        )
    }
    fn new(
        limit: usize,
        group_limit: Option<usize>,
        overrides: BTreeMap<String, usize>,
        pending_limit: usize,
        group_pending: usize,
        ms: u64,
        buffer_limit: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            limit,
            buffer_limit,
            group_limit,
            overrides,
            pending_limit,
            group_pending,
            timeout: Duration::from_millis(ms),
            state: Mutex::new(State::default()),
            changed: Notify::new(),
        })
    }
    fn quota(&self, key: &str) -> Option<usize> {
        self.overrides.get(key).copied().or(self.group_limit)
    }
    /// Reserve bounded connection metadata/headers and QUIC datagram queues.
    /// Per-request windows remain charged by the existing flow reservation.
    /// This is controlled storage accounting, not a measurement of RSS or kernel buffers.
    pub fn try_connection(
        self: &Arc<Self>,
        carrier: passgo_transport::Carrier,
    ) -> Option<ConnectionReservation> {
        let bytes = 384 * 1024
            + if carrier == passgo_transport::Carrier::H3 {
                passgo_transport::Parameters::DATAGRAM_RESERVATION
            } else {
                0
            };
        let mut state = self.state.lock().expect("resource state");
        // A burst of authenticated idle transports must leave room for one
        // largest supported flow. The same pool continues to own all storage.
        let headroom = reservation(Kind::Udp, None, true, false).max(reservation(
            Kind::Tcp,
            None,
            true,
            false,
        ));
        if bytes > self.buffer_limit.saturating_sub(state.total.bytes)
            || bytes
                > self
                    .buffer_limit
                    .saturating_sub(headroom)
                    .saturating_sub(state.total.connection_bytes)
            || self.first_ready(&state).is_some()
        {
            return None;
        }
        state.total.bytes += bytes;
        state.total.connection_bytes += bytes;
        Some(ConnectionReservation {
            pool: self.clone(),
            bytes,
        })
    }
    #[cfg(any(feature = "client", test))]
    /// Split idle storage between both directions. Keep headroom for a burst
    /// of new flows, then reduce the share as concurrency and pressure rise.
    /// This is an estimate only. Admission rechecks the exact charge atomically.
    pub fn direction_share(&self, ingress: bool) -> usize {
        let s = self.state.lock().expect("resource state");
        let mut free = self.buffer_limit.saturating_sub(s.total.bytes);
        if ingress {
            free = free.min((self.buffer_limit / 2).saturating_sub(s.ingress_bytes));
        }
        free / 2 / (64 + s.total.used)
    }
    #[cfg(any(feature = "client", test))]
    pub fn try_ingress(self: &Arc<Self>, bytes: usize) -> Option<IngressReservation> {
        let mut s = self.state.lock().expect("resource state");
        if bytes > self.buffer_limit / 2 - s.ingress_bytes
            || bytes > self.buffer_limit - s.total.bytes
            || self.first_ready(&s).is_some()
        {
            return None;
        }
        s.total.bytes += bytes;
        s.ingress_bytes += bytes;
        Some(IngressReservation {
            pool: self.clone(),
            bytes,
        })
    }
    fn available(&self, s: &State, key: &str, bytes: usize) -> bool {
        (self.limit == 0 || s.total.used < self.limit)
            && bytes <= self.buffer_limit.saturating_sub(s.total.bytes)
            && self
                .quota(key)
                .is_none_or(|limit| s.groups.get(key).map_or(0, |g| g.used) < limit)
    }
    fn first_ready(&self, s: &State) -> Option<u64> {
        s.waiting
            .iter()
            .find(|w| self.available(s, &w.key, w.bytes))
            .map(|w| w.id)
    }
    fn grant(self: &Arc<Self>, s: &mut State, key: Arc<str>, kind: Kind, bytes: usize) -> Permit {
        s.total.used += 1;
        s.total.bytes += bytes;
        s.total.phase(kind, 0, true);
        let group = s.groups.entry(key.clone()).or_default();
        group.used += 1;
        group.bytes += bytes;
        group.phase(kind, 0, true);
        Permit {
            pool: self.clone(),
            key,
            kind,
            bytes,
            phase: AtomicU8::new(0),
        }
    }
    #[cfg(test)]
    pub async fn acquire(self: &Arc<Self>, key: Arc<str>, kind: Kind) -> Result<Permit> {
        self.acquire_reserved_with(key, kind, reservation(kind, None, false, false), || {})
            .await
    }
    pub async fn acquire_reserved_with(
        self: &Arc<Self>,
        key: Arc<str>,
        kind: Kind,
        bytes: usize,
        on_queue: impl FnOnce(),
    ) -> Result<Permit> {
        let mut ticket = {
            let mut s = self.state.lock().expect("resource state");
            if self.available(&s, &key, bytes) && self.first_ready(&s).is_none() {
                return Ok(self.grant(&mut s, key, kind, bytes));
            }
            if self.timeout.is_zero() || self.pending_limit == 0 {
                return Err(if self.limit != 0 && s.total.used >= self.limit
                    || bytes > self.buffer_limit.saturating_sub(s.total.bytes)
                {
                    Reject::GlobalLimit
                } else {
                    Reject::DeviceLimit
                }
                .into());
            }
            if s.waiting.len() >= self.pending_limit
                || (self.group_pending < self.pending_limit
                    && s.waiting.iter().filter(|w| w.key == key).count() >= self.group_pending)
            {
                return Err(Reject::QueueLimit.into());
            }
            s.next = s.next.checked_add(1).ok_or(Reject::QueueLimit)?;
            let id = s.next;
            s.waiting.push_back(Waiting {
                id,
                key: key.clone(),
                bytes,
            });
            Ticket {
                pool: self.clone(),
                id,
                armed: true,
            }
        };
        on_queue();
        let waiting = async {
            loop {
                let changed = self.changed.notified();
                let permit = {
                    let mut s = self.state.lock().expect("resource state");
                    if self.first_ready(&s) == Some(ticket.id) {
                        s.waiting.retain(|w| w.id != ticket.id);
                        ticket.armed = false;
                        Some(self.grant(&mut s, key.clone(), kind, bytes))
                    } else {
                        None
                    }
                };
                if let Some(permit) = permit {
                    self.changed.notify_waiters();
                    return permit;
                }
                changed.await;
            }
        };
        tokio::time::timeout(self.timeout, waiting)
            .await
            .map_err(|_| Reject::QueueTimeout.into())
    }
    pub fn view(&self, key: Option<&str>) -> passgo_control::FlowCapacity {
        let s = self.state.lock().expect("resource state");
        let g = key.map_or(s.total, |key| {
            s.groups.get(key).copied().unwrap_or_default()
        });
        passgo_control::FlowCapacity {
            global_limit: self.limit,
            global_used: s.total.used,
            buffer_limit: self.buffer_limit,
            buffer_used: s.total.bytes,
            connection_buffer_used: s.total.connection_bytes,
            pending_limit: self.pending_limit,
            pending_used: s.waiting.len(),
            device_limit: key.and_then(|k| self.quota(k)),
            device_used: g.used,
            device_pending_limit: self.group_pending,
            device_pending_used: key.map_or(s.waiting.len(), |k| {
                s.waiting.iter().filter(|w| w.key.as_ref() == k).count()
            }),
            opening: g.opening,
            tcp: g.tcp,
            udp: g.udp,
            detached: g.detached,
        }
    }
}
impl Permit {
    /// Before OPEN we covered all offered paths. Only return excess after OK.
    #[cfg(any(feature = "client", test))]
    pub fn negotiated(&mut self, n: &Negotiated) {
        let bytes = negotiated_reservation(n);
        debug_assert!(bytes <= self.bytes);
        if bytes >= self.bytes {
            return;
        }
        let released = self.bytes - bytes;
        let mut s = self.pool.state.lock().expect("resource state");
        s.total.bytes -= released;
        s.groups.get_mut(&self.key).expect("resource owner").bytes -= released;
        self.bytes = bytes;
        drop(s);
        self.pool.changed.notify_waiters();
    }
    pub fn active(&self) {
        self.set_phase(1);
    }
    pub fn detached(&self) {
        self.set_phase(2);
    }
    fn set_phase(&self, phase: u8) {
        let mut s = self.pool.state.lock().expect("resource state");
        let old = self.phase.load(Ordering::Relaxed);
        if old != phase {
            s.total.phase(self.kind, old, false);
            s.total.phase(self.kind, phase, true);
            let g = s.groups.get_mut(&self.key).expect("resource owner");
            g.phase(self.kind, old, false);
            g.phase(self.kind, phase, true);
            self.phase.store(phase, Ordering::Relaxed);
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        let mut s = self.pool.state.lock().expect("resource state");
        let phase = self.phase.load(Ordering::Relaxed);
        s.total.used -= 1;
        s.total.bytes -= self.bytes;
        s.total.phase(self.kind, phase, false);
        let g = s.groups.get_mut(&self.key).expect("resource owner");
        g.used -= 1;
        g.bytes -= self.bytes;
        g.phase(self.kind, phase, false);
        if g.used == 0 {
            s.groups.remove(&self.key);
        }
        drop(s);
        self.pool.changed.notify_waiters();
    }
}

/// Task, socket and control metadata, independent of payload capacity.
pub const FLOW_METADATA: usize = 64 * 1024;

/// Reserve controlled per-flow buffer capacity before DNS or socket allocation.
/// This accounts for bounded queues/windows and repair storage, not process RSS
/// or shared TLS/QUIC/kernel buffers. A minimum reservation also bounds tasks.
pub fn reservation(kind: Kind, protocol: Option<Protocol>, repair: bool, native: bool) -> usize {
    let buffers = match kind {
        // Quota counts credit without retaining a copy for replay.
        Kind::Tcp
            if protocol == Some(Protocol::Quota)
                || !repair
                    && matches!(
                        protocol,
                        Some(Protocol::Folio | Protocol::Weave | Protocol::Mosaic)
                    ) =>
        {
            3 * WINDOW + 2 * 16384
        }
        Kind::Tcp => 4 * WINDOW + 2 * 16384,
        Kind::Udp => {
            16 * if native { NATIVE_PACKET } else { STREAM_PACKET } + 2 * WINDOW + STREAM_PACKET + 1
        }
    };
    let repair = repair && matches!(protocol, None | Some(Protocol::Folio | Protocol::Mosaic));
    buffers
        + FLOW_METADATA
        + if repair { 2 * 128 * 1024 + WINDOW } else { 0 }
        + if matches!(protocol, None | Some(Protocol::Weave)) {
            2 * WINDOW + 32768
        } else {
            0
        }
}
pub fn negotiated_reservation(n: &Negotiated) -> usize {
    // An Anchor lease can change carrier. Keep space for every permitted mode.
    let native = n.mode == Mode::NativeDgram
        && (n.p != Protocol::Anchor || !n.allowed.contains(&Mode::StreamDgram));
    let bytes = reservation(n.kind, Some(n.p), n.repair, native);
    if native && n.kind == Kind::Udp {
        bytes - 16 * NATIVE_PACKET.saturating_sub(n.max_packet)
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn elastic_storage_uses_available_credit_and_returns_every_byte() {
        let pool = Pool::new(0, None, BTreeMap::new(), 0, 0, 0, 128 * 1024);
        let flow = pool
            .acquire_reserved_with("owner".into(), Kind::Tcp, 64 * 1024, || {})
            .await
            .expect("flow");
        let mut storage = pool.window();
        assert_eq!(storage.grow_window(1024 * 1024, 64 * 1024, 2), 96 * 1024);
        assert_eq!(pool.view(None).global_used, 1);
        assert_eq!(pool.view(None).buffer_used, 128 * 1024);
        drop(storage);
        drop(flow);
        assert_eq!(pool.view(None).buffer_used, 0);
    }
    #[tokio::test]
    async fn connection_storage_shares_the_flow_budget_without_consuming_flow_or_device_counts() {
        let pool = Pool::new(0, None, BTreeMap::new(), 0, 0, 0, 2 * 1024 * 1024);
        let h2 = pool
            .try_connection(passgo_transport::Carrier::H2)
            .expect("H2 reservation");
        assert_eq!(pool.view(None).global_used, 0);
        assert_eq!(pool.view(None).buffer_used, 384 * 1024);
        let flow = pool
            .acquire_reserved_with("device".into(), Kind::Tcp, 640 * 1024, || {})
            .await
            .expect("remaining flow storage");
        drop(h2);
        drop(flow);
        assert_eq!(pool.view(None).buffer_used, 0);
        let h3 = pool
            .try_connection(passgo_transport::Carrier::H3)
            .expect("released storage");
        drop(h3);
        assert_eq!(pool.view(None).buffer_used, 0);
    }
    #[tokio::test]
    async fn idle_connection_reservations_leave_room_for_a_repair_flow() {
        for carrier in [passgo_transport::Carrier::H2, passgo_transport::Carrier::H3] {
            let pool = Pool::new(0, None, BTreeMap::new(), 0, 0, 0, 4 * 1024 * 1024);
            let mut connections = Vec::new();
            while let Some(connection) = pool.try_connection(carrier) {
                connections.push(connection);
            }
            assert!(!connections.is_empty());
            let bytes = reservation(Kind::Udp, None, true, false);
            let flow = pool
                .acquire_reserved_with("device".into(), Kind::Udp, bytes, || {})
                .await
                .expect("forwarding headroom");
            drop(flow);
            drop(connections);
            assert_eq!(pool.view(None).connection_buffer_used, 0);
            assert_eq!(pool.view(None).buffer_used, 0);
        }
    }
    #[tokio::test]
    async fn buffer_reservations_bound_memory_without_an_identity_or_flow_ceiling() {
        let pool = Pool::new(0, None, BTreeMap::new(), 0, 0, 0, 4);
        let a = pool
            .acquire_reserved_with("same".into(), Kind::Tcp, 3, || {})
            .await
            .expect("reserve");
        assert!(matches!(
            pool.acquire_reserved_with("same".into(), Kind::Udp, 2, || {})
                .await,
            Err(crate::Error::Protocol(Reject::GlobalLimit))
        ));
        let b = pool
            .acquire_reserved_with("same".into(), Kind::Udp, 1, || {})
            .await
            .expect("smaller flow fits");
        assert_eq!(pool.view(None).buffer_used, 4);
        drop(a);
        assert_eq!(pool.view(None).buffer_used, 1);
        drop(b);
        assert_eq!(pool.view(None).buffer_used, 0);
        assert_eq!(
            reservation(Kind::Udp, None, false, true),
            reservation(Kind::Udp, None, false, false)
        );
        let offer = passgo_protocol::session::Offer::udp(true);
        let frame = passgo_protocol::session::open_frame(
            Protocol::Quota,
            &passgo_protocol::Target::new("127.0.0.1", 1).expect("target"),
            &offer,
            16000,
        );
        let (_, session) =
            passgo_protocol::session::negotiate(&frame, 1200).expect("native negotiation");
        assert!(
            negotiated_reservation(&session.into())
                < reservation(Kind::Udp, Some(Protocol::Quota), false, true)
        );
        let tcp = |p, repair| reservation(Kind::Tcp, Some(p), repair, false);
        assert_eq!(
            tcp(Protocol::Quota, false) + WINDOW,
            tcp(Protocol::Anchor, false)
        );
        assert_eq!(tcp(Protocol::Anchor, false), tcp(Protocol::Anchor, true));
        assert!(tcp(Protocol::Folio, false) < tcp(Protocol::Folio, true));
    }
    #[tokio::test(start_paused = true)]
    async fn quotas_cancel_and_skip_a_full_identity_without_losing_global_fairness() {
        let pool = Pool::new(2, Some(1), BTreeMap::new(), 2, 1, 2000, usize::MAX);
        let a = pool.acquire("a".into(), Kind::Tcp).await.expect("a");
        let wait = pool.acquire("a".into(), Kind::Udp);
        tokio::pin!(wait);
        assert!(futures_util::poll!(&mut wait).is_pending());
        let b = pool
            .acquire("b".into(), Kind::Udp)
            .await
            .expect("other identity progresses");
        assert_eq!(pool.view(Some("a")).device_pending_used, 1);
        drop(a);
        let next = wait.await.expect("released quota");
        next.active();
        assert_eq!(pool.view(Some("a")).udp, 1);
        next.detached();
        assert_eq!(pool.view(Some("a")).detached, 1);
        drop(next);
        drop(b);
        assert_eq!(pool.view(None).global_used, 0);
        let held = pool.acquire("a".into(), Kind::Tcp).await.expect("hold");
        let waiting = pool.acquire("a".into(), Kind::Tcp);
        tokio::pin!(waiting);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        assert!(matches!(
            waiting.await,
            Err(crate::Error::Protocol(Reject::QueueTimeout))
        ));
        assert_eq!(pool.view(None).pending_used, 0);
        drop(held);
    }
    #[tokio::test]
    async fn default_identity_shares_the_global_pool_and_cancelled_waits_release_tickets() {
        let pool = Pool::new(2, None, BTreeMap::new(), 1, 1, 2000, usize::MAX);
        let a = pool.acquire("same".into(), Kind::Tcp).await.expect("first");
        let b = pool
            .acquire("same".into(), Kind::Udp)
            .await
            .expect("same identity can use both");
        {
            let wait = pool.acquire("same".into(), Kind::Tcp);
            tokio::pin!(wait);
            assert!(futures_util::poll!(&mut wait).is_pending());
        }
        assert_eq!(pool.view(None).pending_used, 0);
        drop(a);
        drop(b);
        assert_eq!(pool.view(None).global_used, 0);
    }
}
