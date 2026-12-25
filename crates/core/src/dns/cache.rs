//! Optional positive-answer cache. Query bytes and configuration/network scope
//! isolate resolver options; failures, truncated replies and EDNS are never cached.
use bytes::Bytes;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Hash, PartialEq, Eq)]
pub(crate) struct Key {
    pub generation: u64,
    pub network: u64,
    pub query: Vec<u8>,
}
struct Entry {
    bytes: Bytes,
    inserted: Instant,
    expires: Instant,
    ttl: Vec<(usize, u32)>,
    cost: usize,
}
#[derive(Default)]
pub(crate) struct Cache {
    entries: HashMap<Key, Entry>,
    // Replacing the cache invalidates pending inserts, even if the configuration
    // and network generations do not change. A lookup holds only this token.
    pub(super) epoch: Arc<()>,
}
impl Cache {
    pub fn get(&mut self, key: &Key, now: Instant) -> Option<Vec<u8>> {
        self.entries.retain(|_, e| e.expires > now);
        let e = self.entries.get(key)?;
        let age = now
            .saturating_duration_since(e.inserted)
            .as_secs()
            .min(u32::MAX as u64) as u32;
        let mut bytes = e.bytes.to_vec();
        for &(at, ttl) in &e.ttl {
            bytes[at..at + 4].copy_from_slice(&ttl.saturating_sub(age).to_be_bytes());
        }
        Some(bytes)
    }
    pub fn insert(&mut self, key: Key, bytes: Bytes, capacity: usize, now: Instant) {
        let Some(ttl) = positive_ttls(&bytes) else {
            return;
        };
        let seconds = ttl.iter().map(|(_, n)| *n).min().unwrap_or(0).min(300);
        if seconds == 0 || capacity == 0 {
            return;
        }
        self.entries.retain(|_, e| e.expires > now);
        let cost = key.query.len()
            + bytes.len()
            + ttl.capacity() * std::mem::size_of::<(usize, u32)>()
            + 256;
        let mut used: usize = self.entries.values().map(|e| e.cost).sum();
        while self.entries.len() >= capacity.min(512) || used + cost > 1024 * 1024 {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.inserted)
                .map(|(k, _)| Key {
                    generation: k.generation,
                    network: k.network,
                    query: k.query.clone(),
                })
            else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest) {
                used = used.saturating_sub(old.cost);
            }
        }
        self.entries.insert(
            key,
            Entry {
                bytes,
                inserted: now,
                expires: now + Duration::from_secs(seconds as u64),
                ttl,
                cost,
            },
        );
    }
}
fn name(bytes: &[u8], at: &mut usize) -> Option<()> {
    let mut size = 0;
    loop {
        let n = *bytes.get(*at)? as usize;
        *at += 1;
        if n == 0 {
            return Some(());
        }
        if n & 0xc0 == 0xc0 {
            let low = *bytes.get(*at)? as usize;
            let target = ((n & 63) << 8) | low;
            if target < 12 || target >= *at - 1 {
                return None;
            }
            *at += 1;
            return Some(());
        }
        if n > 63 {
            return None;
        }
        size += n + 1;
        if size > 254 {
            return None;
        }
        bytes.get(*at..*at + n)?;
        *at += n;
    }
}
fn positive_ttls(bytes: &[u8]) -> Option<Vec<(usize, u32)>> {
    if bytes.len() < 12
        || bytes.len() > 4096
        || bytes[2] & 0xfa != 0x80
        || bytes[3] & 0x0f != 0
        || bytes[4..6] != [0, 1]
    {
        return None;
    }
    let count = |at| u16::from_be_bytes([bytes[at], bytes[at + 1]]) as usize;
    let answers = count(6);
    let records = answers + count(8) + count(10);
    if answers == 0 || records > 128 {
        return None;
    }
    let mut at = 12;
    name(bytes, &mut at)?;
    at += 4;
    bytes.get(..at)?;
    let mut ttls = Vec::with_capacity(records);
    for _ in 0..records {
        name(bytes, &mut at)?;
        let fields = bytes.get(at..at + 10)?;
        let kind = u16::from_be_bytes([fields[0], fields[1]]);
        if !matches!(kind, 1 | 5 | 28) || fields[2..4] != [0, 1] {
            return None;
        }
        let ttl = u32::from_be_bytes(fields[4..8].try_into().ok()?);
        let size = u16::from_be_bytes([fields[8], fields[9]]) as usize;
        if kind == 1 && size != 4 || kind == 28 && size != 16 {
            return None;
        }
        ttls.push((at + 4, ttl));
        at += 10;
        bytes.get(at..at + size)?;
        at += size;
    }
    (at == bytes.len()).then_some(ttls)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn answer(ttl: u32) -> Bytes {
        let mut b = vec![
            0, 1, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0, 1, b'a', 0, 0, 1, 0, 1, 0xc0, 12, 0, 1, 0, 1,
        ];
        b.extend_from_slice(&ttl.to_be_bytes());
        b.extend_from_slice(&[0, 4, 1, 2, 3, 4]);
        b.into()
    }
    fn key(network: u64) -> Key {
        Key {
            generation: 1,
            network,
            query: vec![1],
        }
    }
    #[test]
    fn cache_ages_ttl_isolates_networks_and_rejects_bad_or_negative_responses() {
        let now = Instant::now();
        let mut c = Cache::default();
        c.insert(key(1), answer(10), 2, now);
        assert!(c.get(&key(2), now).is_none());
        let hit = c.get(&key(1), now + Duration::from_secs(3)).expect("cache");
        assert_eq!(&hit[25..29], &7u32.to_be_bytes());
        assert!(c.get(&key(1), now + Duration::from_secs(10)).is_none());
        for kind in 0..4 {
            let mut bytes = answer(10).to_vec();
            match kind {
                0 => bytes[3] = 0x83,
                1 => bytes[2] |= 2,
                2 => bytes.pop().map(|_| ()).unwrap_or(()),
                _ => bytes[7] = 0,
            };
            c.insert(key(1), bytes.into(), 2, now);
            assert!(c.entries.is_empty());
        }
        c.insert(key(1), answer(0), 2, now);
        assert!(c.entries.is_empty());
        for n in 0..10 {
            c.insert(key(n), answer(60), 2, now + Duration::from_secs(n));
        }
        assert_eq!(c.entries.len(), 2);
    }
}
