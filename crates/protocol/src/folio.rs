use crate::{Error, Result, checked_add};
use bytes::Bytes;
mod adaptive;
mod repair;
pub use adaptive::{AdaptiveRepair, PathSample};
pub use repair::{Effects, Repairs, tcp_page_credit};

pub fn parity_frame(
    page: u64,
    base: u64,
    lengths: impl IntoIterator<Item = u64>,
    bytes: Bytes,
) -> crate::wire::Frame {
    use crate::wire::{Frame, Value};
    Frame::new(
        crate::Protocol::Folio,
        "PARITY",
        vec![
            Value::U(page),
            Value::U(base),
            Value::A(lengths.into_iter().take(9).map(Value::U).collect()),
            Value::B(bytes),
        ],
    )
}

/// Fold one already-sent UDP symbol into a running, zero-extended XOR.
/// Reuse the longer buffer if uniquely owned. Never mutate a caller's shared bytes.
pub fn fold_parity(mut accumulated: Bytes, mut symbol: Bytes) -> Result<Bytes> {
    if accumulated.len() < symbol.len() {
        std::mem::swap(&mut accumulated, &mut symbol);
    }
    if accumulated.len() > crate::MAX_RECORD {
        return Err(Error::TooLarge);
    }
    if symbol.is_empty() {
        return Ok(accumulated);
    }
    let mut out = accumulated
        .try_into_mut()
        .unwrap_or_else(|shared| bytes::BytesMut::from(shared.as_ref()));
    for (dst, src) in out.iter_mut().zip(&symbol) {
        *dst ^= *src;
    }
    Ok(out.freeze())
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_xor_matches_all_page_sizes_and_preserves_shared_data() {
        for sizes in [
            [0; 8],
            [7, 0, 12, 12, 1, 1000, 0, 3],
            [1000, 999, 436, 7, 2, 0, 1, 0],
        ] {
            let mut symbols = Vec::new();
            let mut xor = Bytes::new();
            for (i, len) in sizes.into_iter().enumerate() {
                let original = vec![i as u8 + 1; len];
                let shared = Bytes::from(original.clone());
                symbols.push(shared.clone());
                let before = xor.clone();
                xor = fold_parity(xor, shared).expect("bounded symbol");
                assert_eq!(symbols[i], original);
                if i >= 2 {
                    assert_eq!(before, parity(&symbols[..i]).expect("original parity"));
                }
                if i >= 1 {
                    assert_eq!(xor, parity(&symbols).expect("batch parity"));
                }
            }
        }
    }

    #[test]
    fn running_xor_reuses_owned_storage_and_rejects_either_oversized_input() {
        for reverse in [false, true] {
            let fold = |a, b| {
                if reverse {
                    fold_parity(b, a)
                } else {
                    fold_parity(a, b)
                }
            };
            let owned = Bytes::from(vec![1, 2, 3, 4]);
            let ptr = owned.as_ptr();
            let out = fold(owned, Bytes::from_static(&[7, 5])).expect("xor");
            assert_eq!(out.as_ptr(), ptr);
            assert_eq!(out.as_ref(), &[6, 7, 3, 4]);
            let oversized = Bytes::from(vec![0; crate::MAX_RECORD + 1]);
            assert_eq!(fold(oversized, Bytes::new()), Err(Error::TooLarge));
        }
    }
}
