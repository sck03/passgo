use super::{Countries, Country};
use crate::{
    Error, Result,
    config::EgressConfig,
    route::catalogs::{self, Packs},
};
use passgo_rules::country::CountryIndex;
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_AGE: u64 = 183 * 86400;
#[derive(Clone, PartialEq, Eq)]
pub(super) struct SourceStamp {
    cache: PathBuf,
    id: String,
    tag: String,
    published_at: u64,
    files: Vec<FileStamp>,
}
#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64, u32),
}
pub(super) struct Prepared {
    pub countries: Option<Arc<dyn Countries>>,
    pub source: Option<SourceStamp>,
}
fn stamp(path: &Path) -> Result<FileStamp> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(Error::Config("non-regular rule source"));
    }
    Ok(FileStamp {
        length: metadata.len(),
        modified: metadata.modified()?,
        #[cfg(unix)]
        identity: {
            use std::os::unix::fs::MetadataExt;
            (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
                metadata.mode(),
            )
        },
    })
}
fn describe(cache: &Path) -> Result<SourceStamp> {
    describe_at(cache, now()?)
}
fn describe_at(cache: &Path, clock: u64) -> Result<SourceStamp> {
    let id = catalogs::read_id(&cache.join("current"))?;
    let root = cache.join("versions").join(&id);
    if !std::fs::symlink_metadata(&root)?.is_dir() {
        return Err(Error::Config("non-directory rule generation"));
    }
    let files = [
        cache.join("current"),
        root.join("sites.pgr"),
        root.join("ip.pgr"),
        root.join("publication.json"),
    ]
    .iter()
    .map(|path| stamp(path))
    .collect::<Result<Vec<_>>>()?;
    let publication = catalogs::read_publication(&root.join("publication.json"))?
        .ok_or(Error::Config("PGR publication required; run rules update"))?;
    if !current(publication.published_at, clock) {
        return Err(Error::Config("PGR publication expired or from the future"));
    }
    Ok(SourceStamp {
        cache: cache.into(),
        id,
        tag: publication.tag,
        published_at: publication.published_at,
        files,
    })
}
pub(super) fn prepare(
    config: &EgressConfig,
    previous: Option<Arc<dyn Countries>>,
    source: Option<&SourceStamp>,
) -> Result<Prepared> {
    prepare_with(config, previous, source, Packs::load_current)
}
fn prepare_with(
    config: &EgressConfig,
    previous: Option<Arc<dyn Countries>>,
    source: Option<&SourceStamp>,
    load: impl FnOnce(&Path) -> Result<Arc<Packs>>,
) -> Result<Prepared> {
    let Some(cache) = &config.rule_cache else {
        return Ok(Prepared {
            countries: None,
            source: None,
        });
    };
    let before = describe(cache)?;
    // Unix inode/ctime identity detects same-size rewrites even if mtime is restored.
    // The reused object owns already verified immutable data, never new file bytes.
    // Other platforms keep the full loader until an equally strong identity is available.
    if cfg!(unix) && source == Some(&before) && previous.is_some() {
        return Ok(Prepared {
            countries: previous,
            source: Some(before),
        });
    }
    let packs = load(cache)?;
    let after = describe(cache)?;
    if before != after
        || packs.id != before.id
        || packs
            .publication
            .as_ref()
            .is_none_or(|p| p.tag != before.tag || p.published_at != before.published_at)
    {
        return Err(Error::Config("rule source changed during load"));
    }
    let version = previous.as_ref().map(|p| p.version());
    let countries = from_packs(&packs, version.as_deref())?.or(previous);
    Ok(Prepared {
        countries,
        source: Some(after),
    })
}
struct PgrCountries {
    index: CountryIndex,
    version: String,
    published_at: u64,
}
fn now() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Config("system clock"))?
        .as_secs())
}
fn current(published_at: u64, now: u64) -> bool {
    published_at <= now.saturating_add(86400) && now.saturating_sub(published_at) <= MAX_AGE
}
pub(super) fn from_packs(
    packs: &Packs,
    previous: Option<&str>,
) -> Result<Option<Arc<dyn Countries>>> {
    let publication = packs
        .publication
        .as_ref()
        .ok_or(Error::Config("PGR publication required; run rules update"))?;
    if !current(publication.published_at, now()?) {
        return Err(Error::Config("PGR publication expired or from the future"));
    }
    let version = format!("pgr:{}:{}", packs.id, publication.published_at);
    if previous == Some(version.as_str()) {
        return Ok(None);
    }
    Ok(Some(Arc::new(PgrCountries {
        index: CountryIndex::from_catalog(&packs.ip)?,
        version,
        published_at: publication.published_at,
    })))
}
impl Countries for PgrCountries {
    fn country(&self, ip: IpAddr) -> Country {
        if now().is_ok_and(|now| current(self.published_at, now)) {
            self.index.country(ip)
        } else {
            Country::Unknown
        }
    }
    fn version(&self) -> String {
        self.version.clone()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_age_does_not_become_unlimited_after_startup() {
        assert!(current(1, MAX_AGE + 1));
        assert!(!current(1, MAX_AGE + 2));
        assert!(!current(86402, 1));
        assert!(current(86401, 1));
    }
}
#[cfg(test)]
mod cache_tests;
