use crate::{
    Error, Kind, Result, checked_add,
    folio::Page,
    wire::{Frame, Value as V},
};
use bytes::Bytes;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
pub const MAX_PAGES: usize = 32;
const MAX_CACHE_BYTES: usize = 128 * 1024;
const UDP_TTL: Duration = Duration::from_millis(100);
struct Early {
    symbols: BTreeMap<usize, (u64, Bytes)>,
    parity: Option<Bytes>,
    at: Instant,
}
struct Sealed {
    page: Page,
    parity: Option<Bytes>,
    at: Instant,
    requested: bool,
    request_at: Instant,
}
// After XOR expires or runs out of space, originals can still arrive once.
// Keep only validation/duplicate metadata, never a payload or a timer.
#[derive(Default)]
struct UdpReceipt {
    base: u64,
    lengths: [u16; 8],
    seen: u8,
    count: u8, // zero until the ordered SEAL arrives
}
impl UdpReceipt {
    fn early(page: &Early) -> Self {
        let mut receipt = Self::default();
        for (&i, (seq, data)) in &page.symbols {
            // The original was checked before entering the early cache.
            receipt.base = *seq - i as u64;
            receipt.lengths[i] = data.len() as u16;
            receipt.seen |= 1 << i;
        }
        receipt
    }
    fn sealed(page: &Page, seen: u8) -> Self {
        let mut lengths = [0; 8];
        for (dst, &length) in lengths.iter_mut().zip(&page.lengths) {
            *dst = length as u16;
        }
        Self {
            base: page.base,
            lengths,
            seen,
            count: page.lengths.len() as u8,
        }
    }
    fn seal(&mut self, page: &Page) -> Result<()> {
        if self.seen != 0 && self.base != page.base {
            return Err(Error::Offset);
        }
        for i in 0..8 {
            if self.seen & (1 << i) != 0
                && page.lengths.get(i) != Some(&usize::from(self.lengths[i]))
            {
                return Err(Error::Protocol);
            }
        }
        *self = Self::sealed(page, self.seen);
        Ok(())
    }
    fn original(&mut self, i: usize, base: u64, length: u16) -> Result<bool> {
        if (self.count != 0 || self.seen != 0) && self.base != base {
            return Err(Error::Offset);
        }
        let fresh = self.seen & (1 << i) == 0;
        if (self.count != 0 && i >= usize::from(self.count))
            || (self.count != 0 || !fresh) && self.lengths[i] != length
        {
            return Err(Error::Protocol);
        }
        self.base = base;
        self.lengths[i] = length;
        self.seen |= 1 << i;
        Ok(fresh)
    }
    fn complete(&self) -> bool {
        self.count != 0 && self.seen.count_ones() == u32::from(self.count)
    }
}
// TCP's reliable fill state and UDP's late-original metadata are mutually
// exclusive. Ordinary TCP streams do not need an extra map header.
enum Feedback {
    Tcp {
        floor: u64,
        wait: Duration,
    },
    Udp {
        done: bool,
        // Disjoint from live pages. At most MAX_PAGES on either side of next_seal.
        receipts: BTreeMap<u64, UdpReceipt>,
    },
}
enum UdpAdmission {
    Repair,
    ReceiptOnly,
    Ignore,
}
pub struct Repairs {
    feedback: Feedback,
    max: usize,
    next_seal: u64,
    next_base: u64,
    early: BTreeMap<u64, Early>,
    pages: BTreeMap<u64, Sealed>,
    cache_bytes: usize,
    cache_limit: usize,
}
pub struct Effects {
    pub data: Vec<(u64, Bytes)>,
    pub control: Vec<Frame>,
}
impl Effects {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            control: Vec::new(),
        }
    }
}
impl Repairs {
    fn kind(&self) -> Kind {
        match self.feedback {
            Feedback::Tcp { .. } => Kind::Tcp,
            Feedback::Udp { .. } => Kind::Udp,
        }
    }
    pub fn pending(&self) -> bool {
        !self.pages.is_empty() || !self.early.is_empty()
    }
    pub fn deadline(&self) -> Option<Instant> {
        let pages = self
            .pages
            .values()
            .filter(|page| self.kind() == Kind::Udp || !page.requested && page.page.missing() != 0)
            .map(|page| {
                if self.kind() == Kind::Tcp {
                    page.request_at
                } else {
                    page.at + UDP_TTL
                }
            })
            .min();
        let ttl = if self.kind() == Kind::Tcp {
            Duration::from_secs(30)
        } else {
            UDP_TTL
        };
        let early = self.early.values().map(|page| page.at + ttl).min();
        pages.into_iter().chain(early).min()
    }
    pub fn expected_end(&self) -> u64 {
        self.next_base
    }
    pub fn new(kind: Kind, max: usize) -> Self {
        Self {
            feedback: match kind {
                Kind::Tcp => Feedback::Tcp {
                    floor: 0,
                    wait: Duration::from_millis(15),
                },
                Kind::Udp => Feedback::Udp {
                    done: true,
                    receipts: BTreeMap::new(),
                },
            },
            max,
            next_seal: 0,
            next_base: 0,
            early: BTreeMap::new(),
            pages: BTreeMap::new(),
            cache_bytes: 0,
            cache_limit: MAX_CACHE_BYTES,
        }
    }
    /// Only newly sealed TCP pages take this wait; existing absolute deadlines stay fixed.
    pub fn set_tcp_wait(&mut self, wait: Duration) {
        if let Feedback::Tcp { wait: current, .. } = &mut self.feedback {
            *current = wait.clamp(Duration::from_millis(15), Duration::from_millis(100));
        }
    }
    /// The runtime has reserved this receive window before publishing credit.
    /// Data and parity share its conservative allowance; UDP stays fixed.
    pub fn grow_tcp_window(&mut self, window: usize) {
        if self.kind() == Kind::Tcp {
            self.cache_limit = self.cache_limit.max(window.saturating_mul(2));
        }
    }
    /// UDP DONE is only a hint to cancel unsent parity, not an acknowledgement.
    /// Page retirement and TCP feedback never depend on this hint.
    pub fn set_udp_done(&mut self, enabled: bool) {
        if let Feedback::Udp { done, .. } = &mut self.feedback {
            *done = enabled;
        }
    }
    fn charge(&mut self, old: usize, new: usize) -> Result<()> {
        let next = self
            .cache_bytes
            .checked_sub(old)
            .and_then(|value| value.checked_add(new))
            .ok_or(Error::Limit)?;
        if next > self.cache_limit {
            return Err(Error::Limit);
        }
        self.cache_bytes = next;
        Ok(())
    }
    // UDP can dispense with XOR on pressure. TCP's hard limit remains terminal.
    fn admit_native(&mut self, old: usize, new: usize) -> Result<bool> {
        if self.kind() == Kind::Udp && new.saturating_sub(old) > MAX_CACHE_BYTES - self.cache_bytes
        {
            return Ok(false);
        }
        self.charge(old, new)?;
        Ok(true)
    }
    fn sealed_bytes(page: &Sealed) -> usize {
        page.page
            .symbols
            .iter()
            .flatten()
            .map(Bytes::len)
            .sum::<usize>()
            + page.parity.as_ref().map_or(0, Bytes::len)
    }
    fn early_bytes(page: &Early) -> usize {
        page.symbols
            .values()
            .map(|(_, bytes)| bytes.len())
            .sum::<usize>()
            + page.parity.as_ref().map_or(0, Bytes::len)
    }
    pub fn plain(&mut self, end: u64) -> Result<()> {
        if !self.pages.is_empty() || end < self.next_base {
            return Err(Error::Offset);
        }
        self.next_base = end;
        Ok(())
    }
    // A hole is local to its UDP page. It must not pin later completed pages
    // or move the native admission window behind the reliable SEAL stream.
    fn udp_admission(&self, id: u64) -> UdpAdmission {
        if let Feedback::Udp { receipts, .. } = &self.feedback
            && receipts.contains_key(&id)
        {
            return UdpAdmission::ReceiptOnly;
        }
        if id < self.next_seal {
            return if self.pages.contains_key(&id) {
                UdpAdmission::Repair
            } else {
                UdpAdmission::Ignore
            };
        }
        if id - self.next_seal >= MAX_PAGES as u64 {
            UdpAdmission::Ignore
        } else if self.early.len() + self.pages.len() == MAX_PAGES && !self.early.contains_key(&id)
        {
            UdpAdmission::ReceiptOnly
        } else {
            UdpAdmission::Repair
        }
    }
    // Called only within the SEAL horizon. Never evict an unrelated page to
    // make room for an original, or restart a receipt's XOR after space frees up.
    fn keep_udp_receipt(&mut self, id: u64) -> Result<&mut UdpReceipt> {
        let Feedback::Udp { receipts, .. } = &mut self.feedback else {
            return Err(Error::Protocol);
        };
        Ok(receipts.entry(id).or_insert_with(|| {
            if let Some(p) = self.pages.remove(&id) {
                self.cache_bytes -= Self::sealed_bytes(&p);
                UdpReceipt::sealed(&p.page, p.page.delivered)
            } else if let Some(p) = self.early.remove(&id) {
                self.cache_bytes -= Self::early_bytes(&p);
                UdpReceipt::early(&p)
            } else {
                UdpReceipt::default()
            }
        }))
    }
    fn retire_udp(&mut self, id: u64) {
        if let Some(page) = self.pages.remove(&id) {
            self.cache_bytes -= Self::sealed_bytes(&page);
        }
    }
    fn expire_udp(&mut self, now: Instant) {
        let Feedback::Udp { receipts, .. } = &mut self.feedback else {
            return;
        };
        // First evidence can arrive out of order, even though SEAL is ordered.
        self.pages.retain(|&id, page| {
            if now.saturating_duration_since(page.at) < UDP_TTL {
                return true;
            }
            receipts.insert(id, UdpReceipt::sealed(&page.page, page.page.delivered));
            self.cache_bytes -= Self::sealed_bytes(page);
            false
        });
        self.early.retain(|&id, page| {
            if now.saturating_duration_since(page.at) < UDP_TTL {
                return true;
            }
            receipts.insert(id, UdpReceipt::early(page));
            self.cache_bytes -= Self::early_bytes(page);
            false
        });
    }
    pub fn input(&mut self, f: &Frame, native: bool, now: Instant) -> Result<Effects> {
        let mut effects = Effects::new();
        let id = f.uint(0)?;
        // Validate reliable sequence numbers before moving the retirement floor.
        // A forged far-future SEAL must not loop through an attacker-chosen range.
        if f.op == "SEAL" && (native || id != self.next_seal) {
            return Err(Error::Protocol);
        }
        let kind = self.kind();
        let mut receipt_only = false;
        if let Feedback::Tcp { floor, .. } = self.feedback {
            if id < floor {
                return Ok(effects);
            }
            if id >= floor + MAX_PAGES as u64 {
                return Err(Error::Limit);
            }
        } else {
            // Input can win the timer race. Never complete an expired page.
            let at = if id < self.next_seal {
                self.pages.get(&id).map(|p| p.at)
            } else {
                self.early.get(&id).map(|p| p.at)
            };
            if at.is_some_and(|t| now.saturating_duration_since(t) >= UDP_TTL) {
                self.expire_udp(now);
            }
            if native {
                match self.udp_admission(id) {
                    UdpAdmission::Repair => {}
                    UdpAdmission::ReceiptOnly if f.op == "SYMBOL" => receipt_only = true,
                    _ => return Ok(effects),
                }
            }
        }
        match f.op.as_str() {
            "SYMBOL" => {
                if !native {
                    return Err(Error::Protocol);
                }
                let i = usize::try_from(f.uint(1)?).map_err(|_| Error::TooLarge)?;
                let offset = f.uint(2)?;
                let b = f.data(4)?;
                if i >= 8 || b.len() > self.max || f.uint(3)? != b.len() as u64 {
                    return Err(Error::TooLarge);
                }
                let exists = self
                    .pages
                    .get(&id)
                    .is_some_and(|page| page.page.symbols.get(i).is_some_and(Option::is_some))
                    || self
                        .early
                        .get(&id)
                        .is_some_and(|page| page.symbols.contains_key(&i));
                if kind == Kind::Udp {
                    let length = u16::try_from(b.len()).map_err(|_| Error::TooLarge)?;
                    let base = offset.checked_sub(i as u64).ok_or(Error::Offset)?;
                    if id >= self.next_seal {
                        let ahead = id - self.next_seal;
                        if !(self.next_base + ahead..=self.next_base + 8 * ahead).contains(&base)
                            || self
                                .early
                                .get(&id)
                                .and_then(|p| p.symbols.first_key_value())
                                .is_some_and(|(&j, (seq, _))| *seq != base + j as u64)
                        {
                            return Err(Error::Offset);
                        }
                    }
                    if receipt_only || !exists && !self.admit_native(0, b.len())? {
                        let receipt = self.keep_udp_receipt(id)?;
                        if receipt.original(i, base, length)? {
                            effects.data.push((offset, b));
                        }
                        if receipt.complete()
                            && let Feedback::Udp { receipts, .. } = &mut self.feedback
                        {
                            receipts.remove(&id);
                        }
                        return Ok(effects);
                    }
                } else if !exists {
                    self.charge(0, b.len())?;
                }
                if let Some(sealed) = self.pages.get_mut(&id) {
                    let expected = if kind == Kind::Tcp {
                        checked_add(
                            sealed.page.base,
                            sealed.page.lengths[..i.min(sealed.page.lengths.len())]
                                .iter()
                                .sum(),
                        )?
                    } else {
                        sealed.page.base + i as u64
                    };
                    if offset != expected {
                        return Err(Error::Offset);
                    }
                    sealed.page.insert(i, b.clone())?;
                    if kind == Kind::Udp {
                        sealed.page.delivered |= 1 << i;
                    }
                } else {
                    let e = self.early.entry(id).or_insert_with(|| Early {
                        symbols: BTreeMap::new(),
                        parity: None,
                        at: now,
                    });
                    if let Some((old_offset, old)) = e.symbols.get(&i) {
                        if *old_offset != offset || old != &b {
                            return Err(Error::Protocol);
                        }
                    } else {
                        e.symbols.insert(i, (offset, b.clone()));
                    }
                }
                if kind == Kind::Udp && !exists {
                    effects.data.push((offset, b));
                }
            }
            "PARITY" => {
                if !native {
                    return Err(Error::Protocol);
                }
                let b = f.data(1)?;
                if b.len() > self.max {
                    return Err(Error::TooLarge);
                }
                let previous = self
                    .pages
                    .get(&id)
                    .and_then(|page| page.parity.as_ref())
                    .or_else(|| self.early.get(&id).and_then(|page| page.parity.as_ref()))
                    .map_or(0, Bytes::len);
                if !self.admit_native(previous, b.len())? {
                    return Ok(effects);
                }
                if let Some(sealed) = self.pages.get_mut(&id) {
                    sealed.parity = Some(b);
                } else {
                    self.early
                        .entry(id)
                        .or_insert_with(|| Early {
                            symbols: BTreeMap::new(),
                            parity: None,
                            at: now,
                        })
                        .parity = Some(b);
                }
            }
            "SEAL" => {
                if native || id != self.next_seal || f.text(3)? != kind.text() {
                    return Err(Error::Protocol);
                }
                let base = f.uint(1)?;
                if base != self.next_base {
                    return Err(Error::Offset);
                }
                let lengths = f
                    .get(2)?
                    .a()?
                    .iter()
                    .map(|v| usize::try_from(v.u()?).map_err(|_| Error::TooLarge))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let limit = if kind == Kind::Udp {
                    self.max.min(u16::MAX as usize)
                } else {
                    self.max
                };
                let mut page = Page::new(base, lengths, limit)?;
                let next_base = checked_add(
                    base,
                    if kind == Kind::Tcp {
                        page.lengths.iter().sum()
                    } else {
                        page.lengths.len()
                    },
                )?;
                let next_seal = checked_add(self.next_seal, 1)?;
                let mut expired = false;
                let mut request_at = now;
                match &mut self.feedback {
                    Feedback::Tcp { wait, .. } => request_at += *wait,
                    Feedback::Udp { receipts, .. } => {
                        if let Some(receipt) = receipts.get_mut(&id) {
                            receipt.seal(&page)?;
                            expired = true;
                            if receipt.complete() {
                                receipts.remove(&id);
                            }
                        }
                        if let Some(old) = id.checked_sub(MAX_PAGES as u64) {
                            receipts.remove(&old);
                        }
                    }
                }
                self.next_base = next_base;
                self.next_seal = next_seal;
                if kind == Kind::Udp {
                    // Only an ordered, validated SEAL can displace a live page.
                    if let Some((&oldest, _)) = self.pages.first_key_value() {
                        if id - oldest >= MAX_PAGES as u64 {
                            self.retire_udp(oldest);
                        } else if !expired
                            && !self.early.contains_key(&id)
                            && self.pages.len() + self.early.len() == MAX_PAGES
                        {
                            self.keep_udp_receipt(oldest)?;
                        }
                    }
                    if expired {
                        return Ok(effects);
                    }
                }
                let mut parity = None;
                let mut at = now;
                if let Some(early) = self.early.remove(&id) {
                    if kind == Kind::Udp {
                        at = early.at;
                    }
                    for (i, (offset, b)) in early.symbols {
                        if i >= page.lengths.len() {
                            return Err(Error::Protocol);
                        }
                        let expected = if kind == Kind::Tcp {
                            checked_add(base, page.lengths[..i].iter().sum())?
                        } else {
                            base + i as u64
                        };
                        if offset != expected {
                            return Err(Error::Offset);
                        }
                        page.insert(i, b)?;
                        if kind == Kind::Udp {
                            page.delivered |= 1 << i;
                        }
                    }
                    parity = early.parity;
                }
                self.pages.insert(
                    id,
                    Sealed {
                        page,
                        parity,
                        at,
                        requested: false,
                        request_at,
                    },
                );
            }
            "FILL" => {
                if native || kind != Kind::Tcp {
                    return Err(Error::Protocol);
                }
                let i = usize::try_from(f.uint(1)?).map_err(|_| Error::TooLarge)?;
                let b = f.data(2)?;
                let page = self.pages.get(&id).ok_or(Error::Protocol)?;
                if page.page.symbols.get(i).is_some_and(Option::is_none) {
                    self.charge(0, b.len())?;
                }
                self.pages
                    .get_mut(&id)
                    .ok_or(Error::Protocol)?
                    .page
                    .insert(i, b)?;
            }
            _ => return Err(Error::Protocol),
        }
        if let Some(sealed) = self.pages.get_mut(&id)
            && let Some(parity) = &sealed.parity
            && let Some(i) = sealed.page.repair(parity.clone())?
        {
            let old = sealed.parity.as_ref().map_or(0, Bytes::len);
            let new = sealed.page.symbols[i].as_ref().map_or(0, Bytes::len);
            self.cache_bytes = self.cache_bytes - old + new;
            sealed.parity = None;
            if kind == Kind::Udp
                && let Some(b) = sealed.page.take_new(i)
            {
                effects.data.push((sealed.page.base + i as u64, b));
            }
        }
        if kind == Kind::Tcp {
            self.drain_tcp(&mut effects)?;
        } else if self.pages.get(&id).is_some_and(|p| p.page.missing() == 0) {
            self.retire_udp(id);
            if matches!(self.feedback, Feedback::Udp { done: true, .. }) {
                effects
                    .control
                    .push(Frame::new(crate::Protocol::Folio, "DONE", vec![V::U(id)]));
            }
        }
        Ok(effects)
    }
    fn drain_tcp(&mut self, effects: &mut Effects) -> Result<()> {
        let Feedback::Tcp { floor, .. } = &mut self.feedback else {
            return Err(Error::Protocol);
        };
        while let Some(sealed) = self.pages.get(floor) {
            if sealed.page.missing() != 0 {
                break;
            }
            let id = *floor;
            let sealed = self.pages.remove(&id).ok_or(Error::Protocol)?;
            self.cache_bytes -= Self::sealed_bytes(&sealed);
            effects.data.push((sealed.page.base, sealed.page.joined()?));
            effects
                .control
                .push(Frame::new(crate::Protocol::Folio, "DONE", vec![V::U(id)]));
            *floor += 1;
        }
        Ok(())
    }
    pub fn tick(&mut self, now: Instant) -> Result<Effects> {
        let mut effects = Effects::new();
        if self.kind() == Kind::Tcp {
            if self
                .early
                .values()
                .any(|page| now.saturating_duration_since(page.at) >= Duration::from_secs(30))
            {
                return Err(Error::Timeout);
            }
            for (id, sealed) in &mut self.pages {
                if !sealed.requested && sealed.page.missing() != 0 && now >= sealed.request_at {
                    sealed.requested = true;
                    effects.control.push(Frame::new(
                        crate::Protocol::Folio,
                        "NEED",
                        vec![V::U(*id), V::U(sealed.page.missing() as u64)],
                    ));
                }
            }
        } else {
            self.expire_udp(now);
        }
        Ok(effects)
    }
}

#[cfg(test)]
mod tests;
