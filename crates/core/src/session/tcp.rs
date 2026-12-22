use super::Link;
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
use passgo_transport::Event;
use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type BoxIo = Box<dyn Io>;
pub(crate) enum Input {
    Data(Bytes),
    Eof,
    Wire(Event),
    Tick,
    Parity,
    Written(usize),
    Commit,
}
struct SentPage {
    symbols: Vec<Bytes>,
    end: u64,
    parity: Option<Bytes>,
    holes_observed: bool,
}
pub(crate) struct TcpState {
    reader: ReadHalf<BoxIo>,
    writer: WriteHalf<BoxIo>,
    pub rx: ReceiveCursor,
    pub tx: ReplayBuffer,
    credit: Credit,
    rx_limit: u64,
    pages: BTreeMap<u64, SentPage>,
    next_page: u64,
    repairs: Repairs,
    adaptive: AdaptiveRepair,
    pending_fin: Option<u64>,
    buffer: crate::memory::Buffer,
    pending: VecDeque<u8>,
    accepted: u64,
    write_progress: tokio::time::Instant,
    commit_pending: bool,
    feedback_progress: tokio::time::Instant,
}
impl TcpState {
    pub fn new(io: BoxIo, link: &Link) -> Result<Self> {
        let (reader, writer) = tokio::io::split(io);
        Ok(Self {
            reader,
            writer,
            rx: ReceiveCursor::default(),
            tx: ReplayBuffer::new(link.n.window),
            credit: Credit::new(link.n.tx_grant)?,
            rx_limit: link.n.rx_grant,
            pages: BTreeMap::new(),
            next_page: 0,
            repairs: Repairs::new(Kind::Tcp, super::native_payload(link.stream.native_limit())),
            adaptive: AdaptiveRepair::default(),
            pending_fin: None,
            buffer: link.budget.buffer(),
            pending: VecDeque::new(),
            accepted: 0,
            write_progress: tokio::time::Instant::now(),
            commit_pending: false,
            feedback_progress: tokio::time::Instant::now(),
        })
    }
    pub fn finished(&self) -> bool {
        self.tx.fin.is_some() && self.tx.fin_acked && self.rx.fin.is_some()
    }
    /// In Quota, sending can release replay storage; only GRANT or FIN_ACK proves a peer write.
    pub fn committed_upload(&self, n: &super::Negotiated) -> u64 {
        if n.p == Protocol::Quota && !self.tx.fin_acked {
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
        if link.n.p == Protocol::Quota {
            cap = cap.min(self.credit.available())
        }
        if link.n.repair {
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
            if self.pages.len() >= passgo_protocol::folio::MAX_REPAIR_PAGES {
                cap = 0
            }
        }
        let has_parity = self.pages.values().any(|p| p.parity.is_some());
        let pending = self.pending.as_slices().0;
        let _wait = link
            .budget
            .wait_for_tcp(cap == 0 && self.tx.fin.is_none(), self.pending.len());
        let deadline = self.repairs.deadline().map(tokio::time::Instant::from_std);
        let awaiting_feedback = self.awaiting_feedback(link);
        tokio::select! {biased;
         _=tokio::time::sleep_until(deadline.unwrap_or(self.write_progress+Duration::from_secs(30))),if link.n.repair&&deadline.is_some()=>Ok(Input::Tick),
         _=tokio::time::sleep_until(self.write_progress+Duration::from_secs(30)),if !pending.is_empty()=>Err(Error::Timeout.into()),
         n=self.writer.write(pending),if !pending.is_empty()=>Ok(Input::Written(n?)),
         frame=link.stream.recv()=>Ok(Input::Wire(frame?)),
         _=tokio::time::sleep_until(self.feedback_progress+Duration::from_secs(30)),if awaiting_feedback=>Err(passgo_transport::Error::Timeout.into()),
         _=std::future::ready(()),if self.commit_pending=>Ok(Input::Commit),
         _=std::future::ready(()),if has_parity=>Ok(Input::Parity),
         read=self.reader.read(&mut self.buffer[..cap]),if cap>0&&self.tx.fin.is_none()=>{let n=read?;if n==0{Ok(Input::Eof)}else{Ok(Input::Data(Bytes::copy_from_slice(&self.buffer[..n])))}} ,
        }
    }
    pub async fn process(&mut self, input: Input, link: &Link) -> Result<()> {
        let committed = self.committed_upload(&link.n);
        let awaiting = self.awaiting_feedback(link);
        let budget_before = link.local_budget_wait();
        let result = self.process_inner(input, link).await;
        let wait = Duration::from_micros(link.local_budget_wait().saturating_sub(budget_before));
        self.feedback_progress = self
            .feedback_progress
            .checked_add(wait)
            .unwrap_or_else(tokio::time::Instant::now);
        result?;
        if self.committed_upload(&link.n) > committed || !awaiting {
            self.feedback_progress = tokio::time::Instant::now();
        } else if self.awaiting_feedback(link)
            && tokio::time::Instant::now() >= self.feedback_progress + Duration::from_secs(30)
        {
            return Err(passgo_transport::Error::Timeout.into());
        }
        Ok(())
    }
    async fn process_inner(&mut self, input: Input, link: &Link) -> Result<()> {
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
            Input::Data(data) => self.send_bytes(data, link).await?,
            Input::Eof => {
                let offset = self.tx.finish();
                link.send(&link.bound("FIN", vec![V::U(offset)])).await?;
            }
            Input::Parity => {
                if let Some((id, page)) = self.pages.iter_mut().find(|(_, p)| p.parity.is_some())
                    && let Some(b) = page.parity.take()
                    && self.adaptive.parity_allowed()
                {
                    link.parity(&link.frame("PARITY", vec![V::U(*id), V::B(b)]))
                        .await;
                }
            }
            Input::Tick => {
                let effects = self.repairs.tick(std::time::Instant::now())?;
                self.effects(effects, link).await?;
            }
            Input::Wire(event) => {
                let f = event.frame;
                if f.protocol != link.n.p {
                    return Err(Error::Protocol.into());
                }
                if link.n.repair && ["SYMBOL", "PARITY", "SEAL", "FILL"].contains(&f.op.as_str()) {
                    let effects =
                        self.repairs
                            .input(&f, event.native, std::time::Instant::now())?;
                    self.effects(effects, link).await?;
                    return self.finish_receive(link).await;
                }
                if event.native {
                    return Err(Error::Protocol.into());
                }
                let fields = link.fields(&f)?;
                match f.op.as_str() {
                    "BYTES" => {
                        let offset = fields[0].u()?;
                        let data = fields[1].b()?.clone();
                        if link.n.p != Protocol::Anchor && offset != self.accepted {
                            return Err(Error::Offset.into());
                        }
                        if link.n.p == Protocol::Quota
                            && checked_add(offset, data.len())? > self.rx_limit
                        {
                            return Err(Error::Limit.into());
                        }
                        if link.n.repair {
                            self.repairs.plain(checked_add(offset, data.len())?)?
                        }
                        self.write(offset, data, link).await?;
                    }
                    "COMMIT" => {
                        let cursor = fields[0].u()?;
                        let fin = if link.n.p == Protocol::Anchor {
                            fields[1].boolean()?
                        } else {
                            false
                        };
                        self.tx.acknowledge(cursor, fin)?;
                        self.pages.retain(|_, page| page.end > cursor);
                    }
                    "GRANT" if link.n.p == Protocol::Quota => {
                        let grant = fields[0].u()?;
                        if grant > checked_add(self.credit.sent, link.n.window)? {
                            return Err(Error::Limit.into());
                        }
                        self.credit.grant(grant)?;
                    }
                    "FIN" => {
                        let final_offset = fields[0].u()?;
                        if final_offset < self.accepted
                            || self.pending_fin.is_some_and(|old| old != final_offset)
                            || (!link.n.repair && final_offset != self.accepted)
                            || (link.n.repair && final_offset != self.repairs.expected_end())
                        {
                            return Err(Error::Offset.into());
                        }
                        self.pending_fin = Some(final_offset);
                    }
                    "FIN_ACK" => {
                        let offset = fields[0].u()?;
                        if self.tx.fin != Some(offset) {
                            return Err(Error::Offset.into());
                        }
                        self.tx.acknowledge(offset, true)?;
                        self.pages.clear();
                    }
                    "NEED" if link.n.repair => {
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
                        if let Some(page) = self.pages.get_mut(&fields[0].u()?) {
                            page.parity = None;
                        }
                    }
                    "RESET" => return Err(Error::parse(fields[0].t()?).into()),
                    _ => return Err(Error::Protocol.into()),
                }
            }
        }
        self.finish_receive(link).await
    }
    fn awaiting_feedback(&self, link: &Link) -> bool {
        self.tx.next > self.committed_upload(&link.n) || self.tx.fin.is_some() && !self.tx.fin_acked
    }
    async fn send_bytes(&mut self, data: Bytes, link: &Link) -> Result<()> {
        let offset = if link.n.p == Protocol::Quota {
            // Quota has independent credit and no resume. Do not copy data
            // into a replay buffer that would be discarded immediately.
            self.credit.spend(data.len())?;
            self.tx.append_unretained(data.len())?
        } else {
            self.tx.append(&data)?
        };
        let size = super::native_payload(link.stream.native_limit());
        if !link.n.repair || data.len() <= size && self.pages.is_empty() {
            link.send(&link.bound("BYTES", vec![V::U(offset), V::B(data)]))
                .await?;
            return Ok(());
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
    async fn write(&mut self, offset: u64, data: Bytes, link: &Link) -> Result<()> {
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
        if end > checked_add(self.rx.written, link.n.window)? {
            return Err(Error::Limit.into());
        }
        if data.is_empty() {
            return self.commit(link).await;
        }
        if self.pending.is_empty() {
            self.write_progress = tokio::time::Instant::now();
        }
        self.accepted = end;
        if self.pending.capacity() == 0 {
            self.pending.reserve_exact(link.n.window);
        }
        self.pending.extend(data);
        Ok(())
    }
    async fn commit(&mut self, link: &Link) -> Result<()> {
        let f = match link.n.p {
            Protocol::Anchor => link.bound(
                "COMMIT",
                vec![V::U(self.rx.written), V::Bool(self.rx.fin.is_some())],
            ),
            Protocol::Quota => link.frame(
                "GRANT",
                vec![V::U(checked_add(self.rx.written, link.n.window)?)],
            ),
            Protocol::Folio => link.frame("COMMIT", vec![V::U(self.rx.written)]),
        };
        link.send(&f).await?;
        self.commit_pending = false;
        self.rx_limit = checked_add(self.rx.written, link.n.window)?;
        Ok(())
    }
    async fn effects(&mut self, effects: Effects, link: &Link) -> Result<()> {
        for (offset, data) in effects.data {
            self.write(offset, data, link).await?;
        }
        for f in effects.control {
            link.send(&f).await?;
        }
        Ok(())
    }
    async fn finish_receive(&mut self, link: &Link) -> Result<()> {
        if let Some(offset) = self.pending_fin
            && offset == self.rx.written
        {
            if self.rx.fin.is_none() {
                self.writer.shutdown().await?;
                self.rx.finish(offset)?;
            }
            link.send(&link.bound("FIN_ACK", vec![V::U(offset)]))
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
