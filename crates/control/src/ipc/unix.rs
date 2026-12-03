//! Recover a stale endpoint only while holding its persistent ownership lock.
use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::net::{UnixListener, UnixStream};

pub(super) struct Owner {
    path: PathBuf,
    device: u64,
    inode: u64,
    _lock: File,
}
fn same(path: &Path, device: u64, inode: u64) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_type().is_socket() && m.dev() == device && m.ino() == inode)
}
impl Drop for Owner {
    fn drop(&mut self) {
        if same(&self.path, self.device, self.inode) {
            let _ = std::fs::remove_file(&self.path);
        }
        // Never unlink the lock: another starter must lock the same inode.
    }
}
pub(super) async fn bind(path: &Path) -> io::Result<(UnixListener, Owner)> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if !parent.exists() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    let directory = std::fs::symlink_metadata(parent)?;
    if !directory.is_dir() || directory.permissions().mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock_path = PathBuf::from(lock_name);
    if let Ok(m) = std::fs::symlink_metadata(&lock_path)
        && (!m.is_file() || m.uid() != directory.uid() || m.permissions().mode() & 0o077 != 0)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_path)?;
    lock.try_lock()
        .map_err(|_| io::Error::from(io::ErrorKind::AddrInUse))?;
    match std::fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.file_type().is_socket() || m.uid() != directory.uid() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            match tokio::time::timeout(Duration::from_millis(250), UnixStream::connect(path)).await
            {
                Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    if !same(path, m.dev(), m.ino()) {
                        return Err(io::ErrorKind::AddrInUse.into());
                    }
                    std::fs::remove_file(path)?;
                }
                Ok(Err(e)) => return Err(e),
                _ => return Err(io::ErrorKind::AddrInUse.into()),
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    let m = std::fs::symlink_metadata(path)?;
    let owner = Owner {
        path: path.to_owned(),
        device: m.dev(),
        inode: m.ino(),
        _lock: lock,
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, owner))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    fn path() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!(
                "ipc-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
            .join("control.sock")
    }
    #[tokio::test]
    async fn stale_socket_is_recovered_but_a_live_owner_and_foreign_files_survive() {
        let path = path();
        let (listener, owner) = bind(&path).await.expect("initial bind");
        assert!(bind(&path).await.is_err());
        assert!(UnixStream::connect(&path).await.is_ok());
        drop(listener);
        // A listener dropped without pathname cleanup leaves the same state as a killed process.
        let stale = path.with_file_name("stale.sock");
        drop(UnixListener::bind(&stale).expect("stale fixture"));
        let (recovered, recovered_owner) = bind(&stale).await.expect("recover stale socket");
        assert!(UnixStream::connect(&stale).await.is_ok());
        drop(recovered);
        drop(recovered_owner);
        assert!(!stale.exists());
        drop(owner);
        std::fs::write(&path, b"preserve").expect("foreign file");
        assert!(bind(&path).await.is_err());
        assert_eq!(std::fs::read(&path).expect("preserved"), b"preserve");
    }
    #[tokio::test]
    async fn uncooperative_live_listener_and_replaced_inode_are_never_unlinked() {
        let path = path();
        let (listener, owner) = bind(&path).await.expect("bind");
        std::fs::remove_file(&path).expect("replace owned pathname");
        let other = UnixListener::bind(&path).expect("other owner");
        drop(listener);
        drop(owner);
        assert!(UnixStream::connect(&path).await.is_ok());
        assert!(bind(&path).await.is_err());
        drop(other);
        std::fs::remove_file(&path).expect("remove fixture");
        let file = path.with_file_name("keep");
        std::fs::write(&file, b"keep").expect("file");
        std::os::unix::fs::symlink(&file, &path).expect("symlink");
        assert!(bind(&path).await.is_err());
        assert_eq!(std::fs::read(file).expect("preserve target"), b"keep");
    }
}
