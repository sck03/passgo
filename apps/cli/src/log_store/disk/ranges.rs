//! Bind time bounds to the complete contents and the open file's identity.
//! A stale, damaged, mixed-clock or absent cache falls back to per-record age checks.
use super::*;
use aws_lc_rs::digest::{Context, SHA256};
use std::collections::BTreeMap;

#[cfg(windows)]
use passgo_socket::file_version;

#[cfg(unix)]
fn file_version(file: &File) -> Option<[u64; 6]> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().ok()?;
    if m.ino() == 0 || m.ctime_nsec() == 0 {
        return None;
    }
    Some([
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime() as u64,
        m.mtime_nsec() as u64,
        (m.ctime() as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(m.ctime_nsec() as u64),
    ])
}

#[cfg(not(any(unix, windows)))]
fn file_version(_: &File) -> Option<[u64; 6]> {
    None
}

#[derive(Serialize, Deserialize)]
struct Range {
    boot: String,
    uptime: [u64; 2],
    utc: Option<[u64; 2]>,
    digest: String,
    seal: String,
}

#[derive(Default)]
pub(super) struct Ranges(BTreeMap<String, Range>);

impl Range {
    fn seal(&self, key: &str, file: &File) -> Option<String> {
        let mut hash = Context::new(&SHA256);
        hash.update(key.as_bytes());
        hash.update(self.digest.as_bytes());
        for value in file_version(file)? {
            hash.update(&value.to_le_bytes());
        }
        Some(self.hash(hash.finish().as_ref()))
    }

    fn hash(&self, data: &[u8]) -> String {
        let mut hash = Context::new(&SHA256);
        hash.update(self.boot.as_bytes());
        for stamp in self
            .uptime
            .into_iter()
            .chain(self.utc.into_iter().flatten())
        {
            hash.update(&stamp.to_le_bytes());
        }
        hash.update(data);
        hex::encode(hash.finish().as_ref())
    }

    fn ages(&self, now: &Stamp) -> Option<[u64; 2]> {
        let (end, [min, max], scale) = if self.boot == now.boot.as_ref() {
            (now.uptime_ms, self.uptime, 1)
        } else {
            (now.utc?, self.utc?, 1000)
        };
        let oldest = end.checked_sub(min)?.checked_mul(scale)?;
        let newest = end.checked_sub(max)?.checked_mul(scale)?;
        (oldest < RETENTION_MS && oldest >= newest).then_some([oldest, newest])
    }
}

#[derive(Default)]
pub(super) struct Summary {
    range: Option<Range>,
    mixed: bool,
}
impl Summary {
    pub(super) fn add(&mut self, record: &Record) {
        let range = self.range.get_or_insert_with(|| Range {
            boot: record.boot.clone(),
            uptime: [record.uptime_ms; 2],
            utc: record.utc.map(|t| [t; 2]),
            digest: String::new(),
            seal: String::new(),
        });
        self.mixed |= range.boot != record.boot;
        range.uptime[0] = range.uptime[0].min(record.uptime_ms);
        range.uptime[1] = range.uptime[1].max(record.uptime_ms);
        range.utc = range
            .utc
            .zip(record.utc)
            .map(|([a, b], t)| [a.min(t), b.max(t)]);
    }
}

impl Ranges {
    pub(super) fn load(status: &Status, now: &Stamp) -> Self {
        if now.utc < status.last_cleanup {
            return Self::default();
        }
        Self(serde_json::from_str(&status.ranges).unwrap_or_default())
    }
    pub(super) fn save(mut self, segments: &[Segment], status: &mut Status) {
        let mut valid = BTreeMap::new();
        for segment in segments {
            if let Some((key, value)) = self.0.remove_entry(segment.key()) {
                valid.insert(key, value);
            }
        }
        status.ranges = serde_json::to_string(&valid)
            .ok()
            .filter(|s| s.len() <= STATUS_BYTES - 4096)
            .unwrap_or_default();
    }
    pub(super) fn update(&mut self, key: &str, summary: Summary, bytes: &[u8], file: &File) {
        if !summary.mixed
            && let Some(mut range) = summary.range
        {
            range.digest = range.hash(bytes);
            range.seal = range.seal(key, file).unwrap_or_default();
            self.0.insert(key.to_owned(), range);
        } else {
            self.0.remove(key);
        }
    }
    /// Changing the file, restoring only mtime, editing the index or copying
    /// it to another segment invalidates the fast path. If change metadata
    /// is unavailable, read the file and verify its complete content digest.
    pub(super) fn newest(&self, key: &str, file: &File, now: &Stamp) -> Option<u64> {
        let range = self.0.get(key)?;
        let [_, newest] = range.ages(now)?;
        (range.seal(key, file)? == range.seal).then_some(newest)
    }
    pub(super) fn verified_newest(&self, key: &str, bytes: &[u8], now: &Stamp) -> Option<u64> {
        let range = self.0.get(key)?;
        let [_, newest] = range.ages(now)?;
        (range.hash(bytes) == range.digest).then_some(newest)
    }
}
