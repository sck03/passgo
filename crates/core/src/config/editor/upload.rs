//! One private, expiring staged import per profile. Each append is offset-checked.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
    time::{SystemTime, UNIX_EPOCH},
};
const TTL: u64 = 300;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    id: String,
    total: usize,
    started: u64,
}
fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_secs())
        .map_err(|_| invalid())
}
fn metadata(path: &Path) -> Result<(Upload, usize, usize)> {
    let size = std::fs::symlink_metadata(path)?;
    if !size.is_file() || size.len() > (super::super::MAX_CONFIG + 256) as u64 {
        return Err(invalid());
    }
    let mut header = Vec::new();
    BufReader::new(File::open(path)?.take(256)).read_until(b'\n', &mut header)?;
    if header.last() != Some(&b'\n') {
        return Err(invalid());
    }
    let meta: Upload = serde_json::from_slice(&header).map_err(|_| invalid())?;
    if meta.id.len() != 32
        || !meta.id.bytes().all(|b| b.is_ascii_hexdigit())
        || meta.total == 0
        || meta.total > super::super::MAX_CONFIG
    {
        return Err(invalid());
    }
    let length = size.len() as usize - header.len();
    if length > meta.total {
        return Err(invalid());
    }
    Ok((meta, header.len(), length))
}
fn live(meta: &Upload) -> bool {
    now().is_ok_and(|time| time >= meta.started && time - meta.started < TTL)
}
fn contents(path: &Path, start: usize, total: usize) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start as u64))?;
    let mut bytes = Vec::with_capacity(total);
    file.take((total + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() != total {
        return Err(invalid());
    }
    Ok(bytes)
}
pub(super) fn execute(
    path: &Path,
    action: Action,
    owner: Option<&super::Store>,
) -> Result<Response> {
    let path = super::super::import::destination(path)?;
    // Staging has separate ownership: a live daemon may retain the config lock
    // while a candidate is downloaded, validated or discarded.
    let _staging =
        super::super::store::acquire_lock(&path.with_added_extension("passgo-upload-lock"))?;
    let staged = path.with_added_extension("passgo-upload");
    if std::fs::symlink_metadata(&staged).is_ok_and(|m| !m.is_file()) {
        return Err(invalid());
    }
    let result = match action {
        Action::ImportChunk {
            upload,
            offset,
            total,
            text,
        } => {
            if total == 0
                || total > super::super::MAX_CONFIG
                || text.is_empty()
                || text.len() > 8192
                || offset > total
                || text.len() > total - offset
            {
                return Err(invalid());
            }
            if upload.is_none() {
                if offset != 0 {
                    return Err(invalid());
                }
                if staged.try_exists()? {
                    if metadata(&staged).is_ok_and(|(meta, _, _)| live(&meta)) {
                        return Err(Error::Config("PROFILE_UPLOAD_BUSY"));
                    }
                    std::fs::remove_file(&staged)?;
                }
                let meta = Upload {
                    id: format!("{:032x}", rand::random::<u128>()),
                    total,
                    started: now()?,
                };
                let mut bytes = serde_json::to_vec(&meta).map_err(|_| invalid())?;
                bytes.push(b'\n');
                create_file(&staged, &bytes)?;
            }
            let (meta, header, length) = metadata(&staged)?;
            if !live(&meta)
                || upload.as_ref().is_some_and(|id| id != &meta.id)
                || offset != length
                || total != meta.total
            {
                return Err(Error::Config("PROFILE_UPLOAD_CONFLICT"));
            }
            let mut file = OpenOptions::new().append(true).open(&staged)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            let next = length + text.len();
            let preview = if next == total {
                match super::super::import::preview(&path, &contents(&staged, header, total)?) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        let _ = std::fs::remove_file(&staged);
                        return Err(error);
                    }
                }
            } else {
                None
            };
            serde_json::json!({"upload":meta.id,"next":next,"total":total,"preview":preview})
        }
        Action::CommitImport {
            upload,
            revision,
            candidate,
        } => {
            let _owner = super::super::store::Store::owner_for(&path, owner)?;
            let (meta, header, length) = metadata(&staged)?;
            if meta.id != upload || !live(&meta) || length != meta.total {
                return Err(Error::Config("PROFILE_UPLOAD_CONFLICT"));
            }
            let result = super::super::import::commit_owned(
                &path,
                &contents(&staged, header, length)?,
                &revision,
                &candidate,
            )?;
            // Once the config commit succeeds, cleanup cannot turn it into an ambiguous save.
            let _ = std::fs::remove_file(&staged);
            result
        }
        Action::AbortImport { upload } => {
            if !staged.try_exists()? {
                return Ok(Response {
                    explanation: Some(serde_json::json!({"discarded":true})),
                    ..Response::empty()
                });
            }
            let (meta, _, _) = metadata(&staged)?;
            if upload != meta.id {
                return Err(Error::Config("PROFILE_UPLOAD_CONFLICT"));
            }
            std::fs::remove_file(&staged)?;
            serde_json::json!({"discarded":true})
        }
        _ => return Err(invalid()),
    };
    Ok(Response {
        explanation: Some(result),
        ..Response::empty()
    })
}
