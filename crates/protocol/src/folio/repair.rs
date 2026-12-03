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
const MAX_PAGES: usize = 8;
struct Early {
    symbols: BTreeMap<usize, (u64, Bytes)>,
    parity: Option<Bytes>,
}
struct Sealed {
    page: Page,
    parity: Option<Bytes>,
    at: Instant,
    requested: bool,
}
pub struct Repairs {
    kind: Kind,
    max: usize,
    next_seal: u64,
    floor: u64,
    next_base: u64,
    early: BTreeMap<u64, Early>,
    pages: BTreeMap<u64, Sealed>,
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
    pub fn pending(&self) -> bool {
        !self.pages.is_empty()
    }
    pub fn deadline(&self) -> Option<Instant> {
        let delay = Duration::from_millis(if self.kind == Kind::Tcp { 15 } else { 100 });
        self.pages
            .values()
            .filter(|page| self.kind == Kind::Udp || !page.requested && page.page.missing() != 0)
            .map(|page| page.at + delay)
            .min()
    }
    pub fn expected_end(&self) -> u64 {
        self.next_base
    }
    pub fn new(kind: Kind, max: usize) -> Self {
        Self {
            kind,
            max,
            next_seal: 0,
            floor: 0,
            next_base: 0,
            early: BTreeMap::new(),
            pages: BTreeMap::new(),
        }
    }
    pub fn plain(&mut self, end: u64) -> Result<()> {
        if !self.pages.is_empty() || end < self.next_base {
            return Err(Error::Offset);
        }
        self.next_base = end;
        Ok(())
    }
    pub fn input(&mut self, f: &Frame, native: bool, now: Instant) -> Result<Effects> {
        let mut effects = Effects::new();
        let id = f.uint(0)?;
        // Validate reliable sequence numbers before moving the retirement floor.
        // A forged far-future SEAL must not loop through an attacker-chosen range.
        if f.op == "SEAL" && (native || id != self.next_seal) {
            return Err(Error::Protocol);
        }
        if id < self.floor {
            return Ok(effects);
        }
        if id >= self.floor + MAX_PAGES as u64 {
            if self.kind == Kind::Tcp {
                return Err(Error::Limit);
            }
            if native {
                return Ok(effects);
            }
            if f.op != "SEAL" {
                return Err(Error::Protocol);
            }
            self.floor = id - MAX_PAGES as u64 + 1;
            self.pages.retain(|id, _| *id >= self.floor);
            self.early.retain(|id, _| *id >= self.floor);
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
                if let Some(sealed) = self.pages.get_mut(&id) {
                    let expected = if self.kind == Kind::Tcp {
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
                } else {
                    let e = self.early.entry(id).or_insert_with(|| Early {
                        symbols: BTreeMap::new(),
                        parity: None,
                    });
                    if let Some((old_offset, old)) = e.symbols.get(&i) {
                        if *old_offset != offset || old != &b {
                            return Err(Error::Protocol);
                        }
                    } else {
                        e.symbols.insert(i, (offset, b.clone()));
                    }
                }
                if self.kind == Kind::Udp {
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
                if let Some(sealed) = self.pages.get_mut(&id) {
                    sealed.parity = Some(b);
                } else {
                    self.early
                        .entry(id)
                        .or_insert_with(|| Early {
                            symbols: BTreeMap::new(),
                            parity: None,
                        })
                        .parity = Some(b);
                }
            }
            "SEAL" => {
                if native || id != self.next_seal || f.text(3)? != self.kind.text() {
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
                let mut page = Page::new(base, lengths, self.max)?;
                self.next_base = checked_add(
                    base,
                    if self.kind == Kind::Tcp {
                        page.lengths.iter().sum()
                    } else {
                        page.lengths.len()
                    },
                )?;
                self.next_seal = checked_add(self.next_seal, 1)?;
                let mut parity = None;
                if let Some(early) = self.early.remove(&id) {
                    for (i, (offset, b)) in early.symbols {
                        if i >= page.lengths.len() {
                            return Err(Error::Protocol);
                        }
                        let expected = if self.kind == Kind::Tcp {
                            checked_add(base, page.lengths[..i].iter().sum())?
                        } else {
                            base + i as u64
                        };
                        if offset != expected {
                            return Err(Error::Offset);
                        }
                        page.insert(i, b)?;
                        if self.kind == Kind::Udp {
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
                        at: now,
                        requested: false,
                    },
                );
            }
            "FILL" => {
                if native || self.kind != Kind::Tcp {
                    return Err(Error::Protocol);
                }
                let i = usize::try_from(f.uint(1)?).map_err(|_| Error::TooLarge)?;
                let b = f.data(2)?;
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
            sealed.parity = None;
            if self.kind == Kind::Udp
                && let Some(b) = sealed.page.take_new(i)
            {
                effects.data.push((sealed.page.base + i as u64, b));
            }
        }
        self.drain(&mut effects)?;
        Ok(effects)
    }
    fn drain(&mut self, effects: &mut Effects) -> Result<()> {
        while let Some(sealed) = self.pages.get(&self.floor) {
            if sealed.page.missing() != 0 {
                break;
            }
            let id = self.floor;
            let sealed = self.pages.remove(&id).ok_or(Error::Protocol)?;
            if self.kind == Kind::Tcp {
                effects.data.push((sealed.page.base, sealed.page.joined()?))
            }
            effects
                .control
                .push(Frame::new(crate::Protocol::Folio, "DONE", vec![V::U(id)]));
            self.floor += 1;
        }
        Ok(())
    }
    pub fn tick(&mut self, now: Instant) -> Result<Effects> {
        let mut effects = Effects::new();
        if self.kind == Kind::Tcp {
            for (id, sealed) in &mut self.pages {
                if !sealed.requested
                    && sealed.page.missing() != 0
                    && now.duration_since(sealed.at) >= Duration::from_millis(15)
                {
                    sealed.requested = true;
                    effects.control.push(Frame::new(
                        crate::Protocol::Folio,
                        "NEED",
                        vec![V::U(*id), V::U(sealed.page.missing() as u64)],
                    ));
                }
            }
        } else {
            while self
                .pages
                .get(&self.floor)
                .is_some_and(|p| now.duration_since(p.at) >= Duration::from_millis(100))
            {
                self.pages.remove(&self.floor);
                self.early.remove(&self.floor);
                self.floor += 1;
            }
            self.drain(&mut effects)?;
        }
        Ok(effects)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{Protocol, folio::parity};
    fn frame(op: &str, fields: Vec<V>) -> Frame {
        Frame::new(Protocol::Folio, op, fields)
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
            assert_eq!(repairs.floor, 0);
            assert_eq!(repairs.next_seal, 0);
            repairs.input(&seal(kind), false, Instant::now()).unwrap();
            assert!(repairs.pending());
        }
    }
}
