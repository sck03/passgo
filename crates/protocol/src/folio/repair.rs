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
        }
    }
    /// Only newly sealed TCP pages take this wait; existing absolute deadlines stay fixed.
    pub fn set_tcp_wait(&mut self, wait: Duration) {
        if let Feedback::Tcp { wait: current, .. } = &mut self.feedback {
            *current = wait.clamp(Duration::from_millis(15), Duration::from_millis(100));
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
        if next > MAX_CACHE_BYTES {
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
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{Protocol, folio::parity};
    fn receipt_count(r: &Repairs) -> usize {
        match &r.feedback {
            Feedback::Udp { receipts, .. } => receipts.len(),
            Feedback::Tcp { .. } => 0,
        }
    }
    fn frame(op: &str, fields: Vec<V>) -> Frame {
        Frame::new(Protocol::Folio, op, fields)
    }
    fn udp_seal(id: u64) -> Frame {
        let mut f = seal(Kind::Udp);
        f.fields[0] = V::U(id);
        f.fields[1] = V::U(2 * id);
        f
    }
    fn udp_symbol(id: u64, i: u64) -> Frame {
        let bytes = Bytes::from_static(if i == 0 { b"abc" } else { b"de" });
        frame(
            "SYMBOL",
            vec![
                V::U(id),
                V::U(i),
                V::U(2 * id + i),
                V::U(bytes.len() as u64),
                V::B(bytes),
            ],
        )
    }
    #[test]
    fn disabling_udp_cancellation_still_retires_repairs_and_preserves_tcp_done() {
        let now = Instant::now();
        for kind in [Kind::Udp, Kind::Tcp] {
            let mut r = Repairs::new(kind, 1000);
            r.set_udp_done(false);
            r.input(&seal(kind), false, now).unwrap();
            r.input(&udp_symbol(0, 0), true, now).unwrap();
            let xor = parity(&[Bytes::from_static(b"abc"), Bytes::from_static(b"de")]).unwrap();
            let effects = r
                .input(&frame("PARITY", vec![V::U(0), V::B(xor)]), true, now)
                .unwrap();
            if kind == Kind::Udp {
                assert!(effects.control.is_empty());
                assert_eq!(effects.data, [(1, Bytes::from_static(b"de"))]);
                assert!(
                    r.input(&udp_symbol(0, 1), true, now)
                        .unwrap()
                        .data
                        .is_empty()
                );
            } else {
                assert_eq!(effects.control[0].op, "DONE");
                assert_eq!(effects.data, [(0, Bytes::from_static(b"abcde"))]);
            }
            assert!(!r.pending());
            assert_eq!(r.cache_bytes, 0);
        }
    }
    #[test]
    fn udp_seals_can_outrun_originals_without_turning_repair_expiry_into_loss() {
        let now = Instant::now();
        let late = now + Duration::from_millis(350);
        let mut r = Repairs::new(Kind::Udp, 1000);
        for id in 0..MAX_PAGES as u64 {
            r.input(&udp_seal(id), false, now).unwrap();
        }
        r.tick(late).unwrap();
        assert!(!r.pending());
        assert_eq!(r.deadline(), None);
        for id in (0..MAX_PAGES as u64).rev() {
            let xor = frame("PARITY", vec![V::U(id), V::B(Bytes::from_static(b"abc"))]);
            for i in [1, 0] {
                let symbol = udp_symbol(id, i);
                let effects = r.input(&symbol, true, late).unwrap();
                assert_eq!(effects.data, [(id * 2 + i, symbol.data(4).unwrap())]);
                assert!(effects.control.is_empty());
                assert!(r.input(&symbol, true, late).unwrap().data.is_empty());
                assert!(r.input(&xor, true, late).unwrap().data.is_empty());
                assert!(!r.pending());
                assert_eq!(r.cache_bytes, 0);
            }
        }
    }
    #[test]
    fn udp_retired_receipts_validate_metadata_and_never_restart_xor() {
        let now = Instant::now();
        let late = now + UDP_TTL;
        let mut r = Repairs::new(Kind::Udp, 1000);
        let mut bad = udp_symbol(0, 1);
        bad.fields[2] = V::U(0);
        assert!(matches!(r.input(&bad, true, now), Err(Error::Offset)));
        r.input(&udp_symbol(0, 0), true, now).unwrap();
        r.tick(late).unwrap();
        assert_eq!(receipt_count(&r), 1);
        assert!(
            r.input(&udp_symbol(0, 0), true, late)
                .unwrap()
                .data
                .is_empty()
        );
        let mut wrong = udp_seal(0);
        wrong.fields[2] = V::A(vec![V::U(2), V::U(2)]);
        assert!(matches!(r.input(&wrong, false, late), Err(Error::Protocol)));
        assert_eq!(r.expected_end(), 0);
        r.input(&udp_seal(0), false, late).unwrap();
        bad.fields[2] = V::U(2);
        assert!(matches!(r.input(&bad, true, late), Err(Error::Offset)));
        bad.fields[2] = V::U(1);
        bad.fields[3] = V::U(1);
        bad.fields[4] = V::B(Bytes::from_static(b"d"));
        assert!(matches!(r.input(&bad, true, late), Err(Error::Protocol)));
        let xor = frame("PARITY", vec![V::U(0), V::B(Bytes::from_static(b"abc"))]);
        assert!(r.input(&xor, true, late).unwrap().data.is_empty());
        assert_eq!(
            r.input(&udp_symbol(0, 1), true, late).unwrap().data.len(),
            1
        );
        assert_eq!(receipt_count(&r), 0);
        assert_eq!(r.cache_bytes, 0);
        assert_eq!(r.deadline(), None);
    }
    #[test]
    fn udp_expiry_remembers_originals_received_on_either_side_of_a_seal() {
        let now = Instant::now();
        let late = now + UDP_TTL;
        for seal_first in [false, true] {
            let mut r = Repairs::new(Kind::Udp, 1000);
            let original = udp_symbol(0, 0);
            if seal_first {
                r.input(&udp_seal(0), false, now).unwrap();
            }
            assert_eq!(r.input(&original, true, now).unwrap().data.len(), 1);
            if !seal_first {
                r.input(&udp_seal(0), false, now).unwrap();
            }
            assert!(r.input(&original, true, late).unwrap().data.is_empty());
            assert_eq!(r.cache_bytes, 0);
            assert_eq!(receipt_count(&r), 1);
            assert_eq!(
                r.input(&udp_symbol(0, 1), true, late).unwrap().data.len(),
                1
            );
            assert_eq!(receipt_count(&r), 0);
        }
    }
    #[test]
    fn udp_receipts_are_bounded_on_both_sides_of_the_seal_window() {
        let mut now = Instant::now();
        let mut r = Repairs::new(Kind::Udp, 1000);
        let window = MAX_PAGES as u64;
        for id in 0..3 * window {
            r.input(&udp_seal(id), false, now).unwrap();
            now += UDP_TTL;
            r.tick(now).unwrap();
            assert!(receipt_count(&r) <= MAX_PAGES);
        }
        for id in 3 * window..4 * window {
            r.input(&udp_symbol(id, 1), true, now).unwrap();
        }
        now += UDP_TTL;
        r.tick(now).unwrap();
        assert_eq!(receipt_count(&r), 2 * MAX_PAGES);
        for id in [2 * window - 1, 4 * window] {
            assert!(
                r.input(&udp_symbol(id, 0), true, now)
                    .unwrap()
                    .data
                    .is_empty()
            );
        }
        for id in 3 * window..4 * window {
            assert_eq!(
                r.input(&udp_symbol(id, 0), true, now).unwrap().data.len(),
                1
            );
            assert!(
                r.input(&udp_seal(id), false, now)
                    .unwrap()
                    .control
                    .is_empty()
            );
        }
        assert_eq!(receipt_count(&r), 0);
        assert!(!r.pending());
        assert_eq!(r.cache_bytes, 0);
    }
    #[test]
    fn udp_hole_does_not_pin_other_pages_or_drop_the_next_burst() {
        let now = Instant::now();
        let mut r = Repairs::new(Kind::Udp, 1000);
        r.input(&udp_seal(0), false, now).unwrap();
        for id in 1..=64 {
            for i in [1, 0] {
                let effects = r.input(&udp_symbol(id, i), true, now).unwrap();
                assert_eq!(effects.data.len(), 1);
                assert_eq!(effects.data[0].0, 2 * id + i);
            }
            let effects = r.input(&udp_seal(id), false, now).unwrap();
            assert_eq!(
                effects.control.len(),
                1,
                "page {id} should complete independently"
            );
            assert_eq!(effects.control[0].op, "DONE");
            assert_eq!(effects.control[0].uint(0).unwrap(), id);
            assert_eq!(r.cache_bytes, 0);
            assert!(
                r.input(&udp_symbol(id, 0), true, now)
                    .unwrap()
                    .data
                    .is_empty()
            );
        }
        assert!(
            r.tick(now + Duration::from_millis(100))
                .unwrap()
                .control
                .is_empty()
        );
        assert!(!r.pending());
    }
    #[test]
    fn unsealed_udp_cache_expires_without_reopening_or_skipping_reliable_metadata() {
        let now = Instant::now();
        let end = now + Duration::from_millis(100);
        let mut r = Repairs::new(Kind::Udp, 1000);
        let source = udp_symbol(1, 0);
        r.input(&source, true, now).unwrap();
        r.input(
            &frame("PARITY", vec![V::U(1), V::B(Bytes::from_static(b"abc"))]),
            true,
            now,
        )
        .unwrap();
        r.input(&source, true, end - Duration::from_millis(1))
            .unwrap();
        assert!(r.pending());
        assert_eq!(r.cache_bytes, 6);
        assert_eq!(r.deadline(), Some(end));
        assert!(r.tick(end).unwrap().control.is_empty());
        assert_eq!(r.cache_bytes, 0);
        assert!(!r.pending());
        assert!(r.input(&source, true, end).unwrap().data.is_empty());
        assert!(r.input(&udp_seal(1), false, end).is_err());
        r.input(&udp_seal(0), false, end).unwrap();
        let mut bad = udp_seal(1);
        bad.fields[1] = V::U(1);
        assert!(matches!(r.input(&bad, false, end), Err(Error::Offset)));
        r.input(&udp_seal(1), false, end).unwrap();
        assert_eq!(r.expected_end(), 4);
        assert!(r.input(&source, true, end).unwrap().data.is_empty());
        assert_eq!(r.cache_bytes, 0);
        assert_eq!(r.pages.len(), 1);
        assert_eq!(r.input(&udp_symbol(2, 1), true, end).unwrap().data.len(), 1);
    }
    #[test]
    fn udp_first_arrival_fixes_expiry_even_if_seals_are_late_or_ordered_differently() {
        let now = Instant::now();
        let late = now + Duration::from_millis(90);
        let end = now + UDP_TTL;
        for tick_first in [false, true] {
            let mut r = Repairs::new(Kind::Udp, 1000);
            for id in [1, 2] {
                r.input(&udp_symbol(id, 0), true, now).unwrap();
            }
            r.input(&udp_seal(0), false, late).unwrap();
            r.input(&udp_seal(1), false, late).unwrap();
            assert_eq!(r.deadline(), Some(end));
            if tick_first {
                r.tick(end).unwrap();
            }
            let original = r.input(&udp_symbol(1, 1), true, end).unwrap();
            assert_eq!(original.data, [(3, Bytes::from_static(b"de"))]);
            assert!(original.control.is_empty());
            r.input(&udp_seal(2), false, end).unwrap();
            let original = r.input(&udp_symbol(2, 1), true, end).unwrap();
            assert_eq!(original.data, [(5, Bytes::from_static(b"de"))]);
            assert!(original.control.is_empty());
            assert_eq!(r.deadline(), Some(late + UDP_TTL));
            assert_eq!(r.cache_bytes, 0);
            assert_eq!(r.expected_end(), 6);
            assert_eq!(r.input(&udp_symbol(0, 1), true, end).unwrap().data.len(), 1);
        }
    }
    #[test]
    fn udp_byte_pressure_does_not_reset_or_poison_the_next_page() {
        let now = Instant::now();
        let mut r = Repairs::new(Kind::Udp, 1000);
        let payload = Bytes::from(vec![7; 1000]);
        for id in 0..16 {
            for i in 0..8 {
                let symbol = frame(
                    "SYMBOL",
                    vec![
                        V::U(id),
                        V::U(i),
                        V::U(8 * id + i),
                        V::U(1000),
                        V::B(payload.clone()),
                    ],
                );
                assert_eq!(r.input(&symbol, true, now).unwrap().data.len(), 1);
            }
        }
        for id in 0..4 {
            let parity = frame("PARITY", vec![V::U(id), V::B(payload.clone())]);
            r.input(&parity, true, now).unwrap();
        }
        assert_eq!(r.cache_bytes, 131_000);
        let next = frame(
            "SYMBOL",
            vec![V::U(16), V::U(0), V::U(128), V::U(1000), V::B(payload)],
        );
        assert_eq!(r.input(&next, true, now).unwrap().data.len(), 1);
        assert!(!r.early.contains_key(&16));
        assert_eq!(receipt_count(&r), 1);
        assert_eq!(r.cache_bytes, 131_000);
        let seal = frame(
            "SEAL",
            vec![V::U(0), V::U(0), V::A(vec![V::U(1000); 8]), V::from("udp")],
        );
        assert_eq!(r.input(&seal, false, now).unwrap().control.len(), 1);
        assert_eq!(r.cache_bytes, 122_000);
        // Free space must not restart XOR or redeliver the first original.
        assert!(r.input(&next, true, now).unwrap().data.is_empty());
        assert_eq!(r.cache_bytes, 122_000);
        r.tick(now + UDP_TTL).unwrap();
        assert_eq!(r.cache_bytes, 0);
        assert!(!r.pending());
    }
    #[test]
    fn udp_sheds_only_the_pressured_pages_xor_and_checks_later_metadata() {
        let now = Instant::now();
        for sealed in [false, true] {
            let mut r = Repairs::new(Kind::Udp, 1000);
            if sealed {
                r.input(&udp_seal(0), false, now).unwrap();
            }
            let first = udp_symbol(0, 0);
            r.input(&first, true, now).unwrap();
            // Fill with real payloads from other pages, leaving a single byte.
            let mut remaining = MAX_CACHE_BYTES - r.cache_bytes - 1;
            let mut seq = 2;
            for id in 1..=17 {
                for i in 0..8 {
                    let n = remaining.min(1000);
                    let original = frame(
                        "SYMBOL",
                        vec![
                            V::U(id),
                            V::U(i),
                            V::U(seq),
                            V::U(n as u64),
                            V::B(vec![9; n].into()),
                        ],
                    );
                    assert_eq!(r.input(&original, true, now).unwrap().data.len(), 1);
                    remaining -= n;
                    seq += 1;
                    if remaining == 0 {
                        break;
                    }
                }
            }
            assert_eq!(r.cache_bytes, MAX_CACHE_BYTES - 1);
            // A full cache must not turn a duplicate into a fresh delivery.
            assert!(r.input(&first, true, now).unwrap().data.is_empty());
            let next = udp_symbol(0, 1);
            let result = r.input(&next, true, now).unwrap();
            assert_eq!(result.data, vec![(1, Bytes::from_static(b"de"))]);
            assert!(result.control.is_empty());
            assert_eq!(r.cache_bytes, MAX_CACHE_BYTES - 4);
            assert!(r.input(&next, true, now).unwrap().data.is_empty());
            assert_eq!(r.early.len(), 17);
            assert!(r.pages.is_empty());
            if !sealed {
                let mut malformed = udp_seal(0);
                malformed.fields[2] = V::A(vec![V::U(3), V::U(4)]);
                assert!(matches!(
                    r.input(&malformed, false, now),
                    Err(Error::Protocol)
                ));
                assert!(
                    r.input(&udp_seal(0), false, now)
                        .unwrap()
                        .control
                        .is_empty()
                );
            }
            assert_eq!(receipt_count(&r), 0);
            r.tick(now + UDP_TTL).unwrap();
            assert_eq!(r.cache_bytes, 0);
            assert!(!r.pending());
        }
    }
    #[test]
    fn udp_native_input_cannot_evict_a_hole_or_allocate_beyond_the_window() {
        let now = Instant::now();
        let mut r = Repairs::new(Kind::Udp, 1000);
        r.input(&udp_seal(0), false, now).unwrap();
        for id in 2..=MAX_PAGES as u64 {
            r.input(&udp_symbol(id, 0), true, now).unwrap();
        }
        assert_eq!(r.pages.len() + r.early.len(), MAX_PAGES);
        for id in [33, 1_000_000] {
            assert!(
                r.input(&udp_symbol(id, 1), true, now)
                    .unwrap()
                    .data
                    .is_empty()
            );
            assert!(r.pages.contains_key(&0));
        }
        assert_eq!(receipt_count(&r), 0);
        let first = udp_symbol(1, 1);
        assert_eq!(
            r.input(&first, true, now).unwrap().data,
            vec![(3, Bytes::from_static(b"de"))]
        );
        assert!(!r.early.contains_key(&1));
        assert!(r.pages.contains_key(&0));
        assert_eq!(receipt_count(&r), 1);
        assert!(
            r.input(&udp_seal(1), false, now)
                .unwrap()
                .control
                .is_empty()
        );
        assert_eq!(r.pages.len() + r.early.len(), MAX_PAGES);
        assert!(r.pages.contains_key(&0));
        assert!(r.input(&first, true, now).unwrap().data.is_empty());
        assert_eq!(r.input(&udp_symbol(1, 0), true, now).unwrap().data[0].0, 2);
        assert_eq!(receipt_count(&r), 0);
        r.tick(now + Duration::from_millis(100)).unwrap();
        assert_eq!(r.cache_bytes, 0);
        assert!(!r.pending());
    }
    #[test]
    fn udp_pressure_retains_delivery_bits_when_an_ordered_seal_needs_space() {
        let now = Instant::now();
        let mut r = Repairs::new(Kind::Udp, 1000);
        r.input(&udp_seal(0), false, now).unwrap();
        r.input(&udp_symbol(0, 0), true, now).unwrap();
        for id in 2..=MAX_PAGES as u64 {
            r.input(&udp_symbol(id, 0), true, now).unwrap();
        }
        r.input(&udp_seal(1), false, now).unwrap();
        assert!(!r.pages.contains_key(&0));
        assert_eq!(r.cache_bytes, (MAX_PAGES - 1) * 3);
        assert!(
            r.input(&udp_symbol(0, 0), true, now)
                .unwrap()
                .data
                .is_empty()
        );
        let late = udp_symbol(0, 1);
        let delivered = r.input(&late, true, now).unwrap();
        assert_eq!(delivered.data, vec![(1, Bytes::from_static(b"de"))]);
        assert!(delivered.control.is_empty());
        assert!(r.input(&late, true, now).unwrap().data.is_empty());
        assert_eq!(receipt_count(&r), 0);
    }
    #[test]
    fn unsealed_tcp_data_has_a_fixed_deadline_and_duplicate_symbols_cannot_extend_it() {
        let now = Instant::now();
        let mut r = Repairs::new(Kind::Tcp, 1000);
        let symbol = frame(
            "SYMBOL",
            vec![
                V::U(0),
                V::U(0),
                V::U(0),
                V::U(1),
                V::B(Bytes::from_static(b"x")),
            ],
        );
        r.input(&symbol, true, now).unwrap();
        r.input(&symbol, true, now + Duration::from_secs(29))
            .unwrap();
        assert_eq!(r.deadline(), Some(now + Duration::from_secs(30)));
        assert!(matches!(
            r.tick(now + Duration::from_secs(30)),
            Err(Error::Timeout)
        ));
    }
    #[test]
    fn repair_cache_has_a_byte_budget_even_with_many_small_pages_and_frees_retired_data() {
        let now = Instant::now();
        let mut r = Repairs::new(Kind::Tcp, 1000);
        for page in 0..32u64 {
            for index in 0..4u64 {
                r.input(
                    &frame(
                        "SYMBOL",
                        vec![
                            V::U(page),
                            V::U(index),
                            V::U(page * 4000 + index * 1000),
                            V::U(1000),
                            V::B(vec![7; 1000].into()),
                        ],
                    ),
                    true,
                    now,
                )
                .unwrap();
            }
        }
        assert_eq!(r.cache_bytes, 128000);
        for page in 0..3 {
            r.input(
                &frame("PARITY", vec![V::U(page), V::B(vec![0; 1000].into())]),
                true,
                now,
            )
            .unwrap();
        }
        assert!(matches!(
            r.input(
                &frame("PARITY", vec![V::U(3), V::B(vec![0; 1000].into())]),
                true,
                now
            ),
            Err(Error::Limit)
        ));
        let effects = r
            .input(
                &frame(
                    "SEAL",
                    vec![V::U(0), V::U(0), V::A(vec![V::U(1000); 4]), V::from("tcp")],
                ),
                false,
                now,
            )
            .unwrap();
        assert_eq!(effects.data[0].1.len(), 4000);
        assert_eq!(r.cache_bytes, 126000);
        r.input(
            &frame(
                "SYMBOL",
                vec![
                    V::U(32),
                    V::U(0),
                    V::U(128000),
                    V::U(1000),
                    V::B(vec![1; 1000].into()),
                ],
            ),
            true,
            now,
        )
        .unwrap();
        assert!(r.cache_bytes <= MAX_CACHE_BYTES);
    }
    fn seal(kind: Kind) -> Frame {
        frame(
            "SEAL",
            vec![
                V::U(0),
                V::U(0),
                V::A(vec![V::U(3), V::U(2)]),
                V::from(kind.text()),
            ],
        )
    }
    #[test]
    fn adaptive_wait_changes_only_future_pages_and_never_postpones_an_existing_hole() {
        let now = Instant::now();
        let mut r = Repairs::new(Kind::Tcp, 1000);
        r.set_tcp_wait(Duration::from_millis(50));
        r.input(&seal(Kind::Tcp), false, now).unwrap();
        r.set_tcp_wait(Duration::from_secs(60));
        assert_eq!(r.deadline(), Some(now + Duration::from_millis(50)));
        assert!(
            r.tick(now + Duration::from_millis(49))
                .unwrap()
                .control
                .is_empty()
        );
        let effects = r.tick(now + Duration::from_millis(50)).unwrap();
        assert_eq!(effects.control[0].op, "NEED");
        assert!(
            r.tick(now + Duration::from_secs(1))
                .unwrap()
                .control
                .is_empty()
        );
    }
    #[test]
    fn every_adaptive_page_size_repairs_one_udp_erasure_without_duplicate_delivery() {
        for count in [2, 3, 4, 6, 8] {
            let now = Instant::now();
            let symbols: Vec<Bytes> = (0..count).map(|i| vec![i as u8; i + 1].into()).collect();
            let mut r = Repairs::new(Kind::Udp, 1000);
            r.input(
                &frame(
                    "SEAL",
                    vec![
                        V::U(0),
                        V::U(0),
                        V::A(symbols.iter().map(|s| V::U(s.len() as u64)).collect()),
                        V::from("udp"),
                    ],
                ),
                false,
                now,
            )
            .unwrap();
            let mut delivered = Vec::new();
            for (i, symbol) in symbols.iter().enumerate().take(count - 1) {
                delivered.extend(
                    r.input(
                        &frame(
                            "SYMBOL",
                            vec![
                                V::U(0),
                                V::U(i as u64),
                                V::U(i as u64),
                                V::U(symbol.len() as u64),
                                V::B(symbol.clone()),
                            ],
                        ),
                        true,
                        now,
                    )
                    .unwrap()
                    .data,
                );
            }
            delivered.extend(
                r.input(
                    &frame("PARITY", vec![V::U(0), V::B(parity(&symbols).unwrap())]),
                    true,
                    now,
                )
                .unwrap()
                .data,
            );
            assert_eq!(delivered.len(), count);
            for (i, symbol) in symbols.iter().enumerate() {
                assert_eq!(
                    delivered
                        .iter()
                        .filter(|(seq, b)| *seq == i as u64 && b == symbol)
                        .count(),
                    1
                );
            }
            assert!(
                r.input(
                    &frame("PARITY", vec![V::U(0), V::B(parity(&symbols).unwrap())]),
                    true,
                    now
                )
                .unwrap()
                .data
                .is_empty()
            );
            assert!(
                r.tick(now + Duration::from_secs(1))
                    .unwrap()
                    .control
                    .iter()
                    .all(|f| f.op != "NEED")
            );
        }
    }
    #[test]
    fn parity_before_symbols_repairs_exact_length_and_late_symbol_is_deduplicated() {
        for kind in [Kind::Tcp, Kind::Udp] {
            let mut r = Repairs::new(kind, 1000);
            r.input(&seal(kind), false, Instant::now()).unwrap();
            let parity = parity(&[Bytes::from_static(b"abc"), Bytes::from_static(b"de")]).unwrap();
            assert!(
                r.input(
                    &frame("PARITY", vec![V::U(0), V::B(parity)]),
                    true,
                    Instant::now()
                )
                .unwrap()
                .data
                .is_empty()
            );
            let effects = r
                .input(
                    &frame(
                        "SYMBOL",
                        vec![
                            V::U(0),
                            V::U(0),
                            V::U(0),
                            V::U(3),
                            V::B(Bytes::from_static(b"abc")),
                        ],
                    ),
                    true,
                    Instant::now(),
                )
                .unwrap();
            assert_eq!(
                effects
                    .data
                    .iter()
                    .flat_map(|(_, b)| b.iter().copied())
                    .collect::<Vec<_>>(),
                b"abcde"
            );
            assert!(
                r.input(
                    &frame(
                        "SYMBOL",
                        vec![
                            V::U(0),
                            V::U(1),
                            V::U(if kind == Kind::Tcp { 3 } else { 1 }),
                            V::U(2),
                            V::B(Bytes::from_static(b"de"))
                        ]
                    ),
                    true,
                    Instant::now(),
                )
                .unwrap()
                .data
                .is_empty()
            );
        }
    }
    #[test]
    fn entire_tcp_page_loss_requests_reliable_fill_udp_never_requests_it() {
        for kind in [Kind::Tcp, Kind::Udp] {
            let mut r = Repairs::new(kind, 1000);
            let start = Instant::now();
            r.input(&seal(kind), false, start).unwrap();
            let deadline = r.deadline().unwrap();
            assert!(
                r.tick(deadline - Duration::from_millis(1))
                    .unwrap()
                    .control
                    .is_empty()
            );
            let effects = r.tick(start + Duration::from_secs(1)).unwrap();
            if kind == Kind::Tcp {
                assert_eq!(effects.control[0].op, "NEED");
                assert_eq!(effects.control[0].uint(1).unwrap(), 3);
                r.input(
                    &frame(
                        "FILL",
                        vec![V::U(0), V::U(1), V::B(Bytes::from_static(b"de"))],
                    ),
                    false,
                    Instant::now(),
                )
                .unwrap();
                let effects = r
                    .input(
                        &frame(
                            "FILL",
                            vec![V::U(0), V::U(0), V::B(Bytes::from_static(b"abc"))],
                        ),
                        false,
                        Instant::now(),
                    )
                    .unwrap();
                assert_eq!(effects.data[0].1, b"abcde"[..]);
            } else {
                assert!(effects.control.is_empty());
                assert!(effects.data.is_empty());
                assert!(!r.pending());
            }
        }
    }
    #[test]
    fn far_future_seal_is_rejected_before_retirement_and_does_not_damage_state() {
        for kind in [Kind::Tcp, Kind::Udp] {
            let mut repairs = Repairs::new(kind, 1000);
            let mut bad = seal(kind);
            bad.fields[0] = V::U(crate::MAX_COUNTER);
            assert!(repairs.input(&bad, false, Instant::now()).is_err());
            assert!(!matches!(repairs.feedback, Feedback::Tcp { floor, .. } if floor != 0));
            assert_eq!(repairs.next_seal, 0);
            repairs.input(&seal(kind), false, Instant::now()).unwrap();
            assert!(repairs.pending());
        }
    }
}
