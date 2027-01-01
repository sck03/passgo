use crate::{
    Error, Kind, Result, checked_add,
    folio::Page,
    wire::{Frame, Value as V},
};
use bytes::Bytes;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
// A page owns at most eight symbols plus its map node, descriptor and parity.
// Account references and payload storage separately, including empty datagrams.
const PAGE_BYTES: usize = 1024;
const RECEIPT_BYTES: usize = 128;
pub const fn tcp_page_credit(window: usize) -> usize {
    window.div_ceil(PAGE_BYTES)
}
const UDP_TTL: Duration = Duration::from_millis(100);
struct Early {
    symbols: BTreeMap<usize, (u64, Bytes)>,
    parity: Option<Bytes>,
    descriptor: Option<Descriptor>,
    at: Instant,
}
#[derive(Clone, PartialEq, Eq)]
struct Descriptor {
    base: u64,
    lengths: Vec<usize>,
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
#[derive(Clone, Default)]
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
        if let Some(descriptor) = &page.descriptor {
            receipt.base = descriptor.base;
            receipt.count = descriptor.lengths.len() as u8;
            for (to, &length) in receipt.lengths.iter_mut().zip(&descriptor.lengths) {
                *to = length as u16;
            }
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
        if (self.count != 0 || self.seen != 0) && self.base != page.base {
            return Err(Error::Offset);
        }
        if self.count != 0
            && (usize::from(self.count) != page.lengths.len()
                || self.lengths[..usize::from(self.count)]
                    .iter()
                    .map(|&length| usize::from(length))
                    .ne(page.lengths.iter().copied()))
        {
            return Err(Error::Protocol);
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
        // Disjoint from live pages. Never reopen an expired repair.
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
    page_credit: usize,
    storage: usize,
    deadlines: BTreeSet<(Instant, u64)>,
}
pub struct Effects {
    pub data: Vec<(u64, Bytes)>,
    pub control: Vec<Frame>,
    pub storage_dropped: bool,
}
impl Effects {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            control: Vec::new(),
            storage_dropped: false,
        }
    }
}
impl Repairs {
    fn descriptor(&self, frame: &Frame) -> Result<Descriptor> {
        let values = frame.get(2)?.a()?;
        if values.is_empty() || values.len() > 8 {
            return Err(Error::TooLarge);
        }
        let limit = if self.kind() == Kind::Udp {
            self.max.min(u16::MAX as usize)
        } else {
            self.max
        };
        let lengths = values
            .iter()
            .map(|value| {
                let length = usize::try_from(value.u()?).map_err(|_| Error::TooLarge)?;
                if length > limit {
                    return Err(Error::TooLarge);
                }
                Ok(length)
            })
            .collect::<Result<Vec<_>>>()?;
        let base = frame.uint(1)?;
        let total = lengths.iter().try_fold(0usize, |total, &length| {
            total.checked_add(length).ok_or(Error::TooLarge)
        })?;
        checked_add(base, total)?;
        Ok(Descriptor { base, lengths })
    }
    fn validate_descriptor(&self, id: u64, descriptor: &Descriptor) -> Result<()> {
        if let Some(page) = self.pages.get(&id)
            && (page.page.base != descriptor.base || page.page.lengths != descriptor.lengths)
        {
            return Err(Error::Protocol);
        }
        if let Some(early) = self.early.get(&id) {
            if early
                .descriptor
                .as_ref()
                .is_some_and(|old| old != descriptor)
            {
                return Err(Error::Protocol);
            }
            for (&index, (offset, data)) in &early.symbols {
                self.validate_symbol(descriptor, index, *offset, data)?;
            }
        }
        if let Feedback::Udp { receipts, .. } = &self.feedback
            && let Some(receipt) = receipts.get(&id)
        {
            let page = Page::new(
                descriptor.base,
                descriptor.lengths.clone(),
                self.max.min(u16::MAX as usize),
            )?;
            let mut copy = receipt.clone();
            copy.seal(&page)?;
        }
        Ok(())
    }
    fn validate_symbol(
        &self,
        descriptor: &Descriptor,
        index: usize,
        offset: u64,
        data: &Bytes,
    ) -> Result<()> {
        if descriptor.lengths.get(index) != Some(&data.len()) {
            return Err(Error::Protocol);
        }
        let expected = if self.kind() == Kind::Udp {
            checked_add(descriptor.base, index)?
        } else {
            checked_add(descriptor.base, descriptor.lengths[..index].iter().sum())?
        };
        if offset != expected {
            return Err(Error::Offset);
        }
        Ok(())
    }
    fn repair_early_udp(&mut self, id: u64, effects: &mut Effects) -> Result<()> {
        let Some(early) = self.early.get(&id) else {
            return Ok(());
        };
        let Some(descriptor) = &early.descriptor else {
            return Ok(());
        };
        let mut page = Page::new(
            descriptor.base,
            descriptor.lengths.clone(),
            self.max.min(u16::MAX as usize),
        )?;
        for (&index, (_, data)) in &early.symbols {
            page.insert(index, data.clone())?;
            page.delivered |= 1 << index;
        }
        if let Some(parity) = &early.parity
            && let Some(index) = page.repair(parity.clone())?
            && let Some(data) = page.take_new(index)
        {
            effects.data.push((checked_add(page.base, index)?, data));
        }
        if page.missing() == 0 {
            let receipt = UdpReceipt::sealed(&page, page.delivered);
            let early = self.early.remove(&id).ok_or(Error::Protocol)?;
            self.cache_bytes -= Self::early_bytes(&early);
            self.deadlines.remove(&(early.at + UDP_TTL, id));
            if let Feedback::Udp { receipts, .. } = &mut self.feedback {
                receipts.insert(id, receipt);
            }
        }
        Ok(())
    }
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
        self.deadlines.first().map(|&(at, _)| at)
    }
    fn deadline_for(&self, id: u64) -> Option<Instant> {
        if let Some(early) = self.early.get(&id) {
            return Some(
                early.at
                    + if self.kind() == Kind::Udp {
                        UDP_TTL
                    } else {
                        Duration::from_secs(30)
                    },
            );
        }
        let page = self.pages.get(&id)?;
        match self.kind() {
            Kind::Udp => Some(page.at + UDP_TTL),
            Kind::Tcp => (!page.requested && page.page.missing() != 0).then_some(page.request_at),
        }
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
            deadlines: BTreeSet::new(),
            pages: BTreeMap::new(),
            cache_bytes: 0,
            cache_limit: 2 * crate::WINDOW,
            page_credit: tcp_page_credit(crate::WINDOW),
            storage: 2 * crate::WINDOW
                + (PAGE_BYTES + 2 * RECEIPT_BYTES) * tcp_page_credit(crate::WINDOW),
        }
    }
    /// Only newly sealed TCP pages take this wait; existing absolute deadlines stay fixed.
    pub fn set_tcp_wait(&mut self, wait: Duration) {
        if let Feedback::Tcp { wait: current, .. } = &mut self.feedback {
            *current = wait.clamp(Duration::from_millis(15), Duration::from_millis(100));
        }
    }
    /// The runtime has reserved this receive window before publishing credit.
    /// Data and parity share the prepaid receive window. Page references
    /// have a separate allowance, including for tiny symbols.
    pub fn grow_tcp_window(&mut self, window: usize) {
        if self.kind() == Kind::Tcp {
            self.cache_limit = self.cache_limit.max(window.saturating_mul(2));
            self.page_credit = self.page_credit.max(tcp_page_credit(window));
        }
    }
    pub fn retained(&self) -> usize {
        let receipts = match &self.feedback {
            Feedback::Udp { receipts, .. } => receipts.len(),
            _ => 0,
        };
        self.cache_bytes
            + (self.pages.len() + self.early.len()) * PAGE_BYTES
            + receipts * RECEIPT_BYTES
    }
    /// Upper bound for one more record. No allocation is based on a page ID.
    pub fn reservation(&self) -> usize {
        self.retained()
            .saturating_add(PAGE_BYTES)
            .saturating_add(self.max)
    }
    pub fn receipt_reservation(&self) -> usize {
        self.retained().saturating_add(RECEIPT_BYTES)
    }
    /// Supply reserved bytes separately from the permissible reordering span.
    /// The latter never authorizes allocations or invalidates a live receipt.
    pub fn set_udp_storage(&mut self, reserved: usize, span_bytes: usize) {
        if self.kind() == Kind::Udp {
            self.storage = reserved.max(self.retained());
            // A transient fall in free bytes cannot revoke validation metadata
            // already promised to late originals. This span grants no storage.
            let span = span_bytes.max(self.storage) / PAGE_BYTES;
            self.page_credit = if self.retained() == 0 {
                span
            } else {
                span.max(self.page_credit)
            };
            self.cache_limit = self.storage;
        }
    }
    fn room(&self) -> usize {
        self.storage.saturating_sub(self.retained())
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
    fn admit_native(&mut self, id: u64, old: usize, new: usize) -> Result<bool> {
        let extra = new.saturating_sub(old);
        if self.kind() == Kind::Udp
            && (extra > self.cache_limit.saturating_sub(self.cache_bytes)
                || extra.saturating_add(
                    if self.early.contains_key(&id) || self.pages.contains_key(&id) {
                        0
                    } else {
                        PAGE_BYTES
                    },
                ) > self.room())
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
        if self.early.contains_key(&id) {
            return UdpAdmission::Repair;
        }
        if id - self.next_seal >= self.page_credit as u64 || self.room() < RECEIPT_BYTES {
            UdpAdmission::Ignore
        } else if self.early.len() + self.pages.len() >= self.page_credit
            || self.room() < PAGE_BYTES
        {
            UdpAdmission::ReceiptOnly
        } else {
            UdpAdmission::Repair
        }
    }
    // Called only within the SEAL horizon. Never evict an unrelated page to
    // make room for an original, or restart a receipt's XOR after space frees up.
    fn keep_udp_receipt(&mut self, id: u64) -> Result<&mut UdpReceipt> {
        if let Some(at) = self.deadline_for(id) {
            self.deadlines.remove(&(at, id));
        }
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
            self.deadlines.remove(&(page.at + UDP_TTL, id));
            self.cache_bytes -= Self::sealed_bytes(&page);
        }
    }
    fn expire_udp(&mut self, now: Instant) {
        while let Some(&(at, id)) = self.deadlines.first()
            && at <= now
        {
            self.keep_udp_receipt(id).expect("UDP receipt");
        }
    }
    pub fn input(&mut self, f: &Frame, native: bool, now: Instant) -> Result<Effects> {
        let id = f.uint(0)?;
        let previous = self.deadline_for(id);
        let result = self.apply(f, native, now, id);
        let current = self.deadline_for(id);
        if previous != current {
            if let Some(at) = previous {
                self.deadlines.remove(&(at, id));
            }
            if let Some(at) = current {
                self.deadlines.insert((at, id));
            }
        }
        result
    }
    fn apply(&mut self, f: &Frame, native: bool, now: Instant, id: u64) -> Result<Effects> {
        let mut effects = Effects::new();
        // Validate reliable sequence numbers before moving the retirement floor.
        // A forged far-future SEAL must not loop through an attacker-chosen range.
        if f.op == "SEAL" && (native || id != self.next_seal) {
            return Err(Error::Protocol);
        }
        let kind = self.kind();
        let descriptor = if f.op == "PARITY" {
            if !native {
                return Err(Error::Protocol);
            }
            let descriptor = self.descriptor(f)?;
            let data = f.data(3)?;
            if data.len() > self.max
                || data.len() != descriptor.lengths.iter().copied().max().unwrap_or(0)
            {
                return Err(Error::Protocol);
            }
            self.validate_descriptor(id, &descriptor)?;
            if kind == Kind::Udp && id >= self.next_seal {
                let ahead = id - self.next_seal;
                if !(self.next_base.saturating_add(ahead)
                    ..=self.next_base.saturating_add(8u64.saturating_mul(ahead)))
                    .contains(&descriptor.base)
                {
                    return Err(Error::Offset);
                }
            }
            Some(descriptor)
        } else {
            None
        };
        let mut receipt_only = false;
        if let Feedback::Tcp { floor, .. } = self.feedback {
            if id < floor {
                return Ok(effects);
            }
            if id - floor >= self.page_credit as u64 {
                return Err(Error::Limit);
            }
        } else {
            // Input can win the timer race. Never complete an expired page.
            if self.deadline().is_some_and(|at| at <= now) {
                self.expire_udp(now);
            }
            if native {
                match self.udp_admission(id) {
                    UdpAdmission::Repair => {}
                    UdpAdmission::ReceiptOnly if f.op == "SYMBOL" => receipt_only = true,
                    UdpAdmission::Ignore if id >= self.next_seal => {
                        effects.storage_dropped = true;
                        return Ok(effects);
                    }
                    UdpAdmission::ReceiptOnly
                        if id >= self.next_seal
                            && matches!(&self.feedback, Feedback::Udp {receipts, ..} if !receipts.contains_key(&id)) =>
                    {
                        effects.storage_dropped = true;
                        return Ok(effects);
                    }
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
                if let Some(descriptor) = self
                    .early
                    .get(&id)
                    .and_then(|page| page.descriptor.as_ref())
                {
                    self.validate_symbol(descriptor, i, offset, &b)?;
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
                        if !(self.next_base.saturating_add(ahead)
                            ..=self.next_base.saturating_add(8u64.saturating_mul(ahead)))
                            .contains(&base)
                            || self
                                .early
                                .get(&id)
                                .and_then(|p| p.symbols.first_key_value())
                                .is_some_and(|(&j, (seq, _))| *seq != base + j as u64)
                        {
                            return Err(Error::Offset);
                        }
                    }
                    if receipt_only || !exists && !self.admit_native(id, 0, b.len())? {
                        let sealed = id < self.next_seal;
                        let receipt = self.keep_udp_receipt(id)?;
                        if receipt.original(i, base, length)? {
                            effects.data.push((offset, b));
                        }
                        if sealed
                            && receipt.complete()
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
                        descriptor: None,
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
                let b = f.data(3)?;
                if b.len() > self.max {
                    return Err(Error::TooLarge);
                }
                if self
                    .pages
                    .get(&id)
                    .and_then(|page| page.parity.as_ref())
                    .or_else(|| self.early.get(&id).and_then(|page| page.parity.as_ref()))
                    .is_some_and(|old| old != &b)
                {
                    return Err(Error::Protocol);
                }
                let previous = self
                    .pages
                    .get(&id)
                    .and_then(|page| page.parity.as_ref())
                    .or_else(|| self.early.get(&id).and_then(|page| page.parity.as_ref()))
                    .map_or(0, Bytes::len);
                if !self.admit_native(id, previous, b.len())? {
                    effects.storage_dropped = true;
                    return Ok(effects);
                }
                if let Some(sealed) = self.pages.get_mut(&id) {
                    sealed.parity = Some(b);
                } else {
                    let early = self.early.entry(id).or_insert_with(|| Early {
                        symbols: BTreeMap::new(),
                        parity: None,
                        descriptor: None,
                        at: now,
                    });
                    early.parity = Some(b);
                    early.descriptor = descriptor;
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
                self.validate_descriptor(
                    id,
                    &Descriptor {
                        base,
                        lengths: page.lengths.clone(),
                    },
                )?;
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
                        let floor = next_seal.saturating_sub(self.page_credit as u64);
                        while receipts
                            .first_key_value()
                            .is_some_and(|(&old, _)| old < floor)
                        {
                            receipts.pop_first();
                        }
                    }
                }
                self.next_base = next_base;
                self.next_seal = next_seal;
                if kind == Kind::Udp {
                    // Only an ordered, validated SEAL can displace a live page.
                    let floor = next_seal.saturating_sub(self.page_credit as u64);
                    while let Some((&oldest, _)) = self.pages.first_key_value()
                        && oldest < floor
                    {
                        self.retire_udp(oldest);
                    }
                    if expired {
                        return Ok(effects);
                    }
                    if !self.early.contains_key(&id) {
                        if self.pages.len() + self.early.len() >= self.page_credit
                            && let Some((&oldest, _)) = self.pages.first_key_value()
                        {
                            self.keep_udp_receipt(oldest)?;
                        }
                        if self.room() < PAGE_BYTES {
                            if self.room() >= RECEIPT_BYTES {
                                self.keep_udp_receipt(id)?.seal(&page)?;
                            } else {
                                effects.storage_dropped = true;
                            }
                            return Ok(effects);
                        }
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
        if kind == Kind::Udp {
            self.repair_early_udp(id, &mut effects)?;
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
            while let Some(&(at, id)) = self.deadlines.first()
                && at <= now
            {
                if self.early.contains_key(&id) {
                    return Err(Error::Timeout);
                }
                self.deadlines.pop_first();
                let sealed = self.pages.get_mut(&id).ok_or(Error::Protocol)?;
                sealed.requested = true;
                effects.control.push(Frame::new(
                    crate::Protocol::Folio,
                    "NEED",
                    vec![V::U(id), V::U(sealed.page.missing() as u64)],
                ));
            }
        } else {
            self.expire_udp(now);
        }
        Ok(effects)
    }
}

#[cfg(test)]
mod tests;
