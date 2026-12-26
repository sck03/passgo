//! Single-daemon configuration ownership and staged, synced replacement.
use super::{ClientConfig, read_bytes};
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(crate) struct Store {
    path: PathBuf,
    digest: Mutex<[u8; 32]>,
    _owner: File,
}
impl Store {
    pub fn open(path: &Path) -> Result<(Self, ClientConfig)> {
        let path = path.canonicalize()?;
        let owner = acquire_owner(&path)?;
        let bytes = read_bytes(&path)?;
        let config = ClientConfig::parse(&bytes, path.parent().unwrap_or(Path::new(".")))?;
        Ok((
            Self {
                path,
                digest: Mutex::new(Sha256::digest(bytes).into()),
                _owner: owner,
            },
            config,
        ))
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn revision(&self) -> String {
        hex::encode(*self.digest.lock().expect("configuration digest"))
    }
    #[cfg(any(feature = "client", test))]
    pub fn changed(&self) -> Result<bool> {
        let digest = *self.digest.lock().expect("configuration digest");
        let current: [u8; 32] = Sha256::digest(read_bytes(&self.path)?).into();
        // A concurrent save wins; the periodic watcher can retry next tick.
        Ok(current != digest && digest == *self.digest.lock().expect("configuration digest"))
    }
    pub fn save(&self, config: &ClientConfig, imported: Option<[u8; 32]>) -> Result<()> {
        let mut digest = self.digest.lock().expect("configuration digest");
        let expected = imported.unwrap_or(*digest);
        let text = crate::config::document::encode_for_path(&self.path, config)
            .map_err(|_| Error::Config("cannot encode configuration"))?;
        replace(&self.path, text.as_bytes(), Some(expected))?;
        *digest = Sha256::digest(text.as_bytes()).into();
        Ok(())
    }
}
pub(super) fn acquire_owner(path: &Path) -> Result<File> {
    let lock = path.with_extension("passgo-lock");
    acquire_lock(&lock)
}
pub(super) fn acquire_lock(lock: &Path) -> Result<File> {
    if std::fs::symlink_metadata(lock).is_ok_and(|m| !m.is_file()) {
        return Err(Error::Config("configuration lock must be a regular file"));
    }
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let owner = options.open(lock)?;
    owner
        .try_lock()
        .map_err(|_| Error::Config("configuration already owned"))?;
    Ok(owner)
}
pub(super) fn revision(path: &Path) -> Result<Option<[u8; 32]>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(Sha256::digest(read_bytes(path)?).into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(Error::Config("configuration must be a regular file")),
    }
}
/// Caller must hold acquire_owner(path). Both checks protect against external editors.
pub(super) fn replace(path: &Path, data: &[u8], expected: Option<[u8; 32]>) -> Result<()> {
    if data.len() > super::MAX_CONFIG {
        return Err(Error::Config("configuration too large"));
    }
    check_revision(path, expected)?;
    let staged = Staged(path.with_extension(format!("passgo-{:032x}.tmp", rand::random::<u128>())));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&staged.0)?;
    #[cfg(not(unix))]
    if expected.is_some() {
        file.set_permissions(std::fs::metadata(path)?.permissions())?;
    }
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    check_revision(path, expected)?;
    if expected.is_some() {
        super::history::record(path)?;
    }
    check_revision(path, expected)?;
    std::fs::rename(&staged.0, path)?;
    #[cfg(unix)]
    if let Some(parent) = path.parent().and_then(|p| File::open(p).ok()) {
        let _ = parent.sync_all();
    }
    Ok(())
}
fn check_revision(path: &Path, expected: Option<[u8; 32]>) -> Result<()> {
    let current = revision(path)?;
    if current.is_none() && expected.is_some() {
        return Err(
            std::io::Error::new(std::io::ErrorKind::NotFound, "configuration missing").into(),
        );
    }
    if current != expected {
        return Err(Error::Config("configuration changed on disk"));
    }
    Ok(())
}
pub(super) struct Staged(pub(super) PathBuf);
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
