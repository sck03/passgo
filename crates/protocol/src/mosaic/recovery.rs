//! Process affected coding windows only. At most one pair of sources is
//! recovered per scheduling turn, with storage reserved before decoding.
use super::*;

impl Receiver {
    pub(super) fn recover(&mut self, now: Instant, effects: &mut Effects) -> Result<()> {
        while let Some(window @ (start, _)) = self.ready.pop_first() {
            let Some(code) = self.coding.get(&window) else {
                continue;
            };
            let mut missing = [0usize; 2];
            let mut count = 0;
            for (index, meta) in code.metadata.iter().enumerate() {
                if let Some(source) = self.known.get(&(start + index as u64)) {
                    if &source.meta != meta {
                        return Err(Error::Protocol);
                    }
                } else {
                    if count < missing.len() {
                        missing[count] = index;
                    }
                    count += 1;
                }
            }
            if count == 0 {
                self.remove_code(window);
                continue;
            }
            let rows = code.rows.iter().flatten().count();
            if count > rows {
                continue;
            }
            let mut residual = code
                .rows
                .each_ref()
                .map(|row| row.as_ref().map(|bytes| bytes.to_vec()));
            for (index, _) in code.metadata.iter().enumerate() {
                if let Some(source) = self.known.get(&(start + index as u64)) {
                    for (row, bytes) in residual.iter_mut().enumerate() {
                        if let Some(bytes) = bytes {
                            field::accumulate(bytes, &source.data, row * index);
                        }
                    }
                }
            }
            let recovered = if count == 1 {
                let index = missing[0];
                let row = usize::from(residual[0].is_none());
                let mut bytes = residual[row].take().expect("one repair row");
                if row == 1 {
                    let coefficient = inverse((index + 1) as u8);
                    for byte in &mut bytes {
                        *byte = multiply(*byte, coefficient);
                    }
                }
                [(index, bytes), (0, Vec::new())]
            } else {
                let mut first = residual[0].take().expect("two repair rows");
                let mut second = residual[1].take().expect("two repair rows");
                let a = (missing[0] + 1) as u8;
                let b = (missing[1] + 1) as u8;
                let divisor = inverse(a ^ b);
                for (p, q) in first.iter_mut().zip(&mut second) {
                    let x = multiply(*q ^ multiply(b, *p), divisor);
                    *q = *p ^ x;
                    *p = x;
                }
                [(missing[0], first), (missing[1], second)]
            };
            let code = self.take_code(window);
            for (index, mut bytes) in recovered.into_iter().take(count) {
                let meta = code.metadata[index].clone();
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
