//! Runtime adapter for the pure coding state. Core retains socket and budget ownership.
use super::{Link, tcp::TcpState};
use crate::{Result, resources::WindowReservation};
use bytes::Bytes;
use passgo_protocol::{
    Error, Kind, checked_add,
    mosaic::{Effects, Encoder, Receiver},
    wire::{Frame, Value as V},
};
use std::time::Instant;

const INCLUDED: usize = 128 * 1024;
const RECOVERY: usize = 2 * (16000 + 128 * 33);
pub struct MosaicState {
    pub receiver: Receiver,
    encoder: Encoder,
    storage: Option<WindowReservation>,
}
impl MosaicState {
    pub fn new(link: &Link) -> Self {
        Self {
            receiver: Receiver::new(link.n.kind, link.n.window.max(INCLUDED), Instant::now()),
            encoder: Encoder::default(),
            storage: link.budget.window_reservation(),
        }
    }
    fn reserve(&mut self, wanted: usize) -> bool {
        wanted <= INCLUDED
            || self
                .storage
                .as_mut()
                .is_some_and(|storage| storage.grow(wanted - INCLUDED))
    }
    fn release_unused(&mut self) {
        if let Some(storage) = &mut self.storage {
            storage.resize(self.receiver.retained().saturating_sub(INCLUDED));
        }
    }
    pub fn input(&mut self, frame: &Frame, link: &Link) -> Result<Effects> {
        let wanted = self.receiver.reservation(frame)?;
        if !self.reserve(wanted) {
            link.stream
                .datagram_counters
                .queue_dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(Effects::default());
        }
        if let Some(sample) = link.stream.path_sample() {
            self.receiver.set_rtt(sample.rtt);
        }
        let effects = self.receiver.input(frame, Instant::now())?;
        self.release_unused();
        Ok(effects)
    }
    pub fn tick(&mut self, link: &Link) -> Result<(Effects, Option<Frame>)> {
        let now = Instant::now();
        if !self.reserve(self.receiver.retained().saturating_add(RECOVERY)) {
            self.receiver.discard_repair();
        }
        let effects = self.receiver.repair(now)?;
        let need = self.receiver.tick(now);
        self.release_unused();
        let _ = link;
        Ok((effects, need))
    }
    pub async fn send(
        &mut self,
        message: u64,
        bytes: Bytes,
        link: &Link,
        at: Instant,
    ) -> Result<()> {
        if link.n.kind == Kind::Udp && link.n.queue_ms != 0 {
            self.encoder.clear();
        }
        let payload = passgo_protocol::mosaic::payload_limit(link.stream.native_limit());
        if payload < 512 {
            return Err(Error::ModeUnavailable.into());
        }
        if let Some(sample) = link.stream.path_sample() {
            self.encoder.observe(sample);
        }
        if link.n.kind == Kind::Tcp {
            link.send(&link.frame("MAP", vec![V::U(checked_add(message, bytes.len())?)]))
                .await?;
        }
        let count = bytes.len().div_ceil(payload).max(1);
        for index in 0..count {
            let start = index * payload;
            let end = (start + payload).min(bytes.len());
            let (base, offset, total) = if link.n.kind == Kind::Tcp {
                (checked_add(message, start)?, 0, end - start)
            } else {
                (message, start, bytes.len())
            };
            let source = self
                .encoder
                .source(base, offset, total, bytes.slice(start..end))?;
            let submitted = if link.n.kind == Kind::Udp {
                link.packet_status(&source, at).await?
            } else {
                link.native(&source).await?;
                true
            };
            if !submitted {
                self.encoder.clear();
                return Ok(());
            }
            for code in self.encoder.codes() {
                if link.n.kind == Kind::Udp
                    && link.n.queue_ms != 0
                    && Instant::now().saturating_duration_since(at)
                        >= std::time::Duration::from_millis(link.n.queue_ms)
                {
                    continue;
                }
                if link
                    .stream
                    .native_queued_bytes()
                    .is_some_and(|bytes| bytes < 2 * passgo_protocol::DATA_CHUNK)
                {
                    link.parity(&code).await;
                }
            }
        }
        Ok(())
    }
}

impl TcpState {
    pub(super) async fn mosaic_input(
        &mut self,
        frame: Frame,
        native: bool,
        link: &mut Link,
    ) -> Result<()> {
        match frame.op.as_str() {
            "SOURCE" | "CODE" | "MAP" => {
                if native != (frame.op != "MAP") {
                    return Err(Error::Protocol.into());
                }
                let state = self.mosaic.as_mut().ok_or(Error::Protocol)?;
                state.receiver.set_credit(self.rx_limit);
                let effects = state.input(&frame, link)?;
                for (offset, bytes) in effects.data {
                    self.queue_bytes(offset, bytes, link.n.window)?;
                }
            }
            "NEED" if !native => {
                let mut offset = frame.uint(0)?;
                let end = checked_add(
                    offset,
                    usize::try_from(frame.uint(1)?).map_err(|_| Error::Limit)?,
                )?;
                if end > self.tx.next
                    || end - offset > passgo_protocol::DATA_CHUNK as u64
                    || end == offset
                {
                    return Err(Error::Offset.into());
                }
                offset = offset.max(self.tx.base);
                if offset < end {
                    let bytes = self.tx.range(offset, (end - offset) as usize)?;
                    link.send(&link.frame("FILL_BYTES", vec![V::U(offset), V::B(bytes)]))
                        .await?;
                }
            }
            _ => return Err(Error::Protocol.into()),
        }
        self.finish_receive(link).await
    }
    pub(super) async fn mosaic_tick(&mut self, link: &mut Link) -> Result<()> {
        let (effects, need) = self.mosaic.as_mut().ok_or(Error::Protocol)?.tick(link)?;
        for (offset, bytes) in effects.data {
            self.queue_bytes(offset, bytes, link.n.window)?;
        }
        if let Some(need) = need {
            link.send(&need).await?;
        }
        self.finish_receive(link).await
    }
}
