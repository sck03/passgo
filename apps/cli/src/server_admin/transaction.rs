//! Serialize a single confirmed change. Never hold the service lock at a prompt.
use super::{Manager, Result, files};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
};

#[derive(PartialEq)]
pub(super) struct Revision {
    release: Option<String>,
    current: Option<String>,
    draft: Option<(String, BTreeMap<String, String>)>,
}

impl Manager {
    pub(super) fn revision(&self) -> Result<Revision> {
        let draft = self.config.join("draft");
        let draft = if draft.try_exists()? {
            Some((
                files::text(&self.config.join("draft-base"), 80)?,
                files::inventory(&draft)?,
            ))
        } else {
            None
        };
        Ok(Revision {
            release: files::pointer(&self.base.join("current"))?,
            current: files::pointer(&self.config.join("current"))?,
            draft,
        })
    }

    pub(super) fn lock(&self) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600)
            .open(&self.lock_path)?;
        if !file.metadata()?.is_file() {
            return Err("无效的 PG 操作锁".into());
        }
        file.try_lock()
            .map_err(|_| "另一项 PG 操作正在提交，请稍后核对状态")?;
        Ok(file)
    }

    pub(super) fn begin(&self, expected: &Revision) -> Result<File> {
        let lock = self.lock()?;
        if !self.installed()? || &self.revision()? != expected {
            return Err("程序、配置或草稿已变化，本次未提交，请重新检查".into());
        }
        Ok(lock)
    }

    // Editors can run indefinitely. Only protect the draft they are editing.
    pub(super) fn draft_lock(&self) -> Result<File> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.config.join("draft"))?;
        dir.try_lock()
            .map_err(|_| "草稿正在编辑，请先结束编辑再操作")?;
        Ok(dir)
    }
}
