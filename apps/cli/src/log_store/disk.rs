use super::*;
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
struct Guard(File);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
struct Segment {
    path: PathBuf,
    bytes: usize,
    age: u64,
    newest_age: u64,
}
pub(super) struct Store {
    root: PathBuf,
    role: Role,
    current: Option<PathBuf>,
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid owned log store")
}
fn regular(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || m.file_type().is_symlink() {
        Err(invalid())
    } else {
        Ok(())
    }
}
fn open(path: &Path, append: bool, new: bool) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(!append).write(true).append(append).create_new(new);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    o.open(path)
}
fn read(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    regular(path)?;
    let mut bytes = Vec::new();
    let mut o = OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    o.open(path)?.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        Err(invalid())
    } else {
        Ok(bytes)
    }
}
impl Store {
    pub(super) fn new(root: PathBuf, role: Role) -> Self {
        Self {
            root,
            role,
            current: None,
        }
    }
    fn guard(&self, create: bool) -> io::Result<Option<Guard>> {
        if !self.root.exists() {
            if !create {
                return Ok(None);
            }
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&self.root)?;
        }
        let m = fs::symlink_metadata(&self.root)?;
        if !m.is_dir() || m.file_type().is_symlink() {
            return Err(invalid());
        }
        let lock = self.root.join(".lock");
        let file = if lock.exists() {
            regular(&lock)?;
            open(&lock, false, false)?
        } else {
            match open(&lock, false, true) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    regular(&lock)?;
                    open(&lock, false, false)?
                }
                Err(e) => return Err(e),
            }
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "log maintenance busy",
                    ));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        let guard = Guard(file);
        let owner = self.root.join(".owner");
        let magic = format!("PASSGO_LOGS_1 {}\n", self.role.name());
        if !owner.exists() {
            if !create
                || fs::read_dir(&self.root)?
                    .any(|entry| entry.map_or(true, |e| e.file_name() != ".lock"))
            {
                return Err(invalid());
            }
            open(&owner, false, true)?.write_all(magic.as_bytes())?;
        }
        if read(&owner, 64)? != magic.as_bytes() {
            return Err(invalid());
        }
        Ok(Some(guard))
    }
    fn segments(&self, now: &Stamp) -> io::Result<Vec<Segment>> {
        let mut result = Vec::new();
        let max = self.role.capacity() / SEGMENT_BYTES + 4;
        for entry in fs::read_dir(&self.root)?.take(max + 4) {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(invalid)?;
            if matches!(name, ".owner" | ".lock" | ".status") {
                continue;
            }
            let stem = name
                .strip_prefix("seg-")
                .and_then(|n| n.strip_suffix(".jsonl"));
            if !stem.is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
                return Err(invalid());
            }
            let path = entry.path();
            regular(&path)?;
            let bytes = entry.metadata()?.len() as usize;
            if bytes > SEGMENT_BYTES || result.len() >= max {
                return Err(invalid());
            }
            let mut data = Vec::new();
            let mut reader = OpenOptions::new();
            reader.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                reader.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
            }
            let mut file = reader.open(&path)?;
            (&mut file).take(2048).read_to_end(&mut data)?;
            let age = data
                .split(|b| *b == b'\n')
                .find(|b| !b.is_empty())
                .and_then(parse)
                .and_then(|r| r.age(now))
                .unwrap_or(u64::MAX);
            use std::io::{Seek, SeekFrom};
            file.seek(SeekFrom::End(-(bytes.min(4096) as i64)))?;
            data.clear();
            file.take(4096).read_to_end(&mut data)?;
            let newest_age = data
                .split(|b| *b == b'\n')
                .rev()
                .find(|b| !b.is_empty())
                .and_then(parse)
                .and_then(|r| r.age(now))
                .unwrap_or(0);
            result.push(Segment {
                path,
                bytes,
                age,
                newest_age,
            });
        }
        result.sort_by(|a, b| b.age.cmp(&a.age).then_with(|| a.path.cmp(&b.path)));
        Ok(result)
    }
    fn status(&self) -> io::Result<Status> {
        let path = self.root.join(".status");
        if !path.exists() {
            return Ok(Status::default());
        }
        serde_json::from_slice(&read(&path, 4096)?).map_err(|_| invalid())
    }
    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let temp = self
            .root
            .join(format!("seg-{:032x}.jsonl", rand::random::<u128>()));
        let result = (|| {
            let mut f = open(&temp, false, true)?;
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
    fn save_status(&self, status: &Status) -> io::Result<()> {
        let bytes = serde_json::to_vec(status).map_err(|_| invalid())?;
        self.replace(&self.root.join(".status"), &bytes)
    }
    pub(super) fn prune(&mut self, now: &Stamp, counters: Option<(u64, u64)>) -> io::Result<()> {
        let Some(_guard) = self.guard(false)? else {
            return Ok(());
        };
        let mut status = self.status()?;
        for segment in self.segments(now)? {
            let bytes = read(&segment.path, SEGMENT_BYTES)?;
            let mut retained = Vec::with_capacity(bytes.len());
            for line in bytes.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                match parse(line) {
                    Some(record) if record.age(now).is_some_and(|age| age < RETENTION_MS) => {
                        retained.extend_from_slice(line);
                        retained.push(b'\n');
                    }
                    Some(_) => status.expired = status.expired.saturating_add(1),
                    None => status.invalid = status.invalid.saturating_add(1),
                }
            }
            if retained.len() != bytes.len() {
                if retained.is_empty() {
                    fs::remove_file(&segment.path)?;
                    if self.current.as_ref() == Some(&segment.path) {
                        self.current = None;
                    }
                } else {
                    self.replace(&segment.path, &retained)?;
                }
            }
        }
        status.last_cleanup = now.utc;
        if let Some((dropped, failed)) = counters {
            status.dropped = status.dropped.max(dropped);
            status.write_failed = status.write_failed.max(failed);
        }
        self.save_status(&status)
    }
    pub(super) fn append(
        &mut self,
        records: &[Record],
        now: &Stamp,
        counters: (u64, u64),
    ) -> io::Result<()> {
        let Some(_guard) = self.guard(true)? else {
            return Err(invalid());
        };
        let mut encoded = Vec::new();
        for record in records.iter().take(32) {
            if !record.valid() {
                continue;
            }
            serde_json::to_writer(&mut encoded, record).map_err(|_| invalid())?;
            encoded.push(b'\n');
        }
        if encoded.len() > SEGMENT_BYTES {
            return Err(invalid());
        }
        let mut segments = self.segments(now)?;
        let mut total: usize = segments.iter().map(|s| s.bytes).sum();
        let capacity = self.role.capacity() - SEGMENT_BYTES - 8192;
        let mut status = self.status()?;
        for old in &segments {
            if total + encoded.len() <= capacity {
                break;
            }
            fs::remove_file(&old.path)?;
            total -= old.bytes;
            status.evicted = status.evicted.saturating_add(1);
            if self.current.as_ref() == Some(&old.path) {
                self.current = None;
            }
        }
        segments.retain(|s| s.path.exists());
        let current_size = self
            .current
            .as_ref()
            .and_then(|p| segments.iter().find(|s| &s.path == p))
            .map_or(SEGMENT_BYTES, |s| s.bytes);
        if current_size + encoded.len() > SEGMENT_BYTES {
            let path = self
                .root
                .join(format!("seg-{:032x}.jsonl", rand::random::<u128>()));
            open(&path, false, true)?;
            self.current = Some(path);
        }
        let path = self.current.as_ref().ok_or_else(invalid)?;
        regular(path)?;
        open(path, true, false)?.write_all(&encoded)?;
        status.dropped = status.dropped.max(counters.0);
        status.write_failed = status.write_failed.max(counters.1);
        self.save_status(&status)
    }
    pub(super) fn read(&self, now: &Stamp) -> io::Result<serde_json::Value> {
        let Some(_guard) = self.guard(false)? else {
            return Ok(
                serde_json::json!({"ok":true,"text":"","retention_hours":24,"capacity_bytes":self.role.capacity(),"used_bytes":0}),
            );
        };
        let mut segments = self.segments(now)?;
        let total: usize = segments.iter().map(|s| s.bytes).sum();
        let mut rows: VecDeque<(u64, String)> = VecDeque::new();
        let mut text_bytes = 0;
        let mut full = false;
        segments.sort_by_key(|segment| segment.newest_age);
        for segment in &segments {
            if full
                && rows
                    .front()
                    .is_some_and(|(age, _)| *age <= segment.newest_age)
            {
                break;
            }
            for line in read(&segment.path, SEGMENT_BYTES)?
                .split(|b| *b == b'\n')
                .rev()
            {
                let Some(record) =
                    parse(line).filter(|r| r.age(now).is_some_and(|a| a < RETENTION_MS))
                else {
                    continue;
                };
                let age = record.age(now).unwrap_or(u64::MAX);
                if full && rows.front().is_some_and(|(oldest, _)| age >= *oldest) {
                    break;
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
                text_bytes += row.len();
                let position = rows
                    .iter()
                    .position(|(a, _)| *a <= age)
                    .unwrap_or(rows.len());
                rows.insert(position, (age, row));
                while rows.len() > 120 || text_bytes > 24576 {
                    full = true;
                    if let Some((_, row)) = rows.pop_front() {
                        text_bytes -= row.len();
                    }
                }
            }
        }
        let text: String = rows.into_iter().map(|(_, row)| row).collect();
        let status = self.status()?;
        Ok(
            serde_json::json!({"ok":true,"text":text,"retention_hours":24,"capacity_bytes":self.role.capacity(),"used_bytes":total,"expired":status.expired,"evicted":status.evicted,"invalid":status.invalid,"dropped":status.dropped,"write_failed":status.write_failed,"last_cleanup":status.last_cleanup}),
        )
    }
}
fn parse(line: &[u8]) -> Option<Record> {
    if line.len() > 2048 {
        return None;
    }
    serde_json::from_slice::<Record>(line)
        .ok()
        .filter(Record::valid)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn stamp(ms: u64) -> Stamp {
        Stamp {
            utc: Some(2000000000 + ms / 1000),
            boot: Arc::from("test-boot"),
            uptime_ms: ms,
        }
    }
    #[test]
    fn contended_writer_waits_for_a_short_read_instead_of_losing_the_batch() {
        let directory = crate::scratch::Scratch::new();
        let root = directory.path().join("client");
        let store = Store::new(root.clone(), Role::Client);
        let guard = store.guard(true).expect("initial lock");
        let writer = std::thread::spawn(move || {
            Store::new(root, Role::Client).append(
                &[Record::new(
                    stamp(0),
                    "error",
                    "STARTUP_FAILED reason=test".into(),
                )],
                &stamp(0),
                (0, 0),
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(30));
        drop(guard);
        writer.join().expect("writer thread").expect("retry lock");
        assert!(
            store.read(&stamp(0)).expect("read")["text"]
                .as_str()
                .expect("text")
                .contains("STARTUP_FAILED")
        );
    }
    #[test]
    fn recent_tail_merges_interleaved_writers_in_chronological_order() {
        let directory = crate::scratch::Scratch::new();
        let root = directory.path().join("client");
        let mut writers = [
            Store::new(root.clone(), Role::Client),
            Store::new(root, Role::Client),
        ];
        for i in 0..200 {
            writers[i % 2]
                .append(
                    &[Record::new(
                        stamp(i as u64),
                        "info",
                        format!("EVENT_{i:03}"),
                    )],
                    &stamp(i as u64),
                    (0, 0),
                )
                .expect("append");
        }
        let result = writers[0].read(&stamp(200)).expect("read");
        let rows = result["text"]
            .as_str()
            .expect("text")
            .lines()
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 120);
        for (i, row) in rows.iter().enumerate() {
            assert!(row.ends_with(&format!("EVENT_{:03}", i + 80)), "{row}");
        }
    }
    #[test]
    fn expiry_is_per_record_and_clock_rollback_does_not_extend_retention() {
        let directory = crate::scratch::Scratch::new();
        let root = directory.path().join("client");
        let mut store = Store::new(root.clone(), Role::Client);
        store
            .append(
                &[
                    Record::new(stamp(0), "error", "OPEN_DIAL trace=test".into()),
                    Record::new(stamp(1000), "info", "NEW".into()),
                ],
                &stamp(1000),
                (0, 0),
            )
            .expect("write");
        let mut now = stamp(RETENTION_MS);
        now.utc = Some(100);
        assert!(
            !store.read(&now).expect("read")["text"]
                .as_str()
                .expect("text")
                .contains("OPEN_DIAL")
        );
        store.prune(&now, None).expect("prune");
        assert_eq!(store.status().expect("status").expired, 1);
        assert!(
            store.read(&now).expect("read")["text"]
                .as_str()
                .expect("text")
                .contains("NEW")
        );
        store
            .prune(&stamp(RETENTION_MS + 1000), None)
            .expect("all expire");
        assert_eq!(store.segments(&now).expect("segments").len(), 0);
    }
    #[test]
    fn capacity_and_responses_remain_bounded_and_foreign_directories_are_rejected() {
        let directory = crate::scratch::Scratch::new();
        let mut store = Store::new(directory.path().join("client"), Role::Client);
        let record = Record::new(stamp(0), "error", "x".repeat(1000));
        for _ in 0..150 {
            store
                .append(&vec![record.clone(); 32], &stamp(0), (3, 1))
                .expect("append");
        }
        let data = store.read(&stamp(0)).expect("bounded read");
        assert!(data["used_bytes"].as_u64().expect("bytes") < Role::Client.capacity() as u64);
        assert!(data["evicted"].as_u64().expect("eviction") > 0);
        assert!(serde_json::to_vec(&data).expect("JSON").len() < 65536);
        let foreign = directory.path().join("foreign");
        fs::create_dir(&foreign).expect("foreign");
        fs::write(foreign.join("important"), b"keep").expect("write");
        assert!(
            Store::new(foreign.clone(), Role::Client)
                .append(&[record], &stamp(0), (0, 0))
                .is_err()
        );
        assert_eq!(
            fs::read(foreign.join("important")).expect("retained"),
            b"keep"
        );
    }
}
