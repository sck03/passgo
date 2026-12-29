//! One private atomic draft per profile; bounded, expiring, inert and revision-bound.
use super::*;
use serde::{Deserialize, Serialize};
const LIMIT: usize = 48 * 1024;
const TTL: u64 = 24 * 60 * 60;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    version: u16,
    revision: String,
    saved_at: u64,
    values: BTreeMap<String, String>,
    #[serde(default)]
    rule: Option<passgo_control::profile::RuleDraft>,
}
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn regular(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !m.file_type().is_symlink() && m.len() <= LIMIT as u64 => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(Error::Config("DRAFT_FILE_INVALID")),
    }
}
fn fields(
    config: &ClientConfig,
    revision: String,
    rule: Option<&passgo_control::profile::RuleDraft>,
) -> Result<Vec<Field>> {
    if let Some(rule) = rule {
        if rule.index.is_some_and(|i| i >= 1024) {
            return Err(Error::Config("DRAFT_RULE_INDEX_INVALID"));
        }
        Ok(passgo_control::profile::rules::present(
            rule.kind,
            rule.document.clone(),
            rule.selection.clone(),
            None,
        )
        .map_err(Error::Config)?
        .fields)
    } else {
        Ok(view(config, revision)?.fields)
    }
}
fn writable_fields(fields: &[Field]) -> std::collections::HashSet<&str> {
    fields
        .iter()
        .filter(|field| !field.sensitive)
        .map(|field| field.key.as_str())
        .collect()
}

pub(super) fn execute(path: &Path, action: Action) -> Result<Response> {
    let (slot, action, rule) = match action {
        Action::SaveRuleDraft {
            revision,
            rule,
            values,
        } => (
            "rule-draft",
            Action::SaveDraft { revision, values },
            Some(rule),
        ),
        Action::ReadRuleDraft {} => ("rule-draft", Action::ReadDraft {}, None),
        Action::ClearRuleDraft {} => ("rule-draft", Action::ClearDraft {}, None),
        action => ("draft", action, None),
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(invalid)?;
    let draft_path = parent.join(format!("{name}.{slot}"));
    let _owner = super::super::store::acquire_owner(&draft_path)?;
    let exists = regular(&draft_path)?;
    let mut response = Response::empty();
    match action {
        Action::ClearDraft {} => {
            if exists {
                std::fs::remove_file(&draft_path)?;
            }
            response.outcome = "draft_cleared".into();
        }
        Action::ReadDraft {} => {
            if !exists {
                response.explanation = Some(serde_json::json!({"state":"absent"}));
                return Ok(response);
            }
            let mut bytes = Vec::new();
            std::fs::File::open(&draft_path)?
                .take((LIMIT + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > LIMIT {
                return Err(Error::Config("DRAFT_TOO_LARGE"));
            }
            let draft: Draft =
                serde_json::from_slice(&bytes).map_err(|_| Error::Config("DRAFT_INVALID"))?;
            let now = now();
            if draft.version != 1 || draft.saved_at > now || now - draft.saved_at > TTL {
                response.explanation = Some(serde_json::json!({"state":"expired"}));
                return Ok(response);
            }
            let (config, revision) = load(path)?;
            if (slot == "rule-draft") != draft.rule.is_some() {
                return Err(Error::Config("DRAFT_INVALID"));
            }
            let fields = fields(&config, revision.clone(), draft.rule.as_ref())?;
            let allowed = writable_fields(&fields);
            if draft
                .values
                .keys()
                .any(|key| !allowed.contains(key.as_str()))
            {
                return Err(Error::Config("DRAFT_SENSITIVE_FIELDS_DISCARD_REQUIRED"));
            }
            response.explanation = Some(
                serde_json::json!({"state":"available", "revision":draft.revision,"stale":draft.revision != revision,"saved_at":draft.saved_at,"values":draft.values,"rule":draft.rule}),
            );
        }
        Action::SaveDraft { revision, values } => {
            if revision != "absent"
                && (revision.len() != 64 || !revision.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(Error::Config("DRAFT_REVISION_INVALID"));
            }
            let (config, current) = load(path)?;
            let schema_fields = fields(&config, current, rule.as_ref())?;
            let allowed = writable_fields(&schema_fields);
            if values.len() > 1024
                || values
                    .iter()
                    .any(|(k, v)| v.len() > 8192 || !allowed.contains(k.as_str()))
            {
                return Err(Error::Config("DRAFT_FIELDS_INVALID"));
            }
            let data = serde_json::to_vec(&Draft {
                version: 1,
                revision,
                saved_at: now(),
                values,
                rule,
            })
            .map_err(|_| invalid())?;
            if data.len() > LIMIT {
                return Err(Error::Config("DRAFT_TOO_LARGE"));
            }
            let staged = super::super::store::Staged(parent.join(format!("{name}.{slot}.tmp")));
            if regular(&staged.0)? {
                std::fs::remove_file(&staged.0)?;
            }
            create_file(&staged.0, &data)?;
            std::fs::rename(&staged.0, &draft_path)?;
            #[cfg(unix)]
            std::fs::File::open(&parent)?.sync_all()?;
            response.outcome = "draft_saved".into();
        }
        _ => return Err(invalid()),
    }
    Ok(response)
}
