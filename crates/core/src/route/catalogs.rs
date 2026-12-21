use crate::{Error, Result};
use passgo_rules::{
    RuleSet,
    catalog::{Catalog, Kind, MAX_CATALOG},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};
pub struct Packs {
    pub id: String,
    pub publication: Option<super::release::Publication>,
    pub sites: Catalog,
    pub ip: Catalog,
    loaded: Mutex<HashMap<String, Weak<RuleSet>>>,
}
impl Packs {
    pub fn decode(sites: Vec<u8>, ip: Vec<u8>) -> Result<Arc<Self>> {
        let id = pair_id(&sites, &ip);
        let sites = Catalog::decode(sites)?;
        let ip = Catalog::decode(ip)?;
        Self::from_catalogs(id, sites, ip)
    }
    fn from_catalogs(id: String, sites: Catalog, ip: Catalog) -> Result<Arc<Self>> {
        if sites.kind != Kind::Sites || ip.kind != Kind::Ip {
            return Err(Error::Config("rule pack kind mismatch"));
        }
        Ok(Arc::new(Self {
            id,
            publication: None,
            sites,
            ip,
            loaded: Mutex::new(HashMap::new()),
        }))
    }
    pub fn bundled() -> Arc<Self> {
        static PACKS: OnceLock<Arc<Packs>> = OnceLock::new();
        PACKS
            .get_or_init(|| {
                let sites = include_bytes!("../../../../assets/rules/sites.pgr");
                let ip = include_bytes!("../../../../assets/rules/ip.pgr");
                Self::from_catalogs(
                    pair_id(sites, ip),
                    Catalog::decode_static(sites).expect("tested sites pack"),
                    Catalog::decode_static(ip).expect("tested IP pack"),
                )
                .expect("tested bundled rule packs")
            })
            .clone()
    }
    pub fn contains(&self, name: &str) -> bool {
        name == "cn"
            || name
                .strip_prefix("sites:")
                .is_some_and(|n| self.sites.contains(n))
            || name
                .strip_prefix("ip:")
                .is_some_and(|n| self.ip.contains(n))
    }
    pub fn set(&self, name: &str) -> Result<Arc<RuleSet>> {
        if let Some(set) = self
            .loaded
            .lock()
            .expect("category cache")
            .get(name)
            .and_then(Weak::upgrade)
        {
            return Ok(set);
        }
        let doc = if name == "cn" {
            let mut doc = self.sites.document("cn")?;
            doc.cidrs = self.ip.document("cn")?.cidrs;
            doc
        } else if let Some(name) = name.strip_prefix("sites:") {
            self.sites.document(name)?
        } else if let Some(name) = name.strip_prefix("ip:") {
            self.ip.document(name)?
        } else {
            return Err(Error::Config("unknown rule category"));
        };
        let set = Arc::new(RuleSet::from_document(doc)?);
        let mut loaded = self.loaded.lock().expect("category cache");
        loaded.retain(|_, set| set.strong_count() != 0);
        loaded.insert(name.into(), Arc::downgrade(&set));
        Ok(set)
    }
    pub fn load(cache: &Path) -> Result<Arc<Self>> {
        load_pointer(cache, "current").or_else(|_| load_pointer(cache, "previous"))
    }
    /// Authorization never silently rolls back to a previous, less restrictive policy.
    pub fn load_current(cache: &Path) -> Result<Arc<Self>> {
        load_pointer(cache, "current")
    }
    pub fn source_counts(&self) -> (usize, usize) {
        (self.sites.names().count(), self.ip.names().count())
    }
}
pub fn read(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    regular_file(path)?
        .take((MAX_CATALOG + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CATALOG {
        return Err(Error::Config("rule catalog too large"));
    }
    Ok(bytes)
}
fn regular_file(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Open the reparse point itself rather than following an unexpected link.
        options.custom_flags(0x00200000);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::Config("non-regular rule source"));
    }
    Ok(file)
}
pub struct Prepared {
    cache: PathBuf,
    pointer: PathBuf,
    current: PathBuf,
    _lock: std::fs::File,
    created: Option<PathBuf>,
    publication: Option<PathBuf>,
    pub packs: Arc<Packs>,
}
impl Prepared {
    pub fn with_publication(mut self, publication: super::release::Publication) -> Result<Self> {
        publication.validate()?;
        if self.publication.is_some() || Arc::get_mut(&mut self.packs).is_none() {
            return Err(Error::Config("rule publication already prepared/shared"));
        }
        let root = self.cache.join("versions").join(&self.packs.id);
        let mut receipts = vec![root.join("publication.json")];
        if let Ok(current) = read_id(&self.current) {
            receipts.push(
                self.cache
                    .join("versions")
                    .join(current)
                    .join("publication.json"),
            );
        }
        for path in receipts {
            if read_publication(&path)?
                .is_some_and(|old| old.published_at > publication.published_at)
            {
                return Err(Error::Config("rule publication rollback"));
            }
        }
        let temporary = root.join(format!(
            ".publication-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        self.publication = Some(temporary.clone());
        write_new(
            &temporary,
            &serde_json::to_vec(&publication).map_err(|_| Error::Config("rule publication"))?,
        )?;
        Arc::get_mut(&mut self.packs)
            .ok_or(Error::Config("rule publication already shared"))?
            .publication = Some(publication);
        Ok(self)
    }
    pub fn commit(mut self) -> Result<Arc<Packs>> {
        self.publish()?;
        self.prune();
        Ok(self.packs.clone())
    }
    /// Publish prepared disk state. Caller must finish the matching live commit.
    pub(crate) fn publish(&mut self) -> Result<()> {
        // Staging never renews the active receipt. For a new generation the
        // receipt becomes visible only when its current pointer is published.
        if let Some(temporary) = &self.publication {
            std::fs::rename(
                temporary,
                self.cache
                    .join("versions")
                    .join(&self.packs.id)
                    .join("publication.json"),
            )?;
            self.publication = None;
        }
        if let Ok(id) = read_id(&self.current)
            && read_id(&self.pointer).is_ok_and(|next| next == id)
        {
            self.created = None;
            return Ok(());
        }
        let previous = ["current", "previous"].into_iter().find_map(|name| {
            load_pointer(&self.cache, name).ok()?;
            read_id(&self.cache.join(name)).ok()
        });
        if let Some(id) = &previous {
            let temp = write_pointer(&self.cache, id)?;
            let result = std::fs::rename(&temp, self.cache.join("previous"));
            let _ = std::fs::remove_file(temp);
            result?;
        }
        std::fs::rename(&self.pointer, &self.current)?;
        self.created = None;
        Ok(())
    }
    /// Best-effort collection happens after the live state is published, off-runtime.
    pub(crate) fn prune(&self) {
        let previous = read_id(&self.cache.join("previous")).ok();
        // Data is owned in memory, so removing old disk generations cannot
        // invalidate existing connections or a live category index.
        if let Ok(current) = read_id(&self.current)
            && let Ok(entries) = std::fs::read_dir(self.cache.join("versions"))
        {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if valid_id(&name)
                    && name != current
                    && previous.as_ref() != Some(&name)
                    && entry
                        .file_type()
                        .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink())
                {
                    remove_pair(&entry.path());
                }
            }
        }
    }
}
impl Drop for Prepared {
    fn drop(&mut self) {
        if let Some(temporary) = &self.publication {
            let _ = std::fs::remove_file(temporary);
        }
        let _ = std::fs::remove_file(&self.pointer);
        if let Some(root) = &self.created {
            remove_pair(root);
        }
    }
}
pub fn prepare(cache: &Path, sites: &[u8], ip: &[u8]) -> Result<Prepared> {
    let packs = Packs::decode(sites.to_vec(), ip.to_vec())?;
    let versions = cache.join("versions");
    std::fs::create_dir_all(&versions)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache.join("update.lock"))?;
    lock.try_lock()
        .map_err(|_| Error::Config("rule cache busy"))?;
    if let Ok(entries) = std::fs::read_dir(&versions) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if [".staging-", ".damaged-"].into_iter().any(|prefix| {
                name.strip_prefix(prefix)
                    .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            }) {
                remove_pair(&entry.path());
            }
        }
    }
    let id = pair_id(sites, ip);
    let root = versions.join(&id);
    if root.exists() {
        let valid = read(&root.join("sites.pgr")).is_ok_and(|b| b == sites)
            && read(&root.join("ip.pgr")).is_ok_and(|b| b == ip);
        if !valid {
            if !std::fs::symlink_metadata(&root)
                .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
            {
                return Err(Error::Config("rule cache path is not an owned directory"));
            }
            let damaged = versions.join(format!(
                ".damaged-{}",
                hex::encode(rand::random::<[u8; 16]>())
            ));
            std::fs::rename(&root, &damaged)?;
            remove_pair(&damaged);
        }
    }
    let created = (!root.exists()).then(|| root.clone());
    if created.is_some() {
        let stage = versions.join(format!(
            ".staging-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        std::fs::create_dir(&stage)?;
        let result = (|| -> Result<()> {
            for (name, bytes) in [("sites.pgr", sites), ("ip.pgr", ip)] {
                write_new(&stage.join(name), bytes)?;
            }
            std::fs::rename(&stage, &root)?;
            Ok(())
        })();
        remove_pair(&stage);
        result?;
    }
    let pointer = write_pointer(cache, &id)?;
    Ok(Prepared {
        cache: cache.to_path_buf(),
        pointer,
        current: cache.join("current"),
        _lock: lock,
        created,
        publication: None,
        packs,
    })
}
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}
fn write_pointer(cache: &Path, id: &str) -> Result<PathBuf> {
    let pointer = cache.join(format!(
        ".current-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    if let Err(error) = write_new(&pointer, id.as_bytes()) {
        let _ = std::fs::remove_file(&pointer);
        return Err(error);
    }
    Ok(pointer)
}
fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn read_id(path: &Path) -> Result<String> {
    let mut id = String::new();
    regular_file(path)?.take(65).read_to_string(&mut id)?;
    if !valid_id(&id) {
        return Err(Error::Config("invalid rule generation"));
    }
    Ok(id)
}
fn pair_id(sites: &[u8], ip: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(sites);
    hash.update(ip);
    hex::encode(hash.finalize())
}
fn load_pointer(cache: &Path, pointer: &str) -> Result<Arc<Packs>> {
    let id = read_id(&cache.join(pointer))?;
    let root = cache.join("versions").join(&id);
    let sites = read(&root.join("sites.pgr"))?;
    let ip = read(&root.join("ip.pgr"))?;
    if pair_id(&sites, &ip) != id {
        return Err(Error::Config("rule pair checksum mismatch"));
    }
    let mut packs = Packs::decode(sites, ip)?;
    Arc::get_mut(&mut packs)
        .ok_or(Error::Cancelled)?
        .publication = read_publication(&root.join("publication.json"))?;
    Ok(packs)
}
pub(crate) fn read_publication(path: &Path) -> Result<Option<super::release::Publication>> {
    let file = match regular_file(path) {
        Ok(file) => file,
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(Error::Config("rule publication too large"));
    }
    let publication: super::release::Publication =
        serde_json::from_slice(&bytes).map_err(|_| Error::Config("invalid rule publication"))?;
    // Clients may keep using a previously verified routing pack while offline.
    // The server enforces freshness independently on every egress authorization.
    publication.validate_metadata()?;
    Ok(Some(publication))
}
fn remove_pair(root: &Path) {
    // Never recursively remove a configured directory or follow a symlink.
    if std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
        for name in ["sites.pgr", "ip.pgr", "publication.json"] {
            let _ = std::fs::remove_file(root.join(name));
        }
        let _ = std::fs::remove_dir(root);
    }
}
