//! File mutations are serialized with all other control writes. Parsing and I/O
//! run off the runtime threads, and publication always follows the disk CAS.
use super::*;
use sha2::{Digest, Sha256};

impl Client {
    pub(super) async fn save_profile(
        &self,
        mut state: ClientState,
        active: String,
        ticket: String,
    ) -> Response {
        let Some(store) = self.store.clone() else {
            return Response::error("NO_ACTIVE_PROFILE");
        };
        if state.active_revision.as_ref() != active {
            return Response::error("ACTIVE_REVISION_CONFLICT");
        }
        let Some(generation) = state.generation.checked_add(1) else {
            return Response::error("GENERATION_EXHAUSTED");
        };
        let result = tokio::task::spawn_blocking(move || {
            crate::config::editor::commit_ticket(&store, &ticket)
        })
        .await;
        let revision = match result {
            Ok(Ok(revision)) => revision,
            Ok(Err(Error::Config("PROFILE_CONFLICT" | "configuration changed on disk"))) => {
                return Response::error("CONFIG_FILE_CONFLICT");
            }
            Ok(Err(Error::Config(_) | Error::ConfigField { .. })) => {
                return Response::error("PROFILE_REJECTED");
            }
            _ => return Response::error("SAVE_UNCONFIRMED"),
        };
        if state
            .pending_revision
            .as_deref()
            .unwrap_or(&state.active_revision)
            == revision
        {
            return Response::ok(self.snapshot());
        }
        state.generation = generation;
        state.pending_revision =
            (revision != state.active_revision.as_ref()).then(|| revision.into());
        *self.state.write().expect("state lock") = state;
        self.event(None, "PROFILE_SAVED");
        Response::ok(self.snapshot())
    }

    pub(super) async fn prepare_apply(
        &self,
        command: Command,
        state: &ClientState,
    ) -> std::result::Result<(ClientConfig, Option<[u8; 32]>), &'static str> {
        let credentials = self.credentials.clone();
        let store = self.store.clone();
        let active = state.active_revision.clone();
        tokio::task::spawn_blocking(move || {
            let (bytes, reviewed) = match command {
                Command::ApplyFile {
                    path,
                    source_revision,
                    active_revision,
                    ..
                } => {
                    let store = store.as_ref().ok_or("NO_ACTIVE_PROFILE")?;
                    if active_revision != active.as_ref() {
                        return Err("ACTIVE_REVISION_CONFLICT");
                    }
                    let path = std::path::Path::new(&path)
                        .canonicalize()
                        .map_err(|_| "INVALID_CONFIG_FILE")?;
                    if path != store.path() {
                        return Err("SWITCH_REQUIRES_RESTART");
                    }
                    let bytes =
                        crate::config::read_bytes(&path).map_err(|_| "INVALID_CONFIG_FILE")?;
                    let digest: [u8; 32] = Sha256::digest(&bytes).into();
                    if hex::encode(digest) != source_revision {
                        return Err("SOURCE_REVISION_CONFLICT");
                    }
                    (bytes, Some(digest))
                }
                Command::Apply { configuration, .. } => (configuration.into_bytes(), None),
                _ => return Err("REQUEST"),
            };
            let root = store
                .as_ref()
                .and_then(|s| s.path().parent())
                .unwrap_or(std::path::Path::new("."));
            let config = ClientConfig::parse(&bytes, root).map_err(|_| "INVALID_CONFIG")?;
            config
                .validate_runtime(passgo_socket::managed())
                .map_err(|_| "INVALID_CONFIG")?;
            validate_secrets(&config, &credentials).map_err(|_| "INVALID_CONFIG")?;
            Ok((config, reviewed))
        })
        .await
        .map_err(|_| "CONTROL_FAILED")?
    }
}
