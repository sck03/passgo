//! Bounded, regular-file-only manifests and durable local replacements.
use crate::Result;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path},
};

pub const MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_FILES: usize = 2048;
pub fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > max {
        return Err("non-regular or oversized file".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err("file grew beyond limit".into());
    }
    Ok(bytes)
}
pub fn text(path: &Path, max: u64) -> Result<String> {
    Ok(String::from_utf8(read(path, max)?)?)
}
pub fn hex_id(value: &str) -> bool {
    matches!(value.len(), 32 | 40)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn pointer(path: &Path) -> Result<Option<String>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let value = text(path, 80)?.trim().to_string();
    if !hex_id(&value) {
        return Err("invalid managed revision".into());
    }
    Ok(Some(value))
}
pub fn mode(path: &Path, mode: u32) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}
pub fn atomic(path: &Path, data: &[u8], permissions: u32) -> Result<()> {
    if path.is_symlink() {
        return Err("symlink destination refused".into());
    }
    let parent = path.parent().ok_or("parent required")?;
    let temporary = parent.join(format!(
        ".pending-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(data)?;
        // Creation modes are filtered by the caller's umask (the bootstrap
        // deliberately uses 077). Publish the exact reviewed permissions only
        // after the private temporary file has been written.
        file.set_permissions(fs::Permissions::from_mode(permissions))?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let _ = fs::remove_file(temporary);
    result
}
fn visit(
    root: &Path,
    here: &Path,
    output: &mut BTreeMap<String, String>,
    total: &mut u64,
    depth: u8,
) -> Result<()> {
    if depth > 12 || here.is_symlink() {
        return Err("package nesting/symlink limit".into());
    }
    for entry in fs::read_dir(here)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            visit(root, &path, output, total, depth + 1)?;
        } else if kind.is_file() {
            let name = path
                .strip_prefix(root)?
                .to_str()
                .ok_or("non UTF-8 package name")?
                .to_string();
            if name == "SHA256SUMS" {
                continue;
            }
            valid_name(&name)?;
            if output.len() >= MAX_FILES {
                return Err("too many package files".into());
            }
            let data = read(&path, MAX_BYTES.saturating_sub(*total))?;
            *total += data.len() as u64;
            output.insert(name, hex::encode(Sha256::digest(data)));
        } else {
            return Err("non-regular package entry".into());
        }
    }
    Ok(())
}
fn valid_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('/')
        || name.contains("//")
        || name.ends_with('/')
        || name.split('/').any(|p| matches!(p, "." | ".."))
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/+-".contains(&b))
        || Path::new(name)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("unsafe package name".into());
    }
    Ok(())
}
pub fn inventory(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries, &mut 0, 0)?;
    Ok(entries)
}
pub fn verify(root: &Path) -> Result<BTreeMap<String, String>> {
    let mut expected = BTreeMap::new();
    for line in text(&root.join("SHA256SUMS"), 512 * 1024)?.lines() {
        let (hash, name) = line.split_once("  ").ok_or("invalid checksum entry")?;
        valid_name(name)?;
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || name == "SHA256SUMS"
            || expected.len() >= MAX_FILES
            || expected
                .insert(name.to_string(), hash.to_string())
                .is_some()
        {
            return Err("invalid/duplicate checksum entry".into());
        }
    }
    if expected.is_empty() || expected != inventory(root)? {
        return Err("package file inventory or checksum mismatch".into());
    }
    Ok(expected)
}
pub fn manifest(root: &Path) -> Result<()> {
    let value: String = inventory(root)?
        .iter()
        .map(|(name, hash)| format!("{hash}  {name}\n"))
        .collect();
    atomic(&root.join("SHA256SUMS"), value.as_bytes(), 0o600)
}
pub fn copy(source: &Path, destination: &Path) -> Result<()> {
    let entries = verify(source)?;
    fs::create_dir(destination)?;
    mode(destination, 0o700)?;
    for name in entries
        .keys()
        .map(String::as_str)
        .chain(std::iter::once("SHA256SUMS"))
    {
        let to = destination.join(name);
        fs::create_dir_all(to.parent().ok_or("parent required")?)?;
        atomic(&to, &read(&source.join(name), MAX_BYTES)?, 0o600)?;
    }
    verify(destination)?;
    Ok(())
}
pub fn remove_verified(root: &Path) -> Result<()> {
    let entries = verify(root)?;
    for name in entries.keys() {
        fs::remove_file(root.join(name))?;
    }
    fs::remove_file(root.join("SHA256SUMS"))?;
    fn empty(path: &Path) -> Result<()> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                return Err("directory changed during cleanup".into());
            }
            empty(&entry.path())?;
        }
        fs::remove_dir(path)?;
        Ok(())
    }
    empty(root)
}
