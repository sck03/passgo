//! Message bounds are checked before committing a profile, never after a write.
use super::*;
use std::{
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::Duration,
};
const PAGE_BYTES: usize = 48 * 1024;
const CACHE_BYTES: usize = 2 * super::super::MAX_CONFIG;
const CACHE_TTL: Duration = Duration::from_secs(30);
struct ReadView {
    view: View,
    text: String,
    sha256: String,
}
type ReadCache = crate::cache::Cache<(PathBuf, String), Arc<ReadView>>;
static READS: LazyLock<ReadCache> = LazyLock::new(|| ReadCache::new(2, CACHE_BYTES, CACHE_TTL));
pub(super) fn release() {
    READS.clear();
}
#[cfg(any(feature = "client", test))]
pub(super) fn pressure(level: u8) {
    READS.suppress(Duration::from_secs(30 * u64::from(level)));
}

fn read(path: &Path) -> Result<Arc<ReadView>> {
    read_with(path, &READS)
}

fn read_with(path: &Path, cache: &ReadCache) -> Result<Arc<ReadView>> {
    if !path.try_exists()? {
        let (config, revision) = load(path)?;
        return build(&config, revision);
    }
    let path = path.canonicalize()?;
    // Read and hash on every request: timestamps/length are not a revision.
    // I/O, parsing and serialization never hold the shared cache lock.
    let bytes = read_bytes(&path)?;
    let revision = hex::encode(Sha256::digest(&bytes));
    let generation = cache.generation();
    let key = (path, revision.clone());
    if let Some(value) = cache.get(&key) {
        return Ok(value);
    }
    let config = crate::config::document::decode(&bytes)?;
    let value = build(&config, revision)?;
    let size = value.text.len()
        + serde_json::to_vec(&value.view)
            .map_err(|_| invalid())?
            .len();
    cache.insert(key, value.clone(), size, generation);
    Ok(value)
}
fn build(config: &ClientConfig, revision: String) -> Result<Arc<ReadView>> {
    let text = crate::config::document::encode(config).map_err(|_| invalid())?;
    if text.len() > super::super::MAX_CONFIG {
        return Err(Error::Config("PROFILE_TOO_LARGE"));
    }
    Ok(Arc::new(ReadView {
        view: view(config, revision)?,
        sha256: hex::encode(Sha256::digest(text.as_bytes())),
        text,
    }))
}
pub(super) fn inspect(path: &Path, revision: Option<&str>, offset: usize) -> Result<View> {
    let cached = read(path)?;
    if revision.is_some_and(|expected| expected != cached.view.revision) {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    page_ref(&cached.view, offset)
}
pub(super) fn page(view: View, offset: usize) -> Result<View> {
    page_ref(&view, offset)
}
fn page_ref(view: &View, offset: usize) -> Result<View> {
    if offset > view.fields.len() || view.fields.len() > 1024 {
        return Err(invalid());
    }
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
    let view = View {
        profile_id: view.profile_id.clone(),
        control: view.control.clone(),
        revision: view.revision.clone(),
        nodes: view.nodes.clone(),
        fields: view.fields[offset..offset + count].to_vec(),
        total: view.fields.len(),
        offset,
    };
    let response = Response {
        profile: Some(view.clone()),
        ..Response::empty()
    };
    if serde_json::to_vec(&response).map_err(|_| invalid())?.len() > MAX_MESSAGE {
        return Err(Error::Config("PROFILE_TOO_LARGE"));
    }
    Ok(view)
}
pub(super) fn prepared(config: &ClientConfig, text: &str) -> Result<View> {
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
    let cached = read(path)?;
    let current = &cached.view.revision;
    if current == "absent" {
        return Err(Error::Config("PROFILE_NOT_FOUND"));
    }
    if revision.is_some_and(|r| r != current) || (offset != 0 && revision.is_none()) {
        return Err(Error::Config("PROFILE_CONFLICT"));
    }
    let text = &cached.text;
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
            "revision":current,"sha256":cached.sha256,
            "offset":offset,"next":end,"total":text.len(),"text":&text[offset..end],
            "note":"私密配置备份；凭据库、CA、规则包和运行数据库须单独准备。导入先预览，不会自动连接。"
        })),
        ..Response::empty()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;
    use std::time::Instant;
    #[test]
    fn display_reads_work_without_datasets_but_saving_still_validates() {
        let root = Scratch::new();
        let path = root.path().join("client.toml");
        let text = format!(
            "listen=['127.0.0.1:1080']\n[[nodes]]\nname='one'\nhost='node.invalid'\nport=443\nserver_name='node.invalid'\ntoken='{}'\n[[routing.rule_sets]]\nname='fixture'\npath='missing.pgr'\nsha256='0000000000000000000000000000000000000000000000000000000000000000'\n",
            "ab".repeat(32)
        );
        std::fs::write(&path, &text).expect("profile");
        let displayed = inspect(&path, None, 0).expect("display without dependencies");
        assert!(
            !serde_json::to_string(&displayed)
                .expect("serialize")
                .contains(&"ab".repeat(32))
        );
        assert!(export(&path, Some(&displayed.revision), 0).is_ok());
        let preview = crate::config::editor::request(
            &path,
            &serde_json::to_vec(&Request {
                version: VERSION,
                action: Action::Preview {
                    revision: displayed.revision,
                    values: Default::default(),
                    confirm_remove: vec![],
                },
            })
            .expect("request"),
        );
        let result: serde_json::Value = serde_json::from_slice(&preview).expect("response");
        assert!(result["error"].is_string());
        assert_eq!(std::fs::read_to_string(&path).expect("unchanged"), text);
    }

    // A zero-byte cache runs the exact production miss path without retaining
    // the result. Runtime parsing would resolve paths and load external files.
    fn export_cache(cached: bool) -> ReadCache {
        ReadCache::new(2, if cached { CACHE_BYTES } else { 0 }, CACHE_TTL)
    }

    #[test]
    fn cold_and_warm_export_preserve_document_paths_and_revisions() {
        let root = Scratch::new();
        let path = root.path().join("client.toml");
        let (mut draft, _) = load(&path).expect("draft");
        draft.nodes[0].ca_file = Some("relative/ca.pem".into());
        let text = toml::to_string_pretty(&draft).expect("serialize");
        std::fs::write(&path, &text).expect("write");
        let (document, revision) = load_display(&path).expect("display");
        let expected = crate::config::document::encode(&document).expect("canonical YAML");
        assert!(expected.contains("relative/ca.pem"));
        for cached in [false, true] {
            let cache = export_cache(cached);
            let first = read_with(&path, &cache).expect("first");
            let next = read_with(&path, &cache).expect("repeat");
            assert_eq!(Arc::ptr_eq(&first, &next), cached);
            for value in [first, next] {
                assert_eq!(value.view.revision, revision);
                assert_eq!(value.text, expected);
                assert_eq!(
                    value.sha256,
                    hex::encode(Sha256::digest(expected.as_bytes()))
                );
            }
        }
    }
    #[test]
    #[ignore = "opt-in local export CPU comparison; run with --ignored --nocapture"]
    fn export_cache_comparison() {
        let root = Scratch::new();
        let path = root.path().join("client.toml");
        let (mut config, _) = load(&path).expect("draft");
        config.rules = (0..32).map(|index| serde_json::from_value(serde_json::json!({
            "name":format!("fixture-{index}"),"action":"proxy",
            "match":{"domain_suffix":(0..128).map(|i|format!("d{index}-{i}.benchmark.invalid")).collect::<Vec<_>>()}
        })).expect("rule")).collect();
        std::fs::write(&path, toml::to_string_pretty(&config).expect("serialize")).expect("write");
        let warm = read_with(&path, &export_cache(false)).expect("read");
        let chunks = warm.text.len().div_ceil(8192);
        let mut results = Vec::new();
        for cached in [false, true] {
            let cache = export_cache(cached);
            let baseline = read_with(&path, &cache).expect("prepare");
            let started = Instant::now();
            for _ in 0..3 {
                for _ in 0..chunks {
                    let value = read_with(&path, &cache).expect("read");
                    assert_eq!(Arc::ptr_eq(&baseline, &value), cached);
                    assert_eq!(value.view.revision, warm.view.revision);
                    assert_eq!(value.sha256, warm.sha256);
                }
            }
            results
                .push(serde_json::json!({"cached":cached,"micros":started.elapsed().as_micros()}));
        }
        println!(
            "{}",
            serde_json::json!({"scope":"local in-process repeated export preparation; not CLI, mobile or router results",
            "configuration_bytes":warm.text.len(),"chunks_per_export":chunks,"exports":3,"samples":results})
        );
    }
    #[test]
    fn cached_reads_reuse_parsing_but_detect_equal_length_replacement() {
        let root = Scratch::new();
        let path = root.path().join("client.toml");
        let cache = export_cache(true);
        let (config, _) = load(&path).expect("draft");
        let text = toml::to_string_pretty(&config).expect("serialize");
        std::fs::write(&path, &text).expect("write");
        let first = read_with(&path, &cache).expect("read");
        assert!(Arc::ptr_eq(
            &first,
            &read_with(&path, &cache).expect("cached")
        ));
        std::fs::write(&path, text.replace("Primary", "Changed")).expect("replace");
        let next = read_with(&path, &cache).expect("changed");
        assert_ne!(first.view.revision, next.view.revision);
        assert!(export(&path, Some(&first.view.revision), 0).is_err());
        std::fs::remove_file(&path).expect("remove");
        assert!(export(&path, Some(&next.view.revision), 0).is_err());
    }
}
