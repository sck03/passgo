//! Private edits stay on the file worker. The daemon accepts a digest only for
//! its own file and the instance that the user observed before confirming.
use passgo_control::{
    Command, Snapshot,
    profile::{self, Action, Response},
};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub struct Owner {
    id: String,
    instance: String,
    generation: u64,
    active: String,
}
impl From<&Snapshot> for Owner {
    fn from(s: &Snapshot) -> Self {
        Self {
            id: s.profile_id.clone(),
            instance: s.instance.clone(),
            generation: s.generation,
            active: s.active_revision.clone(),
        }
    }
}
struct Ticket(PathBuf);
impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub struct Session {
    pub endpoint: String,
    pub runtime: tokio::runtime::Handle,
    pub owner: Owner,
}
impl Session {
    pub fn owns(&self, path: &Path) -> bool {
        path.canonicalize()
            .is_ok_and(|p| profile::identity(&p) == self.owner.id)
    }
    pub fn save(
        &self,
        path: &Path,
        action: Action,
        mut read: impl FnMut(Action) -> Result<Response, String>,
    ) -> Result<Response, String> {
        let path = path.canonicalize().map_err(|_| "文件不可用，未提交")?;
        if profile::identity(&path) != self.owner.id {
            return Err("配置路径已变化，请重新核对".into());
        }
        let rule = match &action {
            Action::PutRule { kind, .. }
            | Action::RemoveRule { kind, .. }
            | Action::MoveRule { kind, .. } => Some(*kind),
            _ => None,
        };
        let bytes = serde_json::to_vec(&profile::Request {
            version: profile::VERSION,
            action,
        })
        .map_err(|_| "配置请求编码失败")?;
        if bytes.len() > profile::MAX_MESSAGE {
            return Err("配置请求过大".into());
        }
        let ticket = profile::digest(&bytes);
        let private = path.with_added_extension(format!("passgo-edit-{ticket}"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&private)
            .map_err(|_| "暂存请求冲突或不可写，请核对文件")?;
        let _ticket = Ticket(private);
        file.write_all(&bytes).map_err(|_| "暂存编辑失败")?;
        drop(file);
        let command = Command::SaveProfile {
            expected_instance: self.owner.instance.clone(),
            expected_generation: self.owner.generation,
            active_revision: self.owner.active.clone(),
            ticket,
        };
        let result = self
            .runtime
            .block_on(super::request(&self.endpoint, command))?;
        if let Some(error) = result.error {
            if matches!(error.as_str(), "CONTROL_FAILED" | "SAVE_UNCONFIRMED") {
                return Err("保存未确认，请只读核对，勿重复提交".into());
            }
            return Ok(Response {
                outcome: "not_committed".into(),
                error: Some(error),
                ..Response::empty()
            });
        }
        let snapshot = result.snapshot.ok_or("保存未确认，请重新核对")?;
        let revision = snapshot
            .pending_revision
            .as_ref()
            .unwrap_or(&snapshot.active_revision);
        let mut receipt = Response {
            outcome: "saved".into(),
            notice: "后台已保存文件，尚未应用；请核对后应用或重启".into(),
            explanation: Some(serde_json::json!({"revision":revision})),
            ..Response::empty()
        };
        receipt.profile = read(Action::Inspect {})
            .ok()
            .and_then(|r| r.profile)
            .filter(|p| &p.revision == revision);
        if let Some(kind) = rule {
            receipt.rules = read(Action::Rules { kind, offset: 0 })
                .ok()
                .and_then(|r| r.rules)
                .filter(|p| &p.revision == revision);
        }
        if receipt.profile.is_none() {
            receipt.notice = "已保存，回读未确认，请重新读取文件".into();
        }
        Ok(receipt)
    }
}
