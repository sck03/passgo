//! A chronological, byte-bounded view. Apply source and severity filters first.
use super::*;
use std::{
    cmp::Reverse,
    collections::VecDeque,
    io::{Seek, SeekFrom},
};

// Order even simultaneous records deterministically across reads and rotation.
// The cursor names an existing record, never a path supplied by the caller.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
struct Position(Reverse<u64>, u128, usize);
struct Row {
    position: Position,
    digest: [u8; 16],
    text: String,
}
fn fingerprint(line: &[u8]) -> [u8; 16] {
    use aws_lc_rs::digest::{SHA256, digest};
    let mut value = [0; 16];
    value.copy_from_slice(&digest(&SHA256, line).as_ref()[..16]);
    value
}

#[derive(Default)]
pub(super) struct Tail {
    rows: VecDeque<Row>,
    bytes: usize,
    omitted: Option<Position>,
    start: Option<Position>,
    before: Option<Position>,
}

impl Tail {
    pub(super) fn full(&self) -> bool {
        self.omitted.is_some()
    }
    pub(super) fn too_old(&self, age: u64) -> bool {
        self.full()
            && self
                .rows
                .front()
                .is_some_and(|row| Reverse(age) < row.position.0)
    }
    pub(super) fn seek(
        &mut self,
        cursor: &str,
        segments: &[Segment],
        now: &Stamp,
    ) -> io::Result<()> {
        if cursor.len() != 72 || !cursor.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let id = u128::from_str_radix(&cursor[..32], 16).map_err(|_| invalid())?;
        let offset = usize::from_str_radix(&cursor[32..40], 16).map_err(|_| invalid())?;
        let segment = segments
            .iter()
            .find(|s| s.id().is_ok_and(|key| key == id))
            .ok_or_else(invalid)?;
        if offset >= segment.bytes {
            return Err(invalid());
        }
        let mut file = reader(&segment.path)?;
        file.seek(SeekFrom::Start(offset as u64))?;
        let mut buf = Vec::new();
        file.take(2049).read_to_end(&mut buf)?;
        let line = buf.split(|b| *b == b'\n').next().ok_or_else(invalid)?;
        if hex::encode(fingerprint(line)) != cursor[40..] {
            return Err(invalid());
        }
        let age = parse(line)
            .and_then(|r| r.age(now))
            .filter(|a| *a < RETENTION_MS)
            .ok_or_else(invalid)?;
        self.before = Some(Position(Reverse(age), id, offset));
        Ok(())
    }

    pub(super) fn scan(&mut self, bytes: &[u8], segment: u128, now: &Stamp, filter: &Filter) {
        let mut end = bytes.len();
        for line in bytes.rsplit(|b| *b == b'\n') {
            let offset = end - line.len();
            end = offset.saturating_sub(1);
            let Some(record) = parse(line) else { continue };
            let Some(age) = record.age(now).filter(|a| *a < RETENTION_MS) else {
                continue;
            };
            let position = Position(Reverse(age), segment, offset);
            if let Some(pid) = filter.pid {
                if record.pid != pid || record.boot != now.boot.as_ref() {
                    continue;
                }
                if record.message == "STARTUP_STAGE stage=process" {
                    self.start = self.start.max(Some(position));
                }
                if self.start.is_some_and(|start| position < start) {
                    continue;
                }
            }
            if !filter.level.accepts(&record.level)
                || self.before.is_some_and(|before| position >= before)
                || self.full() && self.rows.front().is_some_and(|old| position < old.position)
            {
                continue;
            }
            let timestamp = record
                .utc
                .and_then(|t| time::OffsetDateTime::from_unix_timestamp(t as i64).ok())
                .and_then(|t| {
                    t.format(&time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .unwrap_or_else(|| "时间未知".into());
            let level = match record.level.as_str() {
                "warning" => "warn",
                "error" => "err",
                _ => "info",
            };
            let row = format!(
                "{timestamp} user.{level} passgo-core[{}]: {}\n",
                record.pid, record.message
            );
            self.bytes += row.len();
            let index = self.rows.partition_point(|r| r.position < position);
            self.rows.insert(
                index,
                Row {
                    position,
                    text: row,
                    digest: fingerprint(line),
                },
            );
            while self.rows.len() > 120 || self.bytes > 24576 {
                if let Some(row) = self.rows.pop_front() {
                    self.omitted = self.omitted.max(Some(row.position));
                    self.bytes -= row.text.len();
                }
            }
        }
    }

    pub(super) fn finish(self, status: Status, capacity: usize, total: usize) -> serde_json::Value {
        let mut rows = self
            .rows
            .into_iter()
            .filter(|row| self.start.is_none_or(|s| row.position >= s))
            .peekable();
        let more = self
            .omitted
            .is_some_and(|p| self.start.is_none_or(|s| p >= s));
        let next = rows.peek().filter(|_| more).map(|row| {
            let Position(_, id, offset) = row.position;
            format!("{id:032x}{offset:08x}{}", hex::encode(row.digest))
        });
        let text: String = rows.map(|row| row.text).collect();
        serde_json::json!({
            "ok":true, "text":text, "truncated": next.is_some(), "next_before":next,
            "start_confirmed": self.start.is_some(), "retention_hours":24,
            "capacity_bytes":capacity, "used_bytes":total,
            "expired":status.expired, "evicted":status.evicted,
            "invalid":status.invalid, "dropped":status.dropped,
            "write_failed":status.write_failed, "cleanup_failed":status.cleanup_failed,
            "last_cleanup":status.last_cleanup,
            "last_cleanup_error":status.last_cleanup_error,
        })
    }
}
