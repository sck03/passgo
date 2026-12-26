use crate::{Error, Result, checked_add};
use bytes::{Buf, Bytes, BytesMut};

/// Mutated only after a successful write to the application/target socket.
#[derive(Default, Clone)]
pub struct ReceiveCursor {
    pub written: u64,
    pub fin: Option<u64>,
}
impl ReceiveCursor {
    pub fn suffix(&self, offset: u64, data: Bytes) -> Result<Bytes> {
        let end = checked_add(offset, data.len())?;
        if offset > self.written || self.fin.is_some() && end > self.written {
            return Err(Error::Offset);
        }
        if end <= self.written {
            return Ok(Bytes::new());
        }
        Ok(data.slice((self.written - offset) as usize..))
    }
    pub fn advance(&mut self, n: usize) -> Result<()> {
        if self.fin.is_some() {
            return Err(Error::Offset);
        }
        self.written = checked_add(self.written, n)?;
        Ok(())
    }
    pub fn finish(&mut self, offset: u64) -> Result<()> {
        if offset != self.written {
            return Err(Error::Offset);
        }
        self.fin = Some(offset);
        Ok(())
    }
}

/// Retains only bytes not yet acknowledged as written by the peer.
pub struct ReplayBuffer {
    pub base: u64,
    pub next: u64,
    pub fin: Option<u64>,
    pub fin_acked: bool,
    bytes: BytesMut,
    limit: usize,
}
impl ReplayBuffer {
    pub fn new(limit: usize) -> Self {
        Self {
            base: 0,
            next: 0,
            fin: None,
            fin_acked: false,
            bytes: BytesMut::new(),
            limit,
        }
    }
    pub fn available(&self) -> usize {
        self.limit - self.bytes.len()
    }
    pub fn grow(&mut self, limit: usize) {
        self.limit = self.limit.max(limit);
    }
    pub fn append(&mut self, data: &[u8]) -> Result<u64> {
        if self.fin.is_some() {
            return Err(Error::Offset);
        }
        if data.len() > self.available() {
            return Err(Error::Limit);
        }
        let start = self.next;
        self.next = checked_add(self.next, data.len())?;
        self.bytes.extend_from_slice(data);
        Ok(start)
    }
    /// Track a non-resumable sender whose independent credit owns the window.
    /// Existing retained bytes cannot be discarded through this operation.
    pub fn append_unretained(&mut self, size: usize) -> Result<u64> {
        if self.fin.is_some() || self.base != self.next || !self.bytes.is_empty() {
            return Err(Error::Offset);
        }
        if size > self.limit {
            return Err(Error::Limit);
        }
        let start = self.next;
        self.next = checked_add(self.next, size)?;
        self.base = self.next;
        Ok(start)
    }
    pub fn acknowledge(&mut self, cursor: u64, fin: bool) -> Result<()> {
        if cursor < self.base || cursor > self.next || fin && self.fin != Some(cursor) {
            return Err(Error::Offset);
        }
        let n = (cursor - self.base) as usize;
        self.bytes.advance(n);
        self.base = cursor;
        self.fin_acked |= fin;
        Ok(())
    }
    pub fn replay(&self, cursor: u64) -> Result<Bytes> {
        if cursor < self.base || cursor > self.next {
            return Err(Error::Offset);
        }
        Ok(Bytes::copy_from_slice(
            &self.bytes[(cursor - self.base) as usize..],
        ))
    }
    pub fn range(&self, cursor: u64, length: usize) -> Result<Bytes> {
        let end = checked_add(cursor, length)?;
        if cursor < self.base || end > self.next {
            return Err(Error::Offset);
        }
        let start = (cursor - self.base) as usize;
        Ok(Bytes::copy_from_slice(&self.bytes[start..start + length]))
    }
    /// A resumed peer must report one consistent byte/FIN commit point.
    pub fn validate_resume(&self, cursor: u64, fin: Option<u64>) -> Result<()> {
        if cursor < self.base
            || cursor > self.next
            || fin.is_some_and(|offset| Some(offset) != self.fin || offset != cursor)
            || self.fin_acked && fin != self.fin
        {
            return Err(Error::Offset);
        }
        Ok(())
    }
    pub fn finish(&mut self) -> u64 {
        self.fin = Some(self.next);
        self.next
    }
}

#[cfg(test)]
mod sender_tests {
    use super::*;
    #[test]
    fn unretained_credit_sender_keeps_offsets_and_fin_without_allocating_replay() {
        let mut sender = ReplayBuffer::new(65536);
        for index in 0..8 {
            assert_eq!(sender.append_unretained(16384), Ok(index * 16384));
            assert_eq!(sender.available(), 65536);
            assert_eq!(sender.bytes.capacity(), 0);
        }
        assert_eq!(sender.replay(0), Err(Error::Offset));
        let offset = sender.finish();
        assert_eq!(sender.append_unretained(1), Err(Error::Offset));
        sender
            .acknowledge(offset, true)
            .expect("final actual write acknowledgement");
        assert!(sender.fin_acked);
        let mut retained = ReplayBuffer::new(8);
        retained.append(b"keep").expect("retained bytes");
        assert_eq!(retained.append_unretained(1), Err(Error::Offset));
        assert_eq!(
            retained.replay(0).expect("preserved replay"),
            Bytes::from_static(b"keep")
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Attached,
    Detached,
    Closed,
}
pub struct Ownership {
    pub epoch: u64,
    pub phase: Phase,
    last_attempt: Option<[u8; 16]>,
}
impl Default for Ownership {
    fn default() -> Self {
        Self {
            epoch: 1,
            phase: Phase::Attached,
            last_attempt: None,
        }
    }
}
impl Ownership {
    /// Call inside the socket-owner actor, after the previous write is settled.
    pub fn attach(&mut self, expected: u64, attempt: [u8; 16]) -> Result<u64> {
        if self.phase == Phase::Closed {
            return Err(Error::Expired);
        }
        if expected != self.epoch || self.last_attempt == Some(attempt) {
            return Err(Error::StaleEpoch);
        }
        self.epoch = checked_add(self.epoch, 1)?;
        self.phase = Phase::Attached;
        self.last_attempt = Some(attempt);
        Ok(self.epoch)
    }
    pub fn check(&self, epoch: u64) -> Result<()> {
        if self.phase == Phase::Closed {
            Err(Error::Expired)
        } else if epoch != self.epoch || self.phase != Phase::Attached {
            Err(Error::StaleEpoch)
        } else {
            Ok(())
        }
    }
    pub fn detach(&mut self) {
        if self.phase != Phase::Closed {
            self.phase = Phase::Detached
        }
    }
    pub fn close(&mut self) {
        self.phase = Phase::Closed
    }
}

/// Fixed-memory packet replay filter, per direction and per epoch.
#[derive(Default)]
pub struct ReplayWindow {
    high: Option<u64>,
    bits: u128,
}
impl ReplayWindow {
    /// Receipt count for 32 sequence numbers with 32 newer positions of reorder slack.
    /// Trailing loss and packets never numbered by the sender are unobservable.
    pub fn settled_count(&self) -> Option<u32> {
        self.high
            .filter(|high| *high >= 63)
            .map(|_| ((self.bits >> 32) as u32).count_ones())
    }
    pub fn accept(&mut self, seq: u64) -> bool {
        if seq > crate::MAX_COUNTER {
            return false;
        }
        let Some(high) = self.high else {
            self.high = Some(seq);
            self.bits = 1;
            return true;
        };
        if seq > high {
            let shift = seq - high;
            self.bits = if shift >= 128 {
                1
            } else {
                (self.bits << shift) | 1
            };
            self.high = Some(seq);
            true
        } else {
            let delta = high - seq;
            if delta >= 128 {
                return false;
            }
            let bit = 1u128 << delta;
            if self.bits & bit != 0 {
                false
            } else {
                self.bits |= bit;
                true
            }
        }
    }
}
