//! At most eight prior profile revisions. No credentials are copied from the vault.
//! Contents remain private local files; listings expose only hashes and sizes.
use super::{MAX_CONFIG, import, read_bytes, store};
use crate::{Error, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
const LIMIT: usize = 8;
fn indirect(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
fn directory(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or(Error::Config("HISTORY_PATH"))?
        .to_string_lossy();
    let dir = path.with_file_name(format!("{name}.passgo-history"));
    if let Ok(meta) = std::fs::symlink_metadata(&dir)
        && (!meta.is_dir() || indirect(&meta))
    {
        return Err(Error::Config("HISTORY_PATH"));
    }
    Ok(dir)
}
fn entries(path: &Path) -> Result<Vec<(PathBuf, std::time::SystemTime)>> {
    let dir = directory(path)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)?.take(LIMIT + 2) {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // One fixed staging slot is recoverable after interruption while holding the profile owner lock.
        if name == ".pending" {
            let meta = entry.path().symlink_metadata()?;
            if !meta.is_file() || indirect(&meta) || meta.len() > MAX_CONFIG as u64 {
                return Err(Error::Config("HISTORY_CONTENT"));
            }
            continue;
        }
        let digest = name
            .strip_suffix(".toml")
            .ok_or(Error::Config("HISTORY_CONTENT"))?;
        let meta = entry.path().symlink_metadata()?;
        if !valid(digest) || !meta.is_file() || indirect(&meta) || meta.len() > MAX_CONFIG as u64 {
            return Err(Error::Config("HISTORY_CONTENT"));
        }
        entries.push((entry.path(), meta.modified()?));
    }
    if entries.len() > LIMIT {
        return Err(Error::Config("HISTORY_LIMIT"));
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(entries)
}
fn valid(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(super) fn record(path: &Path) -> Result<()> {
    let data = read_bytes(path)?;
    let id = hex::encode(Sha256::digest(&data));
    let dir = directory(path)?;
    if !dir.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir(&dir)?;
    }
    let existing = entries(path)?;
    let target = dir.join(format!("{id}.toml"));
    if target.exists() {
        if read_bytes(&target)? != data {
            return Err(Error::Config("HISTORY_CONTENT"));
        }
        return Ok(());
    }
    // Reserve a slot before adding the new revision; bounded even after interrupted writes.
    for (old, _) in existing.iter().skip(LIMIT - 1) {
        std::fs::remove_file(old)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let staged = store::Staged(dir.join(".pending"));
    if staged.0.exists() {
        // entries() validated its type and size, and the caller holds the owner lock.
        std::fs::remove_file(&staged.0)?;
    }
    let mut file = options.open(&staged.0)?;
    file.write_all(&data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&staged.0, target)?;
    #[cfg(unix)]
    std::fs::File::open(&dir)?.sync_all()?;
    Ok(())
}
pub fn list(path: &Path) -> Result<Value> {
    let values=entries(path)?.into_iter().map(|(p,_)|Ok(json!({"revision":p.file_stem().unwrap_or_default().to_string_lossy(),"bytes":p.metadata()?.len()}))).collect::<Result<Vec<_>>>()?;
    Ok(json!(values))
}
pub fn restore(path: &Path, id: &str, expected: Option<&str>) -> Result<Value> {
    restore_for(path, id, expected, None)
}

pub(super) fn restore_for(
    path: &Path,
    id: &str,
    expected: Option<&str>,
    owner: Option<&store::Store>,
) -> Result<Value> {
    if !valid(id) {
        return Err(Error::Config("HISTORY_REVISION"));
    }
    let _owner = expected
        .map(|_| store::Store::owner_for(path, owner))
        .transpose()?;
    let target = directory(path)?.join(format!("{id}.toml"));
    if !entries(path)?.iter().any(|(p, _)| p == &target) {
        return Err(Error::Config("HISTORY_REVISION"));
    }
    let bytes = read_bytes(&target)?;
    if hex::encode(Sha256::digest(&bytes)) != id {
        return Err(Error::Config("HISTORY_CONTENT"));
    }
    let mut preview = import::preview(path, &bytes)?;
    if let Some(expected) = expected {
        if preview["valid"] != true {
            return Err(Error::Config("PROFILE_DEPENDENCIES_MISSING"));
        }
        if preview["revision"].as_str() != Some(expected) {
            return Err(Error::Config("PROFILE_CONFLICT"));
        }
        let reviewed: [u8; 32] = hex::decode(expected)
            .ok()
            .and_then(|v| v.try_into().ok())
            .ok_or(Error::Config("PROFILE_CONFLICT"))?;
        store::replace(path, &bytes, Some(reviewed))?;
        preview["revision"] = json!(id);
    }
    Ok(preview)
}
