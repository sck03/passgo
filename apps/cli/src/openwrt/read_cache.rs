//! A volatile, private cache for display reads across short-lived rpcd processes.
//! Writes and validation never use it. Every hit rehashes the source document.
use super::super::Result;
use passgo_control::profile::{Action, MAX_MESSAGE, Request, Response, VERSION};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};
const TTL: u64 = 30;
const SLOTS: usize = 16;
fn signature(config: &Path, input: &[u8], boot: &str) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(crate::BUILD_LABEL);
    hash.update(boot);
    hash.update(config.as_os_str().as_encoded_bytes());
    hash.update(input);
    match super::read(config, 1024 * 1024) {
        Ok(text) => hash.update(text),
        Err(_) if !config.try_exists()? => hash.update(b"absent"),
        Err(error) => return Err(error),
    }
    Ok(hex::encode(hash.finalize()))
}
fn readonly(input: &[u8]) -> bool {
    if input.len() > MAX_MESSAGE {
        return false;
    }
    serde_json::from_slice::<Request>(input).is_ok_and(|request| {
        request.version == VERSION
            && matches!(
                request.action,
                Action::Inspect {}
                    | Action::InspectPage { .. }
                    | Action::Export {}
                    | Action::ExportChunk { .. }
                    | Action::Rules { .. }
                    | Action::Rule { .. }
            )
    })
}
fn valid(response: &[u8]) -> bool {
    response.len() <= MAX_MESSAGE - 128
        && serde_json::from_slice::<Response>(response)
            .is_ok_and(|r| r.version == VERSION && r.error.is_none() && r.outcome == "read_only")
}
fn directory(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(path)?;
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err("invalid read cache directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("read cache is not private".into());
        }
    }
    Ok(())
}
fn read(path: &Path, key: &str, now: u64) -> Option<Vec<u8>> {
    let text = super::read(path, (MAX_MESSAGE + 128) as u64).ok()?;
    let (header, response) = text.split_once('\n')?;
    let (stored, expires) = header.split_once(' ')?;
    let expires: u64 = expires.parse().ok()?;
    (stored == key
        && expires > now
        && expires <= now.checked_add(TTL)?
        && valid(response.as_bytes()))
    .then(|| response.as_bytes().to_vec())
}
fn write(path: &Path, key: &str, now: u64, response: &[u8]) -> Result<()> {
    // One temporary per slot bounds even crash leftovers to another 1 MiB.
    let temporary = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = (|| {
        writeln!(file, "{key} {}", now.saturating_add(TTL))?;
        file.write_all(response)?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    let _ = fs::remove_file(temporary);
    Ok(result?)
}
fn cached(
    config: &Path,
    input: &[u8],
    cache: &Path,
    boot: &str,
    now: u64,
    compute: impl FnOnce() -> Vec<u8>,
) -> Vec<u8> {
    let key = if readonly(input) && directory(cache).is_ok() {
        signature(config, input, boot).ok()
    } else {
        None
    };
    let slot = key.as_ref().map(|key| {
        cache.join(format!(
            "{:02}.json",
            usize::from_str_radix(&key[..2], 16).unwrap_or(0) % SLOTS
        ))
    });
    if let (Some(key), Some(slot)) = (&key, &slot)
        && let Some(response) = read(slot, key, now)
    {
        return response;
    }
    let response = compute();
    if let (Some(key), Some(slot)) = (&key, &slot)
        && valid(&response)
        && signature(config, input, boot).ok().as_ref() == Some(key)
    {
        let _ = write(slot, key, now, &response);
    }
    response
}
pub(super) fn print() -> Result<()> {
    let mut input = Vec::new();
    std::io::stdin()
        .take(MAX_MESSAGE as u64 + 1)
        .read_to_end(&mut input)?;
    let config = Path::new("/etc/passgo/client.toml");
    let boot = super::read(Path::new("/proc/sys/kernel/random/boot_id"), 128)?;
    let uptime = super::read(Path::new("/proc/uptime"), 128)?;
    let now = uptime.split('.').next().ok_or("missing uptime")?.parse()?;
    let response = cached(
        config,
        &input,
        Path::new("/var/run/passgo-read-cache"),
        &boot,
        now,
        || passgo_core::config::editor::request(config, &input),
    );
    std::io::stdout().write_all(&response)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hits_are_revision_bound_and_validation_never_uses_cached_results() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("rpc-cache-{:032x}", rand::random::<u128>()));
        fs::create_dir_all(&root).expect("directory");
        let config = root.join("client.toml");
        let cache = root.join("cache");
        fs::write(&config, "first").expect("config");
        let input = br#"{"version":1,"action":{"type":"inspect"}}"#;
        let response=br#"{"version":1,"profile":null,"error":null,"outcome":"read_only","notice":"","explanation":null}"#;
        let run = |now, compute| cached(&config, input, &cache, "boot", now, compute);
        assert_eq!(run(10, || response.to_vec()), response);
        assert_eq!(
            cached(&config, input, &cache, "boot", 11, || panic!(
                "cache hit reparsed"
            )),
            response
        );
        fs::write(&config, "other").expect("equal length replacement");
        assert_eq!(
            cached(&config, input, &cache, "boot", 11, || b"changed".to_vec()),
            b"changed"
        );
        fs::write(&config, "first").expect("restore");
        assert_eq!(
            cached(&config, input, &cache, "boot", 40, || b"expired".to_vec()),
            b"expired"
        );
        assert_eq!(
            cached(&config, input, &cache, "new-boot", 11, || b"reboot"
                .to_vec()),
            b"reboot"
        );
        for action in [
            Action::Verify {
                revision: "first".into(),
            },
            Action::Preview {
                revision: "first".into(),
                values: Default::default(),
                confirm_remove: vec![],
            },
            Action::Save {
                revision: "first".into(),
                values: Default::default(),
                output: None,
                confirm_remove: vec![],
            },
            Action::CommitImport {
                upload: "fixture".into(),
                revision: "first".into(),
                candidate: "fixture".into(),
            },
        ] {
            let input = serde_json::to_vec(&Request {
                version: VERSION,
                action,
            })
            .expect("valid request");
            assert!(!readonly(&input));
            assert_eq!(
                cached(&config, &input, &cache, "boot", 11, || b"uncached mutation"
                    .to_vec()),
                b"uncached mutation"
            );
        }
        for entry in fs::read_dir(&cache).expect("cache") {
            fs::remove_file(entry.expect("entry").path()).expect("remove");
        }
        fs::remove_dir(cache).expect("remove cache");
        fs::remove_file(config).expect("remove config");
        fs::remove_dir(root).expect("remove directory");
    }
}
