use super::Link;
mod reliable;
#[cfg(test)]
mod tests;
use crate::Result;
use bytes::Bytes;
use passgo_protocol::{
    anchor::{ReceiveCursor, ReplayBuffer},
    folio::{AdaptiveRepair, Effects, Repairs, parity},
    quota::Credit,
    wire::Value as V,
    *,
};
pub use passgo_runtime::io::{BoxIo, Io};
use passgo_runtime::io::{TargetReader, TcpSocket};
use passgo_transport::Event;
use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
enum Reader {
    Local(ReadHalf<BoxIo>),
    Target(TargetReader),
}
impl Reader {
    async fn read_with_credit(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Local(_) if buffer.is_empty() => std::future::pending().await,
            Self::Local(reader) => reader.read(buffer).await,
            Self::Target(reader) => reader.read_with_credit(buffer).await,
        }
    }
}
enum Writer {
    Local(WriteHalf<BoxIo>),
    Target(Box<dyn AsyncWrite + Unpin + Send>),
}
pub enum Input {
    Data(Bytes),
    Eof,
    Wire(Event),
    Tick,
    Parity,
    Written(usize),
    Shutdown,
    Commit,
}
struct SentPage {
    symbols: Vec<Bytes>,
    end: u64,
    parity: Option<Bytes>,
    holes_observed: bool,
}
pub struct TcpState {
    pub(super) mosaic: Option<Box<super::mosaic::MosaicState>>,
    reader: Reader,
    writer: Writer,
    pub rx: ReceiveCursor,
    pub tx: ReplayBuffer,
    credit: Credit,
    pub(super) rx_limit: u64,
    window: passgo_protocol::window::Window,
    receive_storage: Option<crate::resources::WindowReservation>,
    send_storage: Option<crate::resources::WindowReservation>,
    send_window: usize,
    confirmed_tx: u64,
    pages: BTreeMap<u64, SentPage>,
    next_page: u64,
    repairs: Repairs,
    adaptive: AdaptiveRepair,
    pending_fin: Option<u64>,
    buffer: crate::memory::Buffer,
    pending: VecDeque<u8>,
    accepted: u64,
    write_progress: tokio::time::Instant,
    shutdown_deadline: Option<tokio::time::Instant>,
    commit_pending: bool,
    feedback_progress: tokio::time::Instant,
}
impl TcpState {
    fn retains_data(n: &super::Negotiated) -> bool {
        n.p.descriptor().resume || n.repair
    }
    pub fn new(io: BoxIo, link: &Link) -> Result<Self> {
        let (reader, writer) = tokio::io::split(io);
        Self::from_parts(Reader::Local(reader), Writer::Local(writer), link)
    }
    pub(crate) fn target(socket: TcpSocket, link: &Link) -> Result<Self> {
        Self::from_parts(
            Reader::Target(socket.reader),
            Writer::Target(socket.writer),
            link,
        )
    }
    fn from_parts(reader: Reader, writer: Writer, link: &Link) -> Result<Self> {
        // Peer's PMTU can differ. Validate against the authenticated record
        // contract and fund page metadata before credit is published.
        let mut repairs = Repairs::new(
            Kind::Tcp,
            super::NATIVE_PACKET.min(link.n.max_record.saturating_sub(128)),
        );
        repairs.grow_tcp_window(link.n.window.min(WINDOW));
        Ok(Self {
            mosaic: (link.n.p == Protocol::Mosaic && link.n.repair)
                .then(|| Box::new(super::mosaic::MosaicState::new(link))),
            reader,
            writer,
            rx: ReceiveCursor::default(),
            tx: ReplayBuffer::new(link.n.window.min(WINDOW)),
            credit: Credit::new(link.n.tx_grant)?,
            rx_limit: link.n.rx_grant,
            window: passgo_protocol::window::Window::new(
                link.n.window.min(WINDOW),
                link.n.window,
                std::time::Instant::now(),
            ),
            receive_storage: link.budget.window_reservation(),
            send_storage: link.budget.window_reservation(),
            send_window: link.n.window.min(WINDOW),
            confirmed_tx: 0,
            pages: BTreeMap::new(),
            next_page: 0,
            repairs,
            adaptive: AdaptiveRepair::default(),
            pending_fin: None,
            buffer: link.budget.buffer(),
            pending: VecDeque::new(),
            accepted: 0,
            write_progress: tokio::time::Instant::now(),
            shutdown_deadline: None,
            commit_pending: false,
            feedback_progress: tokio::time::Instant::now(),
        })
    }
    /// Local send and receive capacities only grow over the lifetime of a flow.
    #[cfg(feature = "client")]
    pub fn window_sizes(&self) -> (usize, usize) {
        (self.send_window, self.window.current())
    }
    pub fn finished(&self) -> bool {
        self.tx.fin.is_some() && self.tx.fin_acked && self.rx.fin.is_some()
    }
    #[cfg(feature = "client")]
    pub fn quiescent(&self, link: &Link) -> bool {
        self.pending.is_empty()
            && self.pending_fin.is_none()
            && !self.awaiting_feedback(link)
            && !self.commit_pending
            && self.pages.is_empty()
            && self
                .mosaic
                .as_ref()
                .is_none_or(|state| !state.receiver.pending())
    }
    /// In Quota, sending can release replay storage; only GRANT or FIN_ACK proves a peer write.
    pub fn committed_upload(&self, n: &super::Negotiated) -> u64 {
        if !Self::retains_data(n) && n.p != Protocol::Quota && !self.tx.fin_acked {
            return self.confirmed_tx;
        }
        if n.p == Protocol::Quota && !self.tx.fin_acked {
            if n.window > WINDOW {
                return self.confirmed_tx;
            }
            self.credit
                .granted
                .saturating_sub(n.window as u64)
                .min(self.credit.sent)
        } else {
            self.tx.base
        }
    }
    /// True means the peer cleanly ended HTTP. False leaves an Anchor server
    /// responsible for retaining the final byte/FIN state for a possible attach.
    pub async fn finish_confirmed(&mut self, link: &mut Link) -> Result<bool> {
        if !self.finished() {
            return Err(Error::Protocol.into());
        }
        // Keep the driver alive until the peer also closes: send completion can
        // mean queued bytes, and dropping the last connection could lose FIN_ACK.
        // Trailing control records still pass through the state machine.
        let result: Result<()> = tokio::time::timeout(Duration::from_secs(5), async {
            link.stream.finish().await?;
            loop {
                let event = link.stream.recv().await?;
                self.process(Input::Wire(event), link).await?;
            }
        })
        .await
        .map_err(|_| passgo_transport::Error::Timeout)?;
        match result {
            Err(crate::Error::Transport(passgo_transport::Error::Eof)) => Ok(true),
            Err(crate::Error::Transport(passgo_transport::Error::Closed)) => Ok(false),
            result => result.map(|()| true),
        }
    }
    pub async fn next(&mut self, link: &mut Link) -> Result<Input> {
        let mut cap = self
            .tx
            .available()
            .min(DATA_CHUNK)
            .min(link.n.max_record.saturating_sub(128));
        cap = cap.min(self.credit.available());
        cap =
            cap.min(self.send_window.saturating_sub(
                self.tx.next.saturating_sub(self.committed_upload(&link.n)) as usize,
            ));
        if link.n.repair && link.n.p == Protocol::Folio {
            let now = std::time::Instant::now();
            if self.adaptive.needs_sample(now)
                && let Some(sample) = link.stream.path_sample()
            {
                self.adaptive.observe(sample, now);
                self.repairs.set_tcp_wait(self.adaptive.repair_wait());
            }
            let payload = super::native_payload(link.stream.native_limit());
            if payload == 0 {
                return Err(Error::ModeUnavailable.into());
            }
            cap = cap.min(payload * self.adaptive.sources());
            if self.pages.len() >= passgo_protocol::folio::tcp_page_credit(self.send_window) {
                cap = 0
            }
        }
        let has_parity = self.pages.values().any(|p| p.parity.is_some());
        let pending = self.pending.as_slices().0;
        let _wait = link
            .budget
            .wait_for_tcp(cap == 0 && self.tx.fin.is_none(), self.pending.len());
        let deadline = self.repairs.deadline().map(tokio::time::Instant::from_std);
        let deadline = self
            .mosaic
            .as_ref()
            .and_then(|state| state.receiver.deadline())
            .map(tokio::time::Instant::from_std)
            .or(deadline);
        let awaiting_feedback = self.awaiting_feedback(link);
        let shutdown = self.pending_fin == Some(self.rx.written) && self.rx.fin.is_none();
        let write_deadline = if shutdown {
            // A long-idle write direction still gets time to finish. Keep this
            // deadline across reverse traffic, duplicate FINs and cancellation.
            *self
                .shutdown_deadline
                .get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_secs(30))
        } else {
            self.write_progress + Duration::from_secs(30)
        };
        tokio::select! {biased;
         _=tokio::time::sleep_until(deadline.unwrap_or(self.write_progress+Duration::from_secs(30))),if link.n.repair&&deadline.is_some()=>Ok(Input::Tick),
         _=tokio::time::sleep_until(write_deadline),if !pending.is_empty()||shutdown=>Err(Error::Timeout.into()),
         input=async {
             let writer: &mut (dyn AsyncWrite + Unpin + Send) = match &mut self.writer {
                 Writer::Local(writer) => writer,
                 Writer::Target(writer) => writer.as_mut(),
             };
             if shutdown {
                 writer.shutdown().await?;
                 Ok(Input::Shutdown)
             } else {
                 Ok(Input::Written(writer.write(pending).await?))
             }
         },if !pending.is_empty()||shutdown=>input,
         frame=link.stream.recv()=>Ok(Input::Wire(frame?)),
         _=tokio::time::sleep_until(self.feedback_progress+Duration::from_secs(30)),if awaiting_feedback=>Err(passgo_transport::Error::Timeout.into()),
         _=std::future::ready(()),if self.commit_pending=>Ok(Input::Commit),
         _=std::future::ready(()),if has_parity=>Ok(Input::Parity),
         read=self.reader.read_with_credit(&mut self.buffer[..cap]),if self.tx.fin.is_none()=>{
             let n=read?;
             if n==0 {Ok(Input::Eof)} else {Ok(Input::Data(Bytes::copy_from_slice(&self.buffer[..n])))}
         },
        }
    }
    pub async fn process(&mut self, input: Input, link: &mut Link) -> Result<()> {
        let committed = self.committed_upload(&link.n);
        let accepted = self.accepted;
        let awaiting = self.awaiting_feedback(link);
        let budget_before = link.local_budget_wait();
        let result = self.process_inner(input, link).await;
        let wait = Duration::from_micros(link.local_budget_wait().saturating_sub(budget_before));
        self.feedback_progress = self
            .feedback_progress
            .checked_add(wait)
            .unwrap_or_else(tokio::time::Instant::now);
        result?;
        if self.committed_upload(&link.n) > committed
            || !awaiting
            || self.mosaic.is_some() && self.accepted > accepted && self.tx.next == committed
        {
            self.feedback_progress = tokio::time::Instant::now();
        } else if self.awaiting_feedback(link)
            && tokio::time::Instant::now() >= self.feedback_progress + Duration::from_secs(30)
        {
            return Err(passgo_transport::Error::Timeout.into());
        }
        Ok(())
    }
    async fn process_inner(&mut self, input: Input, link: &mut Link) -> Result<()> {
        match input {
            Input::Written(n) => {
                if n == 0 {
                    return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
                }
                if n > self.pending.len() {
                    return Err(Error::Protocol.into());
                }
                self.pending.drain(..n);
                link.budget.socket_written(n);
                self.rx.advance(n)?;
                self.write_progress = tokio::time::Instant::now();
                // Coalesce consecutive short writes into the latest actual
                // cursor. Drain ready receive work before sending feedback.
                self.commit_pending = true;
            }
            Input::Commit => self.commit(link).await?,
            Input::Shutdown => {
                let offset = self.pending_fin.ok_or(Error::Protocol)?;
                self.rx.finish(offset)?;
            }
            Input::Data(data) => self.send_bytes(data, link).await?,
            Input::Eof => {
                let offset = self.tx.finish();
                self.send_reliable(link.bound("FIN", vec![V::U(offset)]), link)
                    .await?;
            }
            Input::Parity => {
                if let Some((id, page)) = self.pages.iter_mut().find(|(_, p)| p.parity.is_some())
                    && let Some(b) = page.parity.take()
                    && self.adaptive.parity_allowed()
                {
                    let size: usize = page.symbols.iter().map(Bytes::len).sum();
                    let base = page.end.checked_sub(size as u64).ok_or(Error::Protocol)?;
                    link.parity(&passgo_protocol::folio::parity_frame(
                        *id,
                        base,
                        page.symbols.iter().map(|symbol| symbol.len() as u64),
                        b,
                    ))
                    .await;
                }
            }
            Input::Tick => {
                if self.mosaic.is_some() {
                    return self.mosaic_tick(link).await;
                }
                let effects = self.repairs.tick(std::time::Instant::now())?;
                self.effects(effects, link).await?;
            }
            Input::Wire(event) => {
                let f = event.frame;
                if f.protocol != link.n.p {
                    return Err(Error::Protocol.into());
                }
                if self.mosaic.is_some()
                    && ["SOURCE", "CODE", "MAP", "NEED"].contains(&f.op.as_str())
                {
                    return self.mosaic_input(f, event.native, link).await;
                }
                if link.n.repair && ["SYMBOL", "PARITY", "SEAL", "FILL"].contains(&f.op.as_str()) {
                    if f.op == "SYMBOL"
                        && checked_add(f.uint(2)?, f.data(4)?.len())? > self.rx_limit
                    {
                        return Err(Error::Limit.into());
                    }
                    if f.op == "SEAL" {
                        let end = f.get(2)?.a()?.iter().try_fold(f.uint(1)?, |at, length| {
                            checked_add(
                                at,
                                usize::try_from(length.u()?).map_err(|_| Error::TooLarge)?,
                            )
                        })?;
                        if end > self.rx_limit {
                            return Err(Error::Limit.into());
                        }
                    }
                    let effects =
                        self.repairs
                            .input(&f, event.native, std::time::Instant::now())?;
                    link.stream.datagram_counters.repair_peak_bytes.fetch_max(
                        self.repairs.retained(),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    self.effects(effects, link).await?;
                    return self.finish_receive(link).await;
                }
                if event.native {
                    return Err(Error::Protocol.into());
                }
                match f.op.as_str() {
                    "NEED" if link.n.repair => {
                        let fields = link.fields(&f)?;
                        let id = fields[0].u()?;
                        let bits = fields[1].u()?;
                        let page = self.pages.get_mut(&id).ok_or(Error::Offset)?;
                        if bits == 0 || bits >= (1 << page.symbols.len()) {
                            return Err(Error::Protocol.into());
                        }
                        if !page.holes_observed {
                            self.adaptive.holes(page.symbols.len(), bits.count_ones());
                            page.holes_observed = true;
                        }
                        for (i, b) in page.symbols.iter().enumerate() {
                            if bits & (1 << i) != 0 {
                                link.send(&link.frame(
                                    "FILL",
                                    vec![V::U(id), V::U(i as u64), V::B(b.clone())],
                                ))
                                .await?;
                            }
                        }
                    }
                    "DONE" if link.n.repair => {
                        let fields = link.fields(&f)?;
                        if let Some(page) = self.pages.get_mut(&fields[0].u()?) {
                            page.parity = None;
                        }
                    }
                    _ => {
                        self.receive_reliable(&f, &link.n)?;
                        if f.op == "FILL_BYTES" {
                            link.stream.datagram_counters.repair_bytes.fetch_add(
                                f.data(1)?.len() as u64,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                        }
                    }
                }
            }
        }
        self.finish_receive(link).await
    }
    fn awaiting_feedback(&self, link: &Link) -> bool {
        self.tx.next > self.committed_upload(&link.n)
            || self.tx.fin.is_some() && !self.tx.fin_acked
            || self
                .mosaic
                .as_ref()
                .is_some_and(|m| m.receiver.awaiting_fill())
    }
    async fn send_bytes(&mut self, data: Bytes, link: &mut Link) -> Result<()> {
        if link.n.p != Protocol::Quota {
            self.credit.spend(data.len())?;
        }
        let offset = if link.n.p == Protocol::Quota {
            // Quota has independent credit and no resume. Do not copy data
            // into a replay buffer that would be discarded immediately.
            self.credit.spend(data.len())?;
            self.tx.append_unretained(data.len())?
        } else if Self::retains_data(&link.n) {
            self.tx.append(&data)?
        } else {
            self.tx.append_unretained(data.len())?
        };
        let size = super::native_payload(link.stream.native_limit());
        if let Some(state) = &mut self.mosaic {
            return state
                .send(offset, data, link, std::time::Instant::now())
                .await;
        }
        if !link.n.repair || data.len() <= size && self.pages.is_empty() {
            return self
                .send_reliable(link.bound("BYTES", vec![V::U(offset), V::B(data)]), link)
                .await;
        }
        if size == 0 {
            return Err(Error::ModeUnavailable.into());
        }
        let symbols: Vec<Bytes> = (0..data.len())
            .step_by(size)
            .map(|start| data.slice(start..(start + size).min(data.len())))
            .collect();
        let id = self.next_page;
        self.next_page = checked_add(self.next_page, 1)?;
        let mut at = offset;
        for (i, b) in symbols.iter().enumerate() {
            link.native(&link.frame(
                "SYMBOL",
                vec![
                    V::U(id),
                    V::U(i as u64),
                    V::U(at),
                    V::U(b.len() as u64),
                    V::B(b.clone()),
                ],
            ))
            .await?;
            at = checked_add(at, b.len())?;
        }
        link.send(&link.frame(
            "SEAL",
            vec![
                V::U(id),
                V::U(offset),
                V::A(symbols.iter().map(|b| V::U(b.len() as u64)).collect()),
                V::from("tcp"),
            ],
        ))
        .await?;
        let redundant = if symbols.len() > 1 && self.adaptive.parity_allowed() {
            Some(parity(&symbols)?)
        } else {
            None
        };
        self.pages.insert(
            id,
            SentPage {
                symbols,
                end: at,
                parity: redundant,
                holes_observed: false,
            },
        );
        Ok(())
    }
    pub(super) fn queue_bytes(&mut self, offset: u64, data: Bytes, window: usize) -> Result<()> {
        // Queue at most one advertised window, while polling both socket directions.
        // Only Written advances the committed cursor or releases Quota credit.
        let cursor = ReceiveCursor {
            written: self.accepted,
            fin: self.rx.fin,
        };
        let data = cursor.suffix(offset, data)?;
        let end = checked_add(self.accepted, data.len())?;
        if self.pending_fin.is_some_and(|fin| end > fin) {
            return Err(Error::Offset.into());
        }
        if end > checked_add(self.rx.written, window)? {
            return Err(Error::Limit.into());
        }
        if window > WINDOW && end > self.rx_limit {
            return Err(Error::Limit.into());
        }
        if data.is_empty() {
            self.commit_pending = true;
            return Ok(());
        }
        if self.pending.is_empty() {
            self.write_progress = tokio::time::Instant::now();
        }
        self.accepted = end;
        if self.pending.capacity() == 0 {
            self.pending.reserve_exact(data.len());
        }
        self.pending.extend(data);
        Ok(())
    }
    async fn commit(&mut self, link: &mut Link) -> Result<()> {
        if link.n.window > WINDOW {
            let now = std::time::Instant::now();
            let proposed = self.window.proposed(
                self.rx.written,
                self.pending.len(),
                now,
                link.stream.path_sample().map(|sample| sample.rtt),
            );
            if proposed > self.window.current()
                && let Some(storage) = &mut self.receive_storage
            {
                let weight = if link.n.p == Protocol::Folio && link.n.repair {
                    3
                } else {
                    2
                };
                let accepted = storage.grow_window(proposed, WINDOW, weight);
                if accepted > self.window.current() {
                    self.window.grow(accepted, self.rx.written, now);
                }
            }
            let granted = checked_add(self.rx.written, self.window.current())?.max(self.rx_limit);
            self.repairs.grow_tcp_window(self.window.current());
            self.commit_pending = false;
            self.rx_limit = granted;
            return self
                .send_reliable(
                    link.bound(
                        "CREDIT",
                        vec![
                            V::U(self.rx.written),
                            V::U(granted),
                            V::Bool(self.rx.fin.is_some()),
                        ],
                    ),
                    link,
                )
                .await;
        }
        let granted = checked_add(self.rx.written, link.n.window)?;
        let f = match link.n.p {
            Protocol::Anchor => link.bound(
                "COMMIT",
                vec![V::U(self.rx.written), V::Bool(self.rx.fin.is_some())],
            ),
            Protocol::Quota => link.frame("GRANT", vec![V::U(granted)]),
            Protocol::Folio | Protocol::Weave | Protocol::Mosaic => {
                link.frame("COMMIT", vec![V::U(self.rx.written)])
            }
        };
        // A peer can act on this grant before the writer completion wakes us.
        // Only actual writes contribute; a failed send ends the Quota request.
        self.commit_pending = false;
        self.rx_limit = granted;
        self.send_reliable(f, link).await
    }
    async fn effects(&mut self, effects: Effects, link: &Link) -> Result<()> {
        for (offset, data) in effects.data {
            self.queue_bytes(offset, data, link.n.window)?;
        }
        for f in effects.control {
            link.send(&f).await?;
        }
        Ok(())
    }
    pub(super) async fn finish_receive(&mut self, link: &mut Link) -> Result<()> {
        if let Some(offset) = self.pending_fin
            && offset == self.rx.written
        {
            // Poll write shutdown in next() alongside reverse reads and wire
            // input. A backpressured FIN must not stall the other direction.
            if self.rx.fin.is_none() {
                return Ok(());
            }
            self.send_reliable(link.bound("FIN_ACK", vec![V::U(offset)]), link)
                .await?;
            self.pending_fin = None;
        }
        Ok(())
    }
    pub async fn resume(&mut self, cursor: u64, fin: Option<u64>, link: &Link) -> Result<()> {
        self.tx.validate_resume(cursor, fin)?;
        self.pending.clear();
        self.accepted = self.rx.written;
        self.tx.acknowledge(cursor, fin.is_some())?;
        let data = self.tx.replay(cursor)?;
        let chunk_size = DATA_CHUNK.min(link.n.max_record.saturating_sub(128));
        for (start, chunk) in data.chunks(chunk_size).enumerate() {
            link.send(&link.bound(
                "BYTES",
                vec![
                    V::U(cursor + (start * chunk_size) as u64),
                    V::B(Bytes::copy_from_slice(chunk)),
                ],
            ))
            .await?;
        }
        if let Some(offset) = self.tx.fin
            && !self.tx.fin_acked
        {
            link.send(&link.bound("FIN", vec![V::U(offset)])).await?;
        }
        self.feedback_progress = tokio::time::Instant::now();
        Ok(())
    }
}
