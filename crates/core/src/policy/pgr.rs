use super::{Countries, Country};
use crate::{Error, Result, config::EgressConfig, route::catalogs::Packs};
use passgo_rules::country::CountryIndex;
use std::{
    net::IpAddr,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_AGE: u64 = 183 * 86400;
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
pub(super) fn load(
    config: &EgressConfig,
    previous: Option<&str>,
) -> Result<Option<Arc<dyn Countries>>> {
    let Some(cache) = &config.rule_cache else {
        return Ok(None);
    };
    let packs = Packs::load_current(cache)?;
    from_packs(&packs, previous)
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
