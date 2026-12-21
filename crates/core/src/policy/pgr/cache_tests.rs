use super::*;
use crate::{policy::Policy, route::release::Publication};
use passgo_rules::{
    Document, Metadata,
    catalog::{self, Group, Kind},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::Write};

struct Directory {
    path: PathBuf,
    base: PathBuf,
}
impl Drop for Directory {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
            && let Ok(path) = self.path.canonicalize()
            && path.starts_with(&self.base)
        {
            let _ = fs::remove_dir_all(path);
        }
    }
}
fn fixture(published_at: u64) -> (Directory, EgressConfig, PathBuf) {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests");
    fs::create_dir_all(&base).expect("test base");
    let base = base.canonicalize().expect("absolute test base");
    let path = base.join(format!(
        "pgr-cache-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    fs::create_dir(&path).expect("private fixture");
    let sites = catalog::compile(
        Kind::Sites,
        Metadata::default(),
        BTreeMap::from([(
            "cn".into(),
            Group {
                document: Document {
                    domains: vec!["example.invalid".into()],
                    ..Document::default()
                },
                ..Group::default()
            },
        )]),
    )
    .expect("sites");
    let group = |cidrs: &[&str]| Group {
        document: Document {
            cidrs: cidrs.iter().map(|s| s.parse().expect("CIDR")).collect(),
            ..Document::default()
        },
        ..Group::default()
    };
    let ip = catalog::compile(
        Kind::Ip,
        Metadata::default(),
        BTreeMap::from([
            ("cn".into(), group(&["192.0.2.0/24", "2001:db8:1::/48"])),
            ("us".into(), group(&["198.51.100.0/24", "2001:db8:2::/48"])),
        ]),
    )
    .expect("ip");
    let mut hash = Sha256::new();
    hash.update(&sites);
    hash.update(&ip);
    let id = hex::encode(hash.finalize());
    let version = path.join("versions").join(&id);
    fs::create_dir_all(&version).expect("generation");
    fs::write(version.join("sites.pgr"), sites).expect("sites file");
    fs::write(version.join("ip.pgr"), ip).expect("ip file");
    fs::write(
        version.join("publication.json"),
        serde_json::to_vec(&Publication {
            tag: "test-publication".into(),
            published_at,
        })
        .expect("publication"),
    )
    .expect("publication file");
    fs::write(path.join("current"), id).expect("current");
    let config = EgressConfig {
        rule_cache: Some(path.clone()),
        ..EgressConfig::default()
    };
    (Directory { path, base }, config, version)
}
#[cfg(unix)]
#[test]
fn unchanged_sources_reuse_verified_index_without_entering_payload_loader() {
    let (_dir, config, _) = fixture(now().expect("clock"));
    let first = prepare(&config, None, None).expect("initial load");
    let previous = first.countries.clone().expect("countries");
    let second = prepare_with(
        &config,
        Some(previous.clone()),
        first.source.as_ref(),
        |_| panic!("unchanged payloads must not be re-read"),
    )
    .expect("cached prepare");
    assert!(Arc::ptr_eq(
        &previous,
        second.countries.as_ref().expect("cached countries")
    ));
    let policy = Policy::new(config).expect("policy");
    let version = policy.version();
    assert!(!policy.refresh_rules().expect("unchanged refresh"));
    assert_eq!(version, policy.version());
}
#[test]
fn same_size_payload_rewrite_with_restored_mtime_is_rejected() {
    let (_dir, config, path) = fixture(now().expect("clock"));
    let policy = Policy::new(config).expect("policy");
    let version = policy.version();
    let file = path.join("ip.pgr");
    let modified = fs::metadata(&file)
        .expect("metadata")
        .modified()
        .expect("mtime");
    std::thread::sleep(std::time::Duration::from_millis(2));
    let mut bytes = fs::read(&file).expect("bytes");
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&file)
        .expect("rewrite");
    output.write_all(&bytes).expect("write");
    output.set_modified(modified).expect("restore mtime");
    drop(output);
    assert!(policy.refresh_rules().is_err());
    assert_eq!(version, policy.version());
}
#[test]
fn publication_change_during_full_load_cannot_bind_old_data_to_new_source() {
    let (_dir, config, path) = fixture(now().expect("clock"));
    let result = prepare_with(&config, None, None, |cache| {
        let packs = Packs::load_current(cache)?;
        fs::write(
            path.join("publication.json"),
            serde_json::to_vec(&Publication {
                tag: "changed-publication".into(),
                published_at: now()?,
            })
            .expect("JSON"),
        )?;
        Ok(packs)
    });
    assert!(matches!(
        result,
        Err(Error::Config("rule source changed during load"))
    ));
}
#[test]
fn expiration_is_checked_before_cached_source_reuse() {
    let (_dir, config, _) = fixture(1);
    let source =
        describe_at(config.rule_cache.as_ref().expect("cache"), 1).expect("previously current");
    let packs = Packs::load_current(config.rule_cache.as_ref().expect("cache")).expect("packs");
    let previous: Arc<dyn Countries> = Arc::new(PgrCountries {
        index: CountryIndex::from_catalog(&packs.ip).expect("index"),
        version: "old".into(),
        published_at: 1,
    });
    assert_eq!(
        previous.country("192.0.2.1".parse().expect("IP")),
        Country::Unknown
    );
    assert!(
        prepare_with(&config, Some(previous), Some(&source), |_| panic!(
            "expired publication must fail first"
        ))
        .is_err()
    );
}
#[test]
fn current_failure_never_falls_back_to_a_previous_generation() {
    let (dir, config, _) = fixture(now().expect("clock"));
    let current = fs::read(dir.path.join("current")).expect("id");
    fs::write(dir.path.join("previous"), current).expect("previous");
    fs::write(dir.path.join("current"), "0".repeat(64)).expect("broken current");
    assert!(prepare(&config, None, None).is_err());
}
#[cfg(unix)]
#[test]
fn symbolic_source_is_rejected_instead_of_cached_or_followed() {
    let (_dir, config, path) = fixture(now().expect("clock"));
    let first = prepare(&config, None, None).expect("load");
    let original = path.join("ip.pgr");
    let moved = path.join("moved.pgr");
    fs::rename(&original, &moved).expect("move");
    std::os::unix::fs::symlink(&moved, &original).expect("symlink");
    assert!(prepare(&config, first.countries, first.source.as_ref()).is_err());
}
