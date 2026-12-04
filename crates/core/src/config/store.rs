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
        let lock = path.with_extension("passgo-lock");
        if std::fs::symlink_metadata(&lock).is_ok_and(|m| !m.is_file()) {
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
    pub fn changed(&self) -> Result<bool> {
        let digest = self.digest.lock().expect("configuration digest");
        let current: [u8; 32] = Sha256::digest(read_bytes(&self.path)?).into();
        Ok(current != *digest)
    }
    pub fn save(&self, config: &ClientConfig, imported: Option<[u8; 32]>) -> Result<()> {
        let mut digest = self.digest.lock().expect("configuration digest");
        let expected = imported.unwrap_or(*digest);
        let current: [u8; 32] = Sha256::digest(read_bytes(&self.path)?).into();
        if current != expected {
            return Err(Error::Config("configuration changed on disk"));
        }
        let text = toml::to_string_pretty(config)
            .map_err(|_| Error::Config("cannot encode configuration"))?;
        if text.len() > super::MAX_CONFIG {
            return Err(Error::Config("configuration too large"));
        }
        let staged = Staged(
            self.path
                .with_extension(format!("passgo-{:032x}.tmp", rand::random::<u128>())),
        );
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&staged.0)?;
        file.set_permissions(std::fs::metadata(&self.path)?.permissions())?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        let current: [u8; 32] = Sha256::digest(read_bytes(&self.path)?).into();
        if current != expected {
            return Err(Error::Config("configuration changed on disk"));
        }
        std::fs::rename(&staged.0, &self.path)?;
        *digest = Sha256::digest(text.as_bytes()).into();
        #[cfg(unix)]
        if let Some(parent) = self.path.parent().and_then(|p| File::open(p).ok()) {
            // Rename committed: keep memory consistent even if directory fsync fails.
            let _ = parent.sync_all();
        }
        Ok(())
    }
}
struct Staged(PathBuf);
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
