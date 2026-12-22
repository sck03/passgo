use crate::{Error, Result, checked_add};
use bytes::Bytes;
mod adaptive;
mod repair;
pub use adaptive::{AdaptiveRepair, PathSample};
pub use repair::{Effects, MAX_PAGES as MAX_REPAIR_PAGES, Repairs};

/// Single-erasure XOR with exact original lengths; zero-length UDP is valid.
pub fn parity(symbols: &[Bytes]) -> Result<Bytes> {
    if !(2..=8).contains(&symbols.len()) {
        return Err(Error::Protocol);
    }
    let max = symbols.iter().map(Bytes::len).max().unwrap_or(0);
    if max > crate::MAX_RECORD {
        return Err(Error::TooLarge);
    }
    let mut out = vec![0; max];
    for symbol in symbols {
        for (dst, src) in out.iter_mut().zip(symbol) {
            *dst ^= *src
        }
    }
    Ok(out.into())
}
pub struct Page {
    pub base: u64,
    pub lengths: Vec<usize>,
    pub symbols: Vec<Option<Bytes>>,
    pub delivered: u8,
}
impl Page {
    pub fn new(base: u64, lengths: Vec<usize>, max_symbol: usize) -> Result<Self> {
        if lengths.is_empty() || lengths.len() > 8 || lengths.iter().any(|n| *n > max_symbol) {
            return Err(Error::TooLarge);
        }
        let total = lengths.iter().try_fold(0usize, |total, n| {
            total.checked_add(*n).ok_or(Error::TooLarge)
        })?;
        checked_add(base, total)?;
        let n = lengths.len();
        Ok(Self {
            base,
            lengths,
            symbols: vec![None; n],
            delivered: 0,
        })
    }
    pub fn insert(&mut self, index: usize, data: Bytes) -> Result<bool> {
        if self.lengths.get(index) != Some(&data.len()) {
            return Err(Error::Protocol);
        }
        if let Some(old) = &self.symbols[index] {
            if old != &data {
                return Err(Error::Protocol);
            }
            return Ok(false);
        }
        self.symbols[index] = Some(data);
        Ok(true)
    }
    pub fn missing(&self) -> u8 {
        self.symbols.iter().enumerate().fold(0, |mask, (i, s)| {
            mask | if s.is_none() { 1 << i } else { 0 }
        })
    }
    pub fn repair(&mut self, parity: Bytes) -> Result<Option<usize>> {
        if parity.len() != self.lengths.iter().copied().max().unwrap_or(0) {
            return Err(Error::Protocol);
        }
        let missing = self.missing();
        if missing.count_ones() != 1 {
            return Ok(None);
        }
        let idx = missing.trailing_zeros() as usize;
        let mut b = parity.to_vec();
        for s in self.symbols.iter().flatten() {
            for (dst, src) in b.iter_mut().zip(s) {
                *dst ^= *src
            }
        }
        b.truncate(self.lengths[idx]);
        self.symbols[idx] = Some(b.into());
        Ok(Some(idx))
    }
    pub fn take_new(&mut self, index: usize) -> Option<Bytes> {
        if index >= self.symbols.len() {
            return None;
        }
        let bit = 1 << index;
        if self.delivered & bit != 0 {
            return None;
        }
        let data = self.symbols.get(index)?.clone()?;
        self.delivered |= bit;
        Some(data)
    }
    pub fn joined(&self) -> Result<Bytes> {
        if self.missing() != 0 {
            return Err(Error::Offset);
        }
        let mut out = Vec::with_capacity(self.lengths.iter().sum());
        for s in self.symbols.iter().flatten() {
            out.extend_from_slice(s)
        }
        Ok(out.into())
    }
    pub fn validate_bitmap(&self, bits: u64) -> Result<()> {
        if bits == 0 || bits >= (1 << self.lengths.len()) {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }
}
