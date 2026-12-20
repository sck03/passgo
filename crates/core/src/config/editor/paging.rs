//! Message bounds are checked before committing a profile, never after a write.
use super::*;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
const PAGE_BYTES: usize = 48 * 1024;
const CACHE_BYTES: usize = 2 * super::super::MAX_CONFIG;
const CACHE_TTL: Duration = Duration::from_secs(30);
struct ReadView {
    view: View,
    text: String,
    sha256: String,
}
struct Cached {
    path: PathBuf,
    until: Instant,
    bytes: usize,
    value: Arc<ReadView>,
}
static READS: OnceLock<Mutex<Vec<Cached>>> = OnceLock::new();

fn read(path: &Path) -> Result<Arc<ReadView>> {
    if !path.try_exists()? {
        let (config, revision) = load(path)?;
        return build(&config, revision);
    }
    let path = path.canonicalize()?;
    // Read and hash on every request: timestamps/length are not a revision.
    // I/O, parsing and serialization never hold the shared cache lock.
    let bytes = read_bytes(&path)?;
    let revision = hex::encode(Sha256::digest(&bytes));
    let reads = READS.get_or_init(|| Mutex::new(Vec::new()));
    {
        let mut entries = reads.lock().expect("profile reads");
        entries.retain(|entry| entry.until > Instant::now());
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.path == path && entry.value.view.revision == revision)
        {
            return Ok(entry.value.clone());
        }
    }
    let config = crate::config::document::decode(&bytes)?;
    let value = build(&config, revision)?;
    let size = value.text.len()
        + serde_json::to_vec(&value.view)
            .map_err(|_| invalid())?
            .len();
    if size <= CACHE_BYTES {
        let mut entries = reads.lock().expect("profile reads");
        entries.retain(|entry| entry.path != path && entry.until > Instant::now());
        while !entries.is_empty()
            && (entries.len() >= 2
                || entries.iter().map(|e| e.bytes).sum::<usize>() + size > CACHE_BYTES)
        {
            entries.remove(0);
        }
        entries.push(Cached {
            path,
            until: Instant::now() + CACHE_TTL,
            bytes: size,
            value: value.clone(),
        });
    }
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
    #[test]
    fn display_reads_work_without_datasets_but_saving_still_validates() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("display-read-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).expect("directory");
        let path = root.join("client.toml");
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
        std::fs::remove_file(path).expect("remove");
        std::fs::remove_dir(root).expect("remove directory");
    }
    #[test]
    #[ignore = "opt-in local export CPU comparison; run with --ignored --nocapture"]
    fn export_cache_comparison() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("export-comparison-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).expect("directory");
        let root = root.canonicalize().expect("canonical root");
        let path = root.join("client.toml");
        let (mut config, _) = load(&path).expect("draft");
        config.rules = (0..32).map(|index| serde_json::from_value(serde_json::json!({
            "name":format!("fixture-{index}"),"action":"proxy",
            "match":{"domain_suffix":(0..128).map(|i|format!("d{index}-{i}.benchmark.invalid")).collect::<Vec<_>>()}
        })).expect("rule")).collect();
        std::fs::write(&path, toml::to_string_pretty(&config).expect("serialize")).expect("write");
        let warm = read(&path).expect("read");
        let chunks = warm.text.len().div_ceil(8192);
        let mut results = Vec::new();
        for cached in [false, true] {
            let started = Instant::now();
            for _ in 0..3 {
                for _ in 0..chunks {
                    let value = if cached {
                        read(&path).expect("cached")
                    } else {
                        let bytes = read_bytes(&path).expect("read");
                        let config = ClientConfig::parse(&bytes, &root).expect("parse");
                        build(&config, hex::encode(Sha256::digest(&bytes))).expect("build")
                    };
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
        std::fs::remove_file(&path).expect("remove");
        std::fs::remove_dir(&root).expect("remove directory");
    }
    #[test]
    fn cached_reads_reuse_parsing_but_detect_equal_length_replacement() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("read-cache-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&root).expect("directory");
        let path = root.join("client.toml");
        let (config, _) = load(&path).expect("draft");
        let text = toml::to_string_pretty(&config).expect("serialize");
        std::fs::write(&path, &text).expect("write");
        let first = read(&path).expect("read");
        assert!(Arc::ptr_eq(&first, &read(&path).expect("cached")));
        std::fs::write(&path, text.replace("Primary", "Changed")).expect("replace");
        let next = read(&path).expect("changed");
        assert_ne!(first.view.revision, next.view.revision);
        assert!(export(&path, Some(&first.view.revision), 0).is_err());
        std::fs::remove_file(&path).expect("remove");
        assert!(export(&path, Some(&next.view.revision), 0).is_err());
        std::fs::remove_dir(&root).expect("remove directory");
    }
}
