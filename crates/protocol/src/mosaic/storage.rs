//! Retention accounting and ordered expiry for the sliding code decoder.
//! Replays and duplicate rows never extend an object's lifetime.
use super::*;

impl Receiver {
    pub fn retained(&self) -> usize {
        self.cache_bytes + self.pending_bytes + self.retired.retained()
    }
    pub fn set_storage(&mut self, bytes: usize) {
        self.ceiling = bytes.max(self.retained());
    }
    pub(super) fn row_cost(&self, window: Window, length: usize) -> usize {
        length
            + if self.coding.contains_key(&window) {
                0
            } else {
                (window.1 + 2) * META_COST
            }
    }
    fn recovery_cost(&self) -> usize {
        let delivery = if self.kind == Kind::Udp {
            assembly_cost(MAX_PACKET)
        } else {
            MAX_PACKET + META_COST
        };
        2 * (MAX_PACKET + META_COST + delivery)
    }
    pub fn tick_reservation(&self) -> usize {
        if self.ready.is_empty() {
            self.retained()
        } else {
            self.retained().saturating_add(self.recovery_cost())
        }
    }
    /// The protocol validates lengths before the runtime acquires storage.
    pub fn reservation(&self, frame: &Frame) -> Result<usize> {
        let additional = match frame.op.as_str() {
            "SOURCE" => {
                let source = Source::decode(frame)?;
                self.validate(&source.meta)?;
                let cost = source.data.len() + META_COST;
                cost + if self.kind == Kind::Tcp {
                    // Only a future offset can create a second, pending copy.
                    // In-order and overlapping prefixes drain directly.
                    if source.meta.message > self.next {
                        cost
                    } else {
                        0
                    }
                } else if !self.assemblies.contains_key(&source.meta.message)
                    && !self.retired.contains(source.meta.message)
                {
                    source.meta.assembly_cost()
                } else {
                    0
                }
            }
            "CODE" => {
                let count = frame.get(2)?.a()?.len();
                if count == 0 || count > SOURCES {
                    return Err(Error::Protocol);
                }
                self.row_cost((frame.uint(0)?, count), frame.data(3)?.len())
            }
            _ => return Err(Error::Protocol),
        };
        let reserve = if frame.op == "CODE" || !self.coding.is_empty() {
            self.recovery_cost()
        } else {
            0
        };
        self.retained()
            .checked_add(additional + reserve)
            .ok_or(Error::Limit)
    }

    pub(super) fn retire_packet(&mut self, id: u64) -> Assembly {
        let packet = self.assemblies.remove(&id).expect("active packet");
        self.assembly_order.remove(&(packet.at, id));
        self.cache_bytes -= assembly_cost(packet.total);
        // The retired range costs less than the assembly record it replaces.
        self.retired.accept(id, |_| true);
        packet
    }

    pub(super) fn remove_code(&mut self, window: Window) -> usize {
        self.take_code(window).rows.iter().flatten().count()
    }
    pub(super) fn take_code(&mut self, window: Window) -> Coding {
        let code = self.coding.remove(&window).expect("active code");
        self.coding_order.remove(&(code.at, window));
        self.ready.remove(&window);
        self.cache_bytes -= self.row_cost(window, code.rows.iter().flatten().map(Bytes::len).sum());
        code
    }

    fn forget_oldest(&mut self) {
        let (_, id) = self.known_order.pop_first().expect("active source");
        let source = self.known.remove(&id).expect("known source");
        self.cache_bytes -= source.data.len() + META_COST;
    }

    /// Only optional history is reclaimable. Pending TCP bytes are pinned
    /// until written, and an incomplete UDP assembly never restarts its TTL.
    pub fn trim_history(&mut self, bytes: usize) {
        let target = self.retained().saturating_sub(bytes);
        while self.retained() > target && !self.known.is_empty() {
            self.forget_oldest();
        }
    }

    pub fn discard_repair(&mut self) -> usize {
        let mut records = 0;
        while let Some(&window) = self.ready.first() {
            records += self.remove_code(window);
        }
        self.repair_at = None;
        records
    }

    pub(super) fn expiry(&self) -> Option<Instant> {
        [
            self.known_order.first().map(|e| e.0),
            self.assembly_order.first().map(|e| e.0),
            self.coding_order.first().map(|e| e.0),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|at| at + self.ttl)
    }

    pub fn expire(&mut self, now: Instant) {
        let ttl = self.ttl;
        let expired = |at| now.saturating_duration_since(at) >= ttl;
        while self.known_order.first().is_some_and(|e| expired(e.0)) {
            self.forget_oldest();
        }
        while let Some(&(at, id)) = self.assembly_order.first()
            && expired(at)
        {
            self.retire_packet(id);
        }
        while let Some(&(at, window)) = self.coding_order.first()
            && expired(at)
        {
            self.remove_code(window);
        }
        if self.ready.is_empty() {
            self.repair_at = None;
        }
    }
}
