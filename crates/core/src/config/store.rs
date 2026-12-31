//! Single-daemon configuration ownership and staged, synced replacement.
use super::{ClientConfig, read_bytes};
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub(crate) struct Store {
    path: PathBuf,
    digest: Mutex<[u8; 32]>,
    owner: Mutex<Option<Arc<File>>>,
}
impl Store {
    pub fn open(path: &Path) -> Result<(Self, ClientConfig)> {
        Self::open_for(path, None)
    }
    pub fn open_for(path: &Path, owner: Option<&Store>) -> Result<(Self, ClientConfig)> {
        let path = path.canonicalize()?;
        let owner = Self::owner_for(&path, owner)?;
        let bytes = read_bytes(&path)?;
        let config = ClientConfig::parse(&bytes, path.parent().unwrap_or(Path::new(".")))?;
        Ok((
            Self {
                path,
                digest: Mutex::new(Sha256::digest(bytes).into()),
                owner: Mutex::new(Some(owner)),
            },
            config,
        ))
    }
    pub(super) fn owner_for(path: &Path, owner: Option<&Store>) -> Result<Arc<File>> {
        if let Some(current) = owner.filter(|current| current.path == path) {
            return current
                .owner
                .lock()
                .expect("configuration owner")
                .clone()
                .ok_or(Error::Config("retired configuration"));
        }
        Ok(Arc::new(acquire_owner(path)?))
    }
    /// Long polls and draining flows must not keep an inactive file locked.
    #[cfg(feature = "client")]
    pub fn retire(&self) {
        self.owner.lock().expect("configuration owner").take();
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
    #[cfg(feature = "client")]
    pub fn save(&self, config: &ClientConfig) -> Result<()> {
        let text = self.render(config)?;
        self.save_text(&text)
    }
    pub(super) fn render(&self, config: &ClientConfig) -> Result<String> {
        let bytes = read_bytes(&self.path)?;
        if Sha256::digest(&bytes)[..] != *self.digest.lock().expect("configuration digest") {
            return Err(Error::Config("configuration changed on disk"));
        }
        super::document::editing::render(&self.path, &bytes, config)
    }
    pub fn save_text(&self, text: &str) -> Result<()> {
        let _guard = Self::owner_for(&self.path, Some(self))?;
        let expected = *self.digest.lock().expect("configuration digest");
        replace(&self.path, text.as_bytes(), Some(expected))?;
        *self.digest.lock().expect("configuration digest") = Sha256::digest(text.as_bytes()).into();
        Ok(())
    }
    /// The caller has parsed and validated these bytes. Never rewrite an external edit.
    #[cfg(feature = "client")]
    pub fn adopt(&self, reviewed: [u8; 32]) -> Result<()> {
        check_revision(&self.path, Some(reviewed))?;
        *self.digest.lock().expect("configuration digest") = reviewed;
        Ok(())
    }
}
pub(super) fn acquire_owner(path: &Path) -> Result<File> {
    let lock = path.with_added_extension("passgo-lock");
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
    // The CAS above still rejects stale editors. Preserve timestamps and
    // history when the caller submits exactly the bytes already on disk.
    if expected.is_some_and(|hash| hash == <[u8; 32]>::from(Sha256::digest(data))) {
        return Ok(());
    }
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
