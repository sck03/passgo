//! Offline, deterministic rule compilation and indexed matching. No runtime or network.
pub mod catalog;
mod codec;
pub mod country;
mod import;
pub mod upstream;
pub use import::{Format, import};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io::Read, net::IpAddr, path::Path};

pub const MAX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 262_144;
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("rule data: {0}")]
    Invalid(&'static str),
    #[error("rule I/O: {0}")]
    Io(#[from] std::io::Error),
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub sources: Vec<Origin>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub url: String,
    pub revision: String,
    pub sha256: String,
    pub license: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub version: u16,
    #[serde(default)]
    pub metadata: Metadata,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub suffixes: Vec<String>,
    #[serde(default)]
    pub cidrs: Vec<IpNet>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub regexes: Vec<String>,
}
impl Default for Document {
    fn default() -> Self {
        Self {
            version: 1,
            metadata: Metadata::default(),
            domains: vec![],
            suffixes: vec![],
            cidrs: vec![],
            keywords: vec![],
            regexes: vec![],
        }
    }
}
impl Document {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::Invalid("input too large"));
        }
        if bytes.starts_with(b"PGR1") {
            return codec::decode(bytes);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Invalid("UTF-8 required"))?;
        let mut doc: Self = toml::from_str(text).map_err(|_| Error::Invalid("invalid TOML"))?;
        doc.normalize()?;
        Ok(doc)
    }
    pub fn compile(&self) -> Result<Vec<u8>> {
        codec::encode(self.clone())
    }
    pub fn len(&self) -> usize {
        self.domains.len()
            + self.suffixes.len()
            + self.cidrs.len()
            + self.keywords.len()
            + self.regexes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn normalize(&mut self) -> Result<()> {
        if self.version != 1 || self.is_empty() || self.len() > MAX_ENTRIES {
            return Err(Error::Invalid("unsupported version or entry count"));
        }
        if self.metadata.name.len() > 128
            || self.metadata.sources.len() > 32
            || self.metadata.sources.iter().any(|s| {
                s.url.len() > 2048
                    || s.revision.len() > 128
                    || s.license.len() > 128
                    || s.sha256.len() != 64
                    || !s.sha256.bytes().all(|c| c.is_ascii_hexdigit())
            })
        {
            return Err(Error::Invalid("invalid source metadata"));
        }
        for names in [&mut self.domains, &mut self.suffixes] {
            for s in names.iter_mut() {
                *s = domain(s)?;
            }
            names.sort_unstable();
            names.dedup();
        }
        // Compiler-only index: remove descendants already covered by a suffix.
        let suffixes: HashSet<_> = self.suffixes.iter().map(String::as_str).collect();
        let covered = |s: &str, include_self: bool| {
            let mut rest = s;
            if include_self && suffixes.contains(rest) {
                return true;
            }
            while let Some((_, tail)) = rest.split_once('.') {
                if suffixes.contains(tail) {
                    return true;
                }
                rest = tail;
            }
            false
        };
        self.domains.retain(|s| !covered(s, true));
        let retained: Vec<_> = self
            .suffixes
            .iter()
            .filter(|s| !covered(s, false))
            .cloned()
            .collect();
        self.suffixes = retained;
        self.cidrs = IpNet::aggregate(&self.cidrs);
        if self
            .keywords
            .iter()
            .any(|s| s.is_empty() || !s.is_ascii() || s.len() > 253)
            || self.regexes.iter().any(|s| s.is_empty() || s.len() > 1024)
            || self.regexes.len() > 2048
        {
            return Err(Error::Invalid("invalid/oversized pattern rules"));
        }
        self.keywords.sort_unstable();
        self.keywords.dedup();
        self.regexes.sort_unstable();
        self.regexes.dedup();
        Ok(())
    }
}
pub(crate) fn domain(s: &str) -> Result<String> {
    let s = s
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if s.is_empty()
        || s.len() > 253
        || s.parse::<IpAddr>().is_ok()
        || s.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
    {
        return Err(Error::Invalid("invalid domain (use ASCII/IDNA names)"));
    }
    Ok(s)
}
pub fn read(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::Invalid("file too large"));
    }
    Ok(bytes)
}
pub struct RuleSet {
    pub metadata: Metadata,
    domains: Names,
    suffixes: Names,
    v4: Box<[(u32, u32)]>,
    v6: Box<[(u128, u128)]>,
    keywords: Box<[String]>,
    regex: regex::RegexSet,
}
// Contiguous bytes and 32-bit offsets: two allocations instead of one per domain.
struct Names {
    data: Box<[u8]>,
    offsets: Box<[u32]>,
}
impl Names {
    fn new(names: Vec<String>) -> Self {
        let mut names: Vec<Vec<u8>> = names
            .into_iter()
            .map(|s| s.bytes().rev().collect())
            .collect();
        names.sort_unstable();
        let mut data = Vec::with_capacity(names.iter().map(Vec::len).sum());
        let mut offsets = Vec::with_capacity(names.len() + 1);
        for name in names {
            offsets.push(data.len() as u32);
            data.extend_from_slice(&name);
        }
        offsets.push(data.len() as u32);
        Self {
            data: data.into_boxed_slice(),
            offsets: offsets.into_boxed_slice(),
        }
    }
    fn contains(&self, s: &[u8]) -> bool {
        let (mut low, mut high) = (0, self.offsets.len() - 1);
        while low < high {
            let mid = low + (high - low) / 2;
            match self.data[self.offsets[mid] as usize..self.offsets[mid + 1] as usize].cmp(s) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return true,
            }
        }
        false
    }
    fn bytes(&self) -> usize {
        self.data.len() + self.offsets.len() * 4
    }
}
fn contains<T: Ord + Copy>(ranges: &[(T, T)], value: T) -> bool {
    let i = ranges.partition_point(|(start, _)| *start <= value);
    i != 0 && value <= ranges[i - 1].1
}
impl RuleSet {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::from_document(Document::parse(bytes)?)
    }
    pub fn from_document(mut doc: Document) -> Result<Self> {
        if !doc.is_empty() {
            doc.normalize()?;
        }
        let mut v4 = Vec::new();
        let mut v6 = Vec::new();
        for net in doc.cidrs {
            match net {
                IpNet::V4(n) => v4.push((u32::from(n.network()), u32::from(n.broadcast()))),
                IpNet::V6(n) => v6.push((u128::from(n.network()), u128::from(n.broadcast()))),
            }
        }
        v4.sort_unstable();
        v6.sort_unstable();
        let regex = regex::RegexSetBuilder::new(&doc.regexes)
            .size_limit(2 * 1024 * 1024)
            .dfa_size_limit(256 * 1024)
            .build()
            .map_err(|_| Error::Invalid("unsupported/oversized regex set"))?;
        Ok(Self {
            metadata: doc.metadata,
            domains: Names::new(doc.domains),
            suffixes: Names::new(doc.suffixes),
            v4: v4.into_boxed_slice(),
            v6: v6.into_boxed_slice(),
            keywords: doc.keywords.into_boxed_slice(),
            regex,
        })
    }
    /// The caller supplies an already canonical ASCII name; this hot path allocates nothing.
    pub fn matches(&self, host: &str) -> bool {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return self.matches_ip(ip);
        }
        if host.len() > 253 {
            return false;
        }
        let mut reversed = [0u8; 253];
        for (dst, src) in reversed.iter_mut().zip(host.bytes().rev()) {
            *dst = src;
        }
        let reversed = &reversed[..host.len()];
        if self.domains.contains(reversed) {
            return true;
        }
        for end in (0..=reversed.len()).filter(|i| *i == reversed.len() || reversed[*i] == b'.') {
            if self.suffixes.contains(&reversed[..end]) {
                return true;
            }
        }
        self.keywords.iter().any(|s| host.contains(s)) || self.regex.is_match(host)
    }
    pub fn matches_ip(&self, ip: IpAddr) -> bool {
        match ip.to_canonical() {
            IpAddr::V4(ip) => contains(&self.v4, u32::from(ip)),
            IpAddr::V6(ip) => contains(&self.v6, u128::from(ip)),
        }
    }
    /// Exact indexed array payload, excluding allocator overhead and metadata.
    pub fn index_bytes(&self) -> usize {
        self.domains.bytes() + self.suffixes.bytes() + self.v4.len() * 8 + self.v6.len() * 32
    }
}
