use super::Link;
use crate::Result;
use bytes::Bytes;
use passgo_protocol::folio::{AdaptiveRepair, Repairs};
use passgo_protocol::{anchor::ReplayWindow, folio::parity, wire::Value as V, *};
use passgo_transport::Event;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const SEAL_AFTER: Duration = Duration::from_millis(5);
const PARITY_GAP: Duration = Duration::from_millis(2);
const MAX_PARITY: usize = 8;

struct Pending {
    page: u64,
    due: Instant,
    bytes: Bytes,
}

/// At most eight native payloads. No per-page tasks, no timer on idle flows.
#[derive(Default)]
struct ParityQueue(VecDeque<Pending>);
impl ParityQueue {
    fn schedule(&mut self, page: u64, sources: &[Bytes], now: Instant) -> Result<bool> {
        if self.0.len() == MAX_PARITY {
            return Ok(false);
        }
        self.0.push_back(Pending {
            page,
            due: now + PARITY_GAP,
            bytes: parity(sources)?,
        });
        Ok(true)
    }
    fn deadline(&self) -> Option<Instant> {
        self.0.front().map(|p| p.due)
    }
    fn ready(&mut self, now: Instant) -> Option<Pending> {
        self.0.pop_front_if(|p| p.due <= now)
    }
    fn done(&mut self, id: u64) {
        if let Some(index) = self.0.iter().position(|p| p.page == id) {
            self.0.remove(index);
        }
    }
}

pub(crate) struct UdpState {
    seq: u64,
    seen: ReplayWindow,
    page: u64,
    base: u64,
    symbols: Vec<Bytes>,
    opened: Option<Instant>,
    pending_parity: ParityQueue,
    repairs: Repairs,
    adaptive: AdaptiveRepair,
    pub closed: bool,
}
impl UdpState {
    pub fn new(link: &Link) -> Self {
        Self {
            seq: 0,
            seen: ReplayWindow::default(),
            page: 0,
            base: 0,
            symbols: Vec::new(),
            opened: None,
            pending_parity: ParityQueue::default(),
            repairs: Repairs::new(Kind::Udp, link.n.max_packet),
            adaptive: AdaptiveRepair::udp(),
            closed: false,
        }
    }
    pub fn settled_count(&self) -> Option<u32> {
        self.seen.settled_count()
    }
    pub fn reset_epoch(&mut self) {
        self.seq = 0;
        self.seen = ReplayWindow::default();
    }
    pub fn pending(&self) -> bool {
        !self.symbols.is_empty()
            || self.pending_parity.deadline().is_some()
            || self.repairs.pending()
    }
    pub fn deadline(&self) -> tokio::time::Instant {
        let now = Instant::now();
        let seal = self.opened.map(|at| at + SEAL_AFTER);
        let parity = self.pending_parity.deadline();
        tokio::time::Instant::from_std(
            [seal, parity, self.repairs.deadline()]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(now + Duration::from_secs(120)),
        )
    }
    pub async fn send(&mut self, data: Bytes, link: &Link) -> Result<()> {
        self.send_at(data, link, Instant::now()).await
    }
    pub async fn send_at(&mut self, data: Bytes, link: &Link, at: Instant) -> Result<()> {
        if data.len() > link.n.max_packet {
            return Err(Error::TooLarge.into());
        }
        let seq = self.seq;
        self.seq = checked_add(self.seq, 1)?;
        if !link.n.repair {
            return link
                .packet(&link.bound("PACKET", vec![V::U(seq), V::B(data)]), at)
                .await;
        }
        if self.symbols.is_empty() {
            let now = Instant::now();
            if self.adaptive.needs_sample(now)
                && let Some(sample) = link.stream.path_sample()
            {
                self.adaptive.observe(sample, now);
            }
            self.base = seq;
            self.opened = Some(Instant::now())
        }
        let i = self.symbols.len();
        link.native(&link.frame(
            "SYMBOL",
            vec![
                V::U(self.page),
                V::U(i as u64),
                V::U(seq),
                V::U(data.len() as u64),
                V::B(data.clone()),
            ],
        ))
        .await?;
        let small = data.len() <= super::NATIVE_PACKET / 2;
        self.symbols.push(data);
        if self.symbols.len() == self.adaptive.sources() {
            self.seal(link).await?;
        } else if small && self.adaptive.parity_allowed() {
            // Let the QUIC driver drain small original symbols between sends.
            // This is only a scheduling hint, not a packet boundary guarantee.
            tokio::task::yield_now().await;
        }
        Ok(())
    }
    async fn seal(&mut self, link: &Link) -> Result<()> {
        if self.symbols.is_empty() {
            return Ok(());
        }
        link.send(&link.frame(
            "SEAL",
            vec![
                V::U(self.page),
                V::U(self.base),
                V::A(self.symbols.iter().map(|b| V::U(b.len() as u64)).collect()),
                V::from("udp"),
            ],
        ))
        .await?;
        if self.symbols.len() > 1
            && self.adaptive.parity_allowed()
            && !self
                .pending_parity
                .schedule(self.page, &self.symbols, Instant::now())?
        {
            link.budget.optional_unconfirmed();
        }
        self.symbols.clear();
        self.opened = None;
        self.page = checked_add(self.page, 1)?;
        Ok(())
    }
    pub async fn tick(&mut self, link: &Link) -> Result<Vec<Bytes>> {
        if self.opened.is_some_and(|t| t.elapsed() >= SEAL_AFTER) {
            self.seal(link).await?;
        }
        let effects = self.repairs.tick(Instant::now())?;
        for f in effects.control {
            link.send(&f).await?;
        }
        let now = Instant::now();
        if let Some(p) = self.pending_parity.ready(now) {
            if self.adaptive.parity_allowed()
                && now.duration_since(p.due) < Duration::from_millis(30)
            {
                link.parity(&link.frame("PARITY", vec![V::U(p.page), V::B(p.bytes)]))
                    .await;
            } else {
                link.budget.optional_unconfirmed();
            }
        }
        Ok(effects
            .data
            .into_iter()
            .filter_map(|(seq, b)| self.seen.accept(seq).then_some(b))
            .collect())
    }
    pub async fn receive(&mut self, event: Event, link: &Link) -> Result<Vec<Bytes>> {
        let f = event.frame;
        if f.protocol != link.n.p {
            return Err(Error::Protocol.into());
        }
        if link.n.repair && ["SYMBOL", "SEAL", "PARITY"].contains(&f.op.as_str()) {
            let effects = self.repairs.input(&f, event.native, Instant::now())?;
            for f in effects.control {
                link.send(&f).await?;
            }
            return Ok(effects
                .data
                .into_iter()
                .filter_map(|(seq, b)| self.seen.accept(seq).then_some(b))
                .collect());
        }
        let fields = link.fields(&f)?;
        match f.op.as_str() {
            "PACKET" => {
                if event.native != (link.n.mode == Mode::NativeDgram) {
                    return Err(Error::Protocol.into());
                }
                let seq = fields[0].u()?;
                let b = fields[1].b()?.clone();
                if b.len() > link.n.max_packet {
                    return Err(Error::TooLarge.into());
                }
                Ok(if self.seen.accept(seq) {
                    vec![b]
                } else {
                    vec![]
                })
            }
            "DONE" if link.n.repair && !event.native => {
                self.pending_parity.done(fields[0].u()?);
                Ok(vec![])
            }
            "CLOSE" if !event.native => {
                if fields[0].t()? != "NORMAL" {
                    return Err(Error::parse(fields[0].t()?).into());
                }
                self.closed = true;
                Ok(vec![])
            }
            "RESET" if !event.native => Err(Error::parse(fields[0].t()?).into()),
            _ => Err(Error::Protocol.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_parity_is_bounded_and_done_cancels_only_its_own_page() {
        let now = Instant::now();
        let mut queue = ParityQueue::default();
        let sources = [Bytes::from_static(b"abc"), Bytes::from_static(b"de")];
        for id in 0..MAX_PARITY as u64 {
            assert!(queue.schedule(id, &sources, now).expect("schedule"));
        }
        assert!(!queue.schedule(100, &sources, now).expect("skip"));
        queue.done(1);
        queue.done(1);
        queue.done(100);
        assert!(queue.ready(now).is_none());
        assert_eq!(queue.deadline(), Some(now + PARITY_GAP));
        for id in (0..MAX_PARITY as u64).filter(|id| *id != 1) {
            let pending = queue.ready(now + PARITY_GAP).expect("due");
            assert_eq!(pending.page, id);
            assert_eq!(pending.bytes, parity(&sources).expect("parity"));
        }
        assert!(queue.deadline().is_none());
    }
}
