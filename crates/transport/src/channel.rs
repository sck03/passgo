use crate::{Error, Result};
#[cfg(test)]
#[path = "channel_tests.rs"]
mod tests;
use bytes::{Buf, Bytes};
use passgo_protocol::wire::{Decoder, Frame, PreparedFrame};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::AbortHandle,
};
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn invalidate(failed: &AtomicBool, active: &AtomicBool, tasks: &Tasks) {
    failed.store(true, Ordering::Relaxed);
    active.store(false, Ordering::Release);
    tasks.abort();
}

// A racing input error or external cancellation may interrupt the wait after
// the writer started a record. Only that request must become unusable.
struct InFlight<'a> {
    failed: &'a AtomicBool,
    active: &'a AtomicBool,
    tasks: &'a Tasks,
    completed: bool,
}
impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if !self.completed {
            invalidate(self.failed, self.active, self.tasks);
        }
    }
}
pub(crate) struct Outgoing {
    pub deadline: Option<tokio::time::Instant>,
    pub bytes: Option<Bytes>,
    // False only for a whole record skipped before its first write.
    pub done: oneshot::Sender<Result<bool>>,
}
pub struct Event {
    pub frame: Frame,
    pub native: bool,
}
pub(crate) struct RouteTable {
    send_capacity: usize,
    repair_pressure: RepairPressure,
    inbox_budget: Arc<crate::datagram::ConnectionBudget>,
    entries: Mutex<HashMap<u64, crate::datagram::Inbox>>,
    counters: NativeRoutingCounters,
}
#[derive(Default)]
struct NativeRoutingCounters {
    received: AtomicU64,
    matched: AtomicU64,
    unmatched: AtomicU64,
    malformed: AtomicU64,
}
/// Connection-wide HTTP/3 records, independent of business UDP delivery.
#[derive(Clone, Copy, serde::Serialize)]
pub struct NativeDatagramObservation {
    pub quic_congestion_window_bytes: u64,
    pub quic_congestion_events: u64,
    pub quic_path_mtu: u16,
    /// Quinn charges queued DATAGRAM payloads and their per-item metadata.
    pub datagram_send_capacity_bytes: usize,
    pub datagram_send_queued_bytes: usize,
    /// Counts failed eligibility checks, not repair rows or business packets.
    pub udp_repair_congestion_denials: u64,
    pub max_denied_repair_queue_bytes: u64,
    pub quic_udp_received: u64,
    pub quic_datagram_frames: u64,
    pub received_records: u64,
    pub matched_records: u64,
    pub unmatched_records: u64,
    pub malformed_records: u64,
}
// The QUIC event counter is cumulative. Forget earlier loss once a new
// datagram could clear the queue within the remaining repair lifetime.
#[derive(Default)]
struct RepairPressure {
    drained_events: AtomicU64,
    denials: AtomicU64,
    max_denied_queue: AtomicU64,
}
impl RepairPressure {
    fn permits(&self, queued: usize, path: &quinn::PathStats, left: Duration) -> bool {
        if left.is_zero() {
            return false;
        }
        let drained = self.drained_events.load(Ordering::Relaxed);
        if path.congestion_events <= drained {
            return true;
        }
        let window = u128::from(path.cwnd);
        let pending = queued as u128;
        let fits =
            pending.saturating_mul(path.rtt.as_nanos()) < window.saturating_mul(left.as_nanos());
        if queued <= usize::from(path.current_mtu) || (pending < window && fits) {
            // Allow one sparse original still waiting for the driver.
            // A delayed sample from another stream cannot roll this back.
            self.drained_events
                .fetch_max(path.congestion_events, Ordering::Relaxed);
            return true;
        }
        // A single congestion signal can be isolated loss. Suppress only
        // on repeated signals while a full window is pending and estimated
        // queueing time reaches the original repair deadline.
        if path.congestion_events - drained == 1 || window == 0 || pending < window || fits {
            return true;
        }
        self.max_denied_queue
            .fetch_max(queued as u64, Ordering::Relaxed);
        self.denials.fetch_add(1, Ordering::Release);
        false
    }

    fn denied(&self) -> (u64, u64) {
        let count = self.denials.load(Ordering::Acquire);
        if count == 0 {
            (0, 0)
        } else {
            (count, self.max_denied_queue.load(Ordering::Relaxed))
        }
    }
}

impl RouteTable {
    // Only a scheduling hint. The measured memory includes per-item costs
    // and excludes packets already in flight. It never gates original data.
    fn queued_with_headroom(&self, conn: &quinn::Connection) -> Option<usize> {
        let free = conn.datagram_send_buffer_space();
        (free >= self.send_capacity / 2).then(|| self.send_capacity.saturating_sub(free))
    }

    pub(crate) fn submission_backlogged(&self, conn: &quinn::Connection) -> bool {
        self.queued_with_headroom(conn).is_none_or(|bytes| {
            if bytes == 0 {
                return false;
            }
            let window = conn.stats().path.cwnd;
            window != 0 && bytes as u64 >= window
        })
    }
    pub(crate) fn observation(&self, conn: &quinn::Connection) -> NativeDatagramObservation {
        let stats = conn.stats();
        let (udp_repair_congestion_denials, max_denied_repair_queue_bytes) =
            self.repair_pressure.denied();
        NativeDatagramObservation {
            quic_congestion_window_bytes: stats.path.cwnd,
            quic_congestion_events: stats.path.congestion_events,
            quic_path_mtu: stats.path.current_mtu,
            datagram_send_capacity_bytes: self.send_capacity,
            datagram_send_queued_bytes: self
                .send_capacity
                .saturating_sub(conn.datagram_send_buffer_space()),
            udp_repair_congestion_denials,
            max_denied_repair_queue_bytes,
            quic_udp_received: stats.udp_rx.datagrams,
            quic_datagram_frames: stats.frame_rx.datagram,
            received_records: self.counters.received.load(Ordering::Relaxed),
            matched_records: self.counters.matched.load(Ordering::Relaxed),
            unmatched_records: self.counters.unmatched.load(Ordering::Relaxed),
            malformed_records: self.counters.malformed.load(Ordering::Relaxed),
        }
    }
    pub fn inbox(
        &self,
    ) -> (
        crate::datagram::Inbox,
        mpsc::UnboundedReceiver<crate::datagram::Datagram>,
    ) {
        crate::datagram::channel(self.inbox_budget.clone())
    }

    pub fn lock(
        &self,
    ) -> std::sync::LockResult<std::sync::MutexGuard<'_, HashMap<u64, crate::datagram::Inbox>>>
    {
        self.entries.lock()
    }
}
pub(crate) type Routes = Arc<RouteTable>;
pub(crate) fn routes(conn: &quinn::Connection) -> Routes {
    // Sample once before any CONNECT can enqueue a datagram. Both sides
    // configure symmetric QUIC queues, shared by every stream on this route.
    let send_capacity = conn.datagram_send_buffer_space();
    Arc::new(RouteTable {
        send_capacity,
        repair_pressure: RepairPressure {
            drained_events: AtomicU64::new(conn.stats().path.congestion_events),
            ..RepairPressure::default()
        },
        inbox_budget: Arc::new(crate::datagram::ConnectionBudget::new(send_capacity)),
        entries: Mutex::new(HashMap::new()),
        counters: NativeRoutingCounters::default(),
    })
}
pub(crate) struct Route {
    pub routes: Routes,
    pub id: u64,
}
impl Drop for Route {
    fn drop(&mut self) {
        if let Ok(mut map) = self.routes.lock() {
            map.remove(&self.id);
        }
    }
}
pub(crate) struct Tasks(pub Vec<AbortHandle>);
impl Tasks {
    fn abort(&self) {
        for task in &self.0 {
            task.abort();
        }
    }
}
impl Drop for Tasks {
    fn drop(&mut self) {
        self.abort();
    }
}
/// Cancelling an H3 writer must reset it; dropping Quinn's send half alone can
/// emit a clean FIN even though core never confirmed the protocol half-closes.
pub(crate) struct ResetOnDrop<T, F: FnMut(&mut T)> {
    pub stream: T,
    finished: bool,
    reset: F,
}
impl<T, F: FnMut(&mut T)> ResetOnDrop<T, F> {
    pub fn disarm(&mut self) {
        self.finished = true;
    }
    pub fn new(stream: T, reset: F) -> Self {
        Self {
            stream,
            finished: false,
            reset,
        }
    }
}
impl<T, F: FnMut(&mut T)> Drop for ResetOnDrop<T, F> {
    fn drop(&mut self) {
        if !self.finished {
            (self.reset)(&mut self.stream);
        }
    }
}
pub(crate) struct Request(Arc<crate::ClientConnection>);
impl Request {
    /// The transition from idle must be sampled in the reservation CAS.
    /// Checking a second time can make two racing callers both see a busy peer.
    pub(crate) fn acquire(
        connection: Arc<crate::ClientConnection>,
        limit: usize,
    ) -> Result<(Self, bool)> {
        let mut used = connection.streams.load(Ordering::Relaxed);
        loop {
            if used >= limit {
                return Err(Error::Busy);
            }
            match connection.streams.compare_exchange_weak(
                used,
                used + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(current) => used = current,
            }
        }
        Ok((Self(connection), used == 0))
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        self.0.streams.fetch_sub(1, Ordering::Relaxed);
    }
}
pub struct Stream {
    pub(crate) paired: Option<Box<Stream>>,
    pub(crate) pair_outbound: bool,
    pub(crate) pair_eof: [bool; 2],
    pub(crate) activity: Option<crate::lifecycle::Active>,
    pub(crate) _request: Option<Request>,
    pub trace: crate::TraceId,
    pub carrier: crate::Carrier,
    pub(crate) tx: mpsc::Sender<Outgoing>,
    pub(crate) rx: mpsc::Receiver<Result<Event>>,
    pub(crate) native_rx: Option<mpsc::UnboundedReceiver<crate::datagram::Datagram>>,
    pub(crate) native_next: bool,
    pub(crate) native_active: Arc<AtomicBool>,
    pub(crate) datagram: Option<(quinn::Connection, h3::quic::StreamId)>,
    pub(crate) _route: Option<Route>,
    pub(crate) _tasks: Tasks,
    pub(crate) _connection: Option<Arc<crate::ClientConnection>>,
    pub peer: std::net::SocketAddr,
    pub datagram_counters: Arc<crate::DatagramCounters>,
    pub(crate) failed: AtomicBool,
}
impl Stream {
    /// Pair existing request owners. No target, authentication or new task lives here.
    pub fn pair(&mut self, mut download: Stream, outbound: bool) -> Result<()> {
        if self.paired.is_some() || download.paired.is_some() || self.failed.load(Ordering::Relaxed)
        {
            return Err(Error::Capability);
        }
        self._tasks.0.append(&mut download._tasks.0);
        self.paired = Some(Box::new(download));
        self.pair_outbound = outbound;
        Ok(())
    }
    pub fn download_carrier(&self) -> crate::Carrier {
        self.paired
            .as_ref()
            .map_or(self.carrier, |stream| stream.carrier)
    }
    pub fn download_peer(&self) -> std::net::SocketAddr {
        self.paired.as_ref().map_or(self.peer, |stream| stream.peer)
    }
    pub fn download_connection(
        &self,
        native: bool,
    ) -> Option<std::sync::Weak<crate::ClientConnection>> {
        let stream = if native {
            self
        } else {
            self.paired.as_deref().unwrap_or(self)
        };
        stream._connection.as_ref().map(Arc::downgrade)
    }
    pub fn is_paired(&self) -> bool {
        self.paired.is_some()
    }
    fn check_live(&self) -> Result<()> {
        if self.failed.load(Ordering::Relaxed) {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }
    pub fn path_sample(&self) -> Option<passgo_protocol::folio::PathSample> {
        self.datagram
            .as_ref()
            .filter(|(conn, _)| conn.close_reason().is_none())
            .map(|(conn, _)| crate::path_sample(conn))
    }
    pub fn connection_failure_reason(&self) -> Option<&'static str> {
        self._connection
            .as_ref()
            .and_then(|connection| connection.failure_reason())
    }
    pub fn activate_with_budget(&self, budget: Arc<dyn crate::DatagramBudget>) {
        if let Some(route) = &self._route
            && let Ok(routes) = route.routes.lock()
            && let Some(inbox) = routes.get(&route.id)
        {
            let _ = inbox.budget.set(budget);
            self.activate_datagrams();
        }
    }
    /// Admit bounded native bytes after local authorization. A client waiting
    /// for OPEN/ATTACH must use recv_control until the peer's reply is validated.
    pub fn activate_datagrams(&self) {
        self.native_active.store(
            self.datagram.is_some() && !self.failed.load(Ordering::Relaxed),
            Ordering::Release,
        );
    }
    /// Terminal exchanges consume only ordered control frames. Release queued
    /// native records immediately and stop admitting new ones on this request.
    pub fn stop_datagrams(&mut self) {
        self.native_active.store(false, Ordering::Release);
        self.native_rx = None;
        if let Some(paired) = &mut self.paired {
            paired.stop_datagrams();
        }
    }
    pub fn native_limit(&self) -> usize {
        self.datagram
            .as_ref()
            .map_or(0, |(conn, _)| native_limit(conn))
    }
    /// A UDP repair shares a FIFO with originals and has a short useful life.
    /// TCP retains its separate reliable recovery and memory pressure policy.
    pub fn parity_ready(&self, udp_remaining: Option<Duration>) -> bool {
        self.datagram
            .as_ref()
            .zip(self._route.as_ref())
            .is_some_and(|((conn, _), route)| {
                let routes = &route.routes;
                routes.queued_with_headroom(conn).is_some_and(|queued| {
                    udp_remaining.is_none_or(|left| {
                        routes
                            .repair_pressure
                            .permits(queued, &conn.stats().path, left)
                    })
                })
            })
    }
    pub async fn send(&self, frame: &Frame) -> Result<()> {
        self.send_encoded(frame.record()?).await
    }
    /// Send an already encoded record so the core can charge its exact size once.
    pub async fn send_encoded(&self, record: Bytes) -> Result<()> {
        self.send_record(Some(record)).await
    }
    /// While the writer waits for HTTP credit, let the owner consume reliable
    /// records in order. No second queue, concurrent writer or native delivery.
    /// Returning false leaves the rest (including EOF) for the normal reader.
    pub async fn send_encoded_duplex<E: From<Error>>(
        &mut self,
        record: Bytes,
        mut receive: impl FnMut(Frame) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        self.check_live()?;
        let mut guard = InFlight {
            failed: &self.failed,
            active: &self.native_active,
            tasks: &self._tasks,
            completed: false,
        };
        let (tx, mut secondary) = match self.paired.as_mut() {
            Some(stream) => (
                if self.pair_outbound {
                    &stream.tx
                } else {
                    &self.tx
                },
                Some(&mut stream.rx),
            ),
            None => (&self.tx, None),
        };
        let sending = tokio::time::timeout(SEND_TIMEOUT, Self::submit_record(tx, Some(record)));
        tokio::pin!(sending);
        let mut reading = true;
        loop {
            if secondary.is_some() && self.pair_eof == [true, true] {
                return Err(Error::Eof.into());
            }
            tokio::select! { biased;
                result = &mut sending => {
                    result.map_err(|_| Error::Timeout)??;
                    guard.completed = true;
                    return Ok(());
                }
                next = self.rx.recv(), if reading && !self.pair_eof[0] => {
                    match next.ok_or(Error::Closed)? {
                        Err(Error::Eof) if secondary.is_some() => self.pair_eof[0] = true,
                        event => reading = receive(event?.frame)?,
                    }
                }
                next = async { secondary.as_mut().expect("paired receiver").recv().await }, if reading && secondary.is_some() && !self.pair_eof[1] => {
                    match next.ok_or(Error::Closed)? {
                        Err(Error::Eof) => self.pair_eof[1] = true,
                        event => reading = receive(event?.frame)?,
                    }
                }
            }
        }
    }
    /// Return false if the entire record expired before its first write.
    /// Never cancel/replay a reliable record after transmission has started.
    pub async fn send_expiring(
        &self,
        bytes: Bytes,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<bool> {
        let tx = if self.pair_outbound {
            &self.paired.as_ref().expect("paired sender").tx
        } else {
            &self.tx
        };
        self.bounded_send(async {
            let (done, wait) = oneshot::channel();
            let message = Outgoing {
                bytes: Some(bytes),
                done,
                deadline,
            };
            if let Some(deadline) = deadline {
                match tokio::time::timeout_at(deadline, tx.send(message)).await {
                    Err(_) => return Ok(false),
                    Ok(result) => result.map_err(|_| Error::Closed)?,
                }
            } else {
                tx.send(message).await.map_err(|_| Error::Closed)?;
            }
            // Packet age can skip an unstarted record. Once started, the writer
            // must complete it or reset this request at the transport stall bound.
            wait.await.map_err(|_| Error::Closed)?
        })
        .await
    }
    pub async fn finish(&self) -> Result<()> {
        self.bounded_send(Self::submit_record(&self.tx, None))
            .await?;
        if let Some(stream) = &self.paired {
            self.bounded_send(Self::submit_record(&stream.tx, None))
                .await?;
        }
        Ok(())
    }
    async fn send_record(&self, bytes: Option<Bytes>) -> Result<()> {
        let tx = if self.pair_outbound {
            &self.paired.as_ref().expect("paired sender").tx
        } else {
            &self.tx
        };
        self.bounded_send(Self::submit_record(tx, bytes)).await
    }
    async fn bounded_send<T>(
        &self,
        sending: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        self.check_live()?;
        match tokio::time::timeout(SEND_TIMEOUT, sending).await {
            Ok(result) => result,
            Err(_) => {
                invalidate(&self.failed, &self.native_active, &self._tasks);
                Err(Error::Timeout)
            }
        }
    }
    async fn submit_record(tx: &mpsc::Sender<Outgoing>, bytes: Option<Bytes>) -> Result<()> {
        let (done, wait) = oneshot::channel();
        tx.send(Outgoing {
            bytes,
            done,
            deadline: None,
        })
        .await
        .map_err(|_| Error::Closed)?;
        wait.await.map_err(|_| Error::Closed)?.map(|_| ())
    }
    pub async fn send_native(&self, frame: &Frame) -> Result<()> {
        self.send_datagram(frame.prepare()?, None).await.map(|_| ())
    }
    /// True means QUIC accepted the whole datagram, not that it was delivered.
    /// False is only possible before local submission at a packet deadline.
    pub async fn send_datagram(
        &self,
        payload: PreparedFrame<'_>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<bool> {
        self.check_live()?;
        let (conn, id) = self.datagram.as_ref().ok_or(Error::Capability)?;
        if payload.body_len() > self.native_limit() {
            self.datagram_counters
                .too_large
                .fetch_add(1, Ordering::Relaxed);
            return Err(Error::Wire(passgo_protocol::Error::TooLarge));
        }
        let bytes = encode_datagram(*id, payload)?;
        let started = std::time::Instant::now();
        let result = self
            .bounded_send(async {
                let sending = conn.send_datagram_wait(bytes);
                let Some(end) = deadline else {
                    return sending.await.map(|()| true).map_err(|_| Error::Closed);
                };
                // A blocked Quinn send retains the complete datagram until a
                // successful poll. timeout_at alone polls the sender first, so
                // a credit notification after expiry could submit stale data.
                let mut sending = std::pin::pin!(sending);
                let mut timer = std::pin::pin!(tokio::time::sleep_until(end));
                std::future::poll_fn(|cx| {
                    if tokio::time::Instant::now() >= end || timer.as_mut().poll(cx).is_ready() {
                        return std::task::Poll::Ready(Ok(false));
                    }
                    sending
                        .as_mut()
                        .poll(cx)
                        .map(|result| result.map(|()| true).map_err(|_| Error::Closed))
                })
                .await
            })
            .await;
        self.datagram_counters.send_wait_micros.fetch_add(
            started.elapsed().as_micros().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        if matches!(result, Ok(true)) {
            self.datagram_counters.sent.fetch_add(1, Ordering::Relaxed);
        } else if result.is_err() {
            self.datagram_counters
                .send_failed
                .fetch_add(1, Ordering::Relaxed);
        }
        result
    }
    pub async fn recv(&mut self) -> Result<Event> {
        self.check_live()?;
        if self.paired.is_some() {
            return self.recv_paired(true).await;
        }
        if let Some(native) = &mut self.native_rx {
            // Bound waiting in both directions when both queues stay ready.
            // A cancelled poll must not spend a turn. Control-only reads
            // during OPEN/ATTACH do not dequeue or reprioritize datagrams.
            let event = if self.native_next {
                tokio::select! { biased;
                    event = native.recv() => event.ok_or(Error::Closed)?.decode(),
                    event = self.rx.recv() => event.ok_or(Error::Closed)?,
                }
            } else {
                tokio::select! { biased;
                    event = self.rx.recv() => event.ok_or(Error::Closed)?,
                    event = native.recv() => event.ok_or(Error::Closed)?.decode(),
                }
            }?;
            self.native_next = !event.native;
            Ok(event)
        } else {
            self.rx.recv().await.ok_or(Error::Closed)?
        }
    }
    /// Reliable control and datagrams have independent network ordering. Keep
    /// early native replies quarantined instead of dropping or interpreting
    /// them as OPEN/ATTACH responses.
    pub async fn recv_control(&mut self) -> Result<Event> {
        self.check_live()?;
        if self.paired.is_some() {
            return self.recv_paired(false).await;
        }
        self.rx.recv().await.ok_or(Error::Closed)?
    }
    async fn recv_paired(&mut self, native: bool) -> Result<Event> {
        loop {
            if self.pair_eof == [true, true] {
                return Err(Error::Eof);
            }
            let (index, event) = tokio::select! {
                next = self.rx.recv(), if !self.pair_eof[0] => (0,next),
                next = self.paired.as_mut().expect("paired receiver").rx.recv(), if !self.pair_eof[1] => (1,next),
                next = async { self.native_rx.as_mut().expect("native receiver").recv().await }, if native && self.native_rx.is_some() => {
                    return next.ok_or(Error::Closed)?.decode();
                }
            };
            match event.ok_or(Error::Closed)? {
                Err(Error::Eof) => self.pair_eof[index] = true,
                event => return event,
            }
        }
    }
}
fn encode_datagram(id: h3::quic::StreamId, payload: PreparedFrame<'_>) -> Result<Bytes> {
    // Ask the HTTP/3 codec for just the quarter-stream ID. Keep the header
    // on the stack and serialize the body into Quinn's final buffer.
    let mut header = h3_datagram::datagram::Datagram::new(id, Bytes::new()).encode();
    let n = header.remaining();
    let mut prefix = [0; 8];
    header.copy_to_slice(prefix.get_mut(..n).ok_or(Error::Capability)?);
    Ok(payload.encode_after(&prefix[..n])?)
}
pub(crate) fn native_limit(conn: &quinn::Connection) -> usize {
    conn.max_datagram_size().unwrap_or(0).saturating_sub(8)
}
pub(crate) async fn deliver(
    decoder: &mut Decoder,
    data: &[u8],
    tx: &mpsc::Sender<Result<Event>>,
) -> Result<()> {
    decoder.push(data)?;
    while let Some(frame) = decoder.next_frame()? {
        tx.send(Ok(Event {
            frame,
            native: false,
        }))
        .await
        .map_err(|_| Error::Closed)?;
    }
    Ok(())
}
pub(crate) fn datagram_router(conn: quinn::Connection, routes: Routes) -> AbortHandle {
    tokio::spawn(async move {
        while let Ok(raw) = conn.read_datagram().await {
            routes.counters.received.fetch_add(1, Ordering::Relaxed);
            let Ok(d) = h3_datagram::datagram::Datagram::decode(raw) else {
                routes.counters.malformed.fetch_add(1, Ordering::Relaxed);
                conn.close(0x33u32.into(), b"invalid datagram");
                break;
            };
            let id = d.stream_id().into_inner();
            let route = routes.lock().ok().and_then(|m| m.get(&id).cloned());
            if let Some(route) = route {
                routes.counters.matched.fetch_add(1, Ordering::Relaxed);
                route.deliver(d.into_payload());
            } else {
                routes.counters.unmatched.fetch_add(1, Ordering::Relaxed);
            }
        }
    })
    .abort_handle()
}
