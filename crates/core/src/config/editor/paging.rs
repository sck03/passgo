//! Message bounds are checked before committing a profile, never after a write.
use super::*;
const PAGE_BYTES: usize = 48 * 1024;
pub(super) fn page(mut view: View, offset: usize) -> Result<View> {
    if offset > view.fields.len() || view.fields.len() > 1024 {
        return Err(invalid());
    }
    view.total = view.fields.len();
    view.offset = offset;
    let mut used = 0;
    let mut count = 0;
    for field in view.fields.iter().skip(offset) {
        let size = serde_json::to_vec(field).map_err(|_| invalid())?.len() + 1;
        if size > PAGE_BYTES {
            return Err(Error::Config("PROFILE_TOO_LARGE"));
        }
        if used + size > PAGE_BYTES {
            break;
        }
        used += size;
        count += 1;
    }
    view.fields = view.fields.into_iter().skip(offset).take(count).collect();
    let response = Response {
        profile: Some(view.clone()),
        ..Response::empty()
    };
    if serde_json::to_vec(&response).map_err(|_| invalid())?.len() > MAX_MESSAGE {
        return Err(Error::Config("PROFILE_TOO_LARGE"));
    }
    Ok(view)
}
pub(super) fn prepared(config: &ClientConfig) -> Result<View> {
    let text = toml::to_string_pretty(config).map_err(|_| invalid())?;
    let view = view(config, hex::encode(Sha256::digest(text.as_bytes())))?;
    // Validate every field before the write without cloning the full form per page.
    for field in &view.fields {
        if serde_json::to_vec(field).map_err(|_| invalid())?.len() + 1 > PAGE_BYTES {
            return Err(Error::Config("PROFILE_TOO_LARGE"));
        }
    }
    page(view, 0)
}
pub(super) fn export(path: &Path, revision: Option<&str>, offset: usize) -> Result<Response> {
    let (config, current) = load(path)?;
    if current == "absent" {
        return Err(Error::Config("PROFILE_NOT_FOUND"));
    }
    if revision.is_some_and(|r| r != current) || (offset != 0 && revision.is_none()) {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    let text = toml::to_string_pretty(&config).map_err(|_| invalid())?;
    if text.len() > super::super::MAX_CONFIG
        || offset > text.len()
        || !text.is_char_boundary(offset)
    {
        return Err(invalid());
    }
    let mut end = (offset + 8192).min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok(Response {
        explanation: Some(serde_json::json!({
            "revision":current,"sha256":hex::encode(Sha256::digest(text.as_bytes())),
            "offset":offset,"next":end,"total":text.len(),"text":&text[offset..end],
            "note":"私密配置备份；凭据库、CA、规则包和运行数据库须单独准备。导入先预览，不会自动连接。"
        })),
        ..Response::empty()
    })
}
