//! Process affected coding windows only. At most one pair of sources is
//! recovered per scheduling turn, with storage reserved before decoding.
use super::*;

impl Receiver {
    pub(super) fn recover(&mut self, now: Instant, effects: &mut Effects) -> Result<()> {
        while let Some(window @ (start, _)) = self.ready.pop_first() {
            let Some(code) = self.coding.get(&window) else {
                continue;
            };
            let mut missing = Vec::new();
            for (index, meta) in code.metadata.iter().enumerate() {
                if let Some(source) = self.known.get(&(start + index as u64)) {
                    if &source.meta != meta {
                        return Err(Error::Protocol);
                    }
                } else {
                    missing.push(index);
                }
            }
            if missing.is_empty() {
                self.remove_code(window);
                continue;
            }
            let rows = code.rows.iter().flatten().count();
            if missing.len() > 2 || missing.len() > rows {
                continue;
            }
            let mut residual = code.rows.clone().map(|row| row.map(|bytes| bytes.to_vec()));
            for (index, _) in code.metadata.iter().enumerate() {
                if let Some(source) = self.known.get(&(start + index as u64)) {
                    for (row, bytes) in residual.iter_mut().enumerate() {
                        if let Some(bytes) = bytes {
                            for (at, &byte) in source.data.iter().enumerate() {
                                bytes[at] ^= if row == 0 {
                                    byte
                                } else {
                                    multiply(byte, (index + 1) as u8)
                                };
                            }
                        }
                    }
                }
            }
            let mut recovered = Vec::new();
            if missing.len() == 1 {
                let index = missing[0];
                let row = usize::from(residual[0].is_none());
                let mut bytes = residual[row].take().expect("one repair row");
                if row == 1 {
                    let coefficient = inverse((index + 1) as u8);
                    for byte in &mut bytes {
                        *byte = multiply(*byte, coefficient);
                    }
                }
                recovered.push((index, bytes));
            } else {
                let first = residual[0].take().expect("two repair rows");
                let second = residual[1].take().expect("two repair rows");
                let a = (missing[0] + 1) as u8;
                let b = (missing[1] + 1) as u8;
                let divisor = inverse(a ^ b);
                let x: Vec<u8> = first
                    .iter()
                    .zip(&second)
                    .map(|(&p, &q)| multiply(q ^ multiply(b, p), divisor))
                    .collect();
                let y: Vec<u8> = first.iter().zip(&x).map(|(&p, &x)| p ^ x).collect();
                recovered.push((missing[0], x));
                recovered.push((missing[1], y));
            }
            let metadata = code.metadata.clone();
            self.remove_code(window);
            for (index, mut bytes) in recovered {
                let meta = metadata[index].clone();
                if bytes[meta.length..].iter().any(|byte| *byte != 0) {
                    return Err(Error::Protocol);
                }
                bytes.truncate(meta.length);
                self.accept(
                    Source {
                        id: start + index as u64,
                        meta,
                        data: bytes.into(),
                    },
                    now,
                    effects,
                )?;
            }
            break;
        }
        self.repair_at = (!self.ready.is_empty()).then_some(now);
        Ok(())
    }
}
