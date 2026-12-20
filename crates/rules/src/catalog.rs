//! Indexed category container. Unselected categories stay in compact encoded form.
use super::*;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
pub const MAX_CATALOG: usize = 32 * 1024 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Sites,
    Ip,
}
#[derive(Default)]
pub struct Group {
    pub document: Document,
    pub includes: Vec<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    offset: usize,
    length: usize,
    includes: Vec<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    metadata: Metadata,
    entries: Vec<Entry>,
}
pub struct Catalog {
    pub kind: Kind,
    index: Index,
    data: Bytes,
    body: usize,
}
pub fn compile(kind: Kind, metadata: Metadata, groups: BTreeMap<String, Group>) -> Result<Vec<u8>> {
    if groups.is_empty() || groups.len() > 8192 {
        return Err(Error::Invalid("catalog group count"));
    }
    let mut entries = Vec::new();
    let mut body = Vec::new();
    for (name, group) in groups {
        if !valid_name(&name) || group.includes.len() > 2048 {
            return Err(Error::Invalid("catalog group"));
        }
        check_kind(kind, &group.document)?;
        let bytes = if group.document.is_empty() {
            vec![]
        } else {
            group.document.compile()?
        };
        entries.push(Entry {
            name,
            offset: body.len(),
            length: bytes.len(),
            includes: group.includes,
        });
        body.extend_from_slice(&bytes);
        if body.len() > MAX_CATALOG {
            return Err(Error::Invalid("catalog too large"));
        }
    }
    let index = serde_json::to_vec(&Index { metadata, entries })
        .map_err(|_| Error::Invalid("catalog index"))?;
    if index.len() > 2 * 1024 * 1024 || body.len() + index.len() + 52 > MAX_CATALOG {
        return Err(Error::Invalid("catalog too large"));
    }
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"PGC1\0\x01");
    bytes.push(if kind == Kind::Sites { 1 } else { 2 });
    bytes.push(0);
    bytes.extend_from_slice(&(index.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&0u32.to_be_bytes());
    let mut hash = Sha256::new();
    hash.update(&bytes);
    hash.update(&index);
    hash.update(&body);
    bytes.extend_from_slice(&hash.finalize());
    bytes.extend_from_slice(&index);
    bytes.extend_from_slice(&body);
    Catalog::decode(bytes.clone())?;
    Ok(bytes)
}
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_@!".contains(&b))
}
fn check_kind(kind: Kind, doc: &Document) -> Result<()> {
    if (kind == Kind::Sites && !doc.cidrs.is_empty())
        || (kind == Kind::Ip && doc.len() != doc.cidrs.len())
    {
        return Err(Error::Invalid("catalog record kind"));
    }
    Ok(())
}
impl Catalog {
    pub fn decode(bytes: Vec<u8>) -> Result<Self> {
        Self::decode_bytes(Bytes::from(bytes))
    }
    /// Immutable program assets can be indexed without a second heap copy.
    pub fn decode_static(bytes: &'static [u8]) -> Result<Self> {
        Self::decode_bytes(Bytes::from_static(bytes))
    }
    fn decode_bytes(bytes: Bytes) -> Result<Self> {
        if bytes.len() < 52
            || bytes.len() > MAX_CATALOG
            || &bytes[..6] != b"PGC1\0\x01"
            || bytes[7] != 0
            || bytes[16..20] != [0; 4]
        {
            return Err(Error::Invalid("catalog header"));
        }
        let kind = match bytes[6] {
            1 => Kind::Sites,
            2 => Kind::Ip,
            _ => return Err(Error::Invalid("catalog kind")),
        };
        let size = |at| u32::from_be_bytes(bytes[at..at + 4].try_into().expect("header")) as usize;
        let (index_len, body_len) = (size(8), size(12));
        if index_len > 2 * 1024 * 1024
            || body_len > MAX_CATALOG
            || 52 + index_len + body_len != bytes.len()
        {
            return Err(Error::Invalid("catalog bounds"));
        }
        let mut hash = Sha256::new();
        hash.update(&bytes[..20]);
        hash.update(&bytes[52..]);
        if hash.finalize().as_slice() != &bytes[20..52] {
            return Err(Error::Invalid("catalog checksum"));
        }
        let index: Index = serde_json::from_slice(&bytes[52..52 + index_len])
            .map_err(|_| Error::Invalid("catalog index"))?;
        if index.entries.is_empty() || index.entries.len() > 8192 {
            return Err(Error::Invalid("catalog group count"));
        }
        let mut end = 0;
        let mut previous = "";
        for e in &index.entries {
            if !valid_name(&e.name)
                || e.name.as_str() <= previous
                || e.offset != end
                || e.length > MAX_BYTES
                || e.includes.len() > 2048
            {
                return Err(Error::Invalid("catalog entry"));
            }
            end = end
                .checked_add(e.length)
                .ok_or(Error::Invalid("catalog overflow"))?;
            previous = &e.name;
        }
        if end != body_len {
            return Err(Error::Invalid("catalog layout"));
        }
        let book = Self {
            kind,
            index,
            data: bytes,
            body: 52 + index_len,
        };
        let mut heights = BTreeMap::new();
        for e in &book.index.entries {
            for include in &e.includes {
                if book.entry(include).is_none() {
                    return Err(Error::Invalid("catalog missing dependency"));
                }
            }
            book.height(&e.name, &mut heights, &mut BTreeSet::new(), 0)?;
        }
        Ok(book)
    }
    fn entry(&self, name: &str) -> Option<&Entry> {
        self.index
            .entries
            .binary_search_by(|e| e.name.as_str().cmp(name))
            .ok()
            .map(|i| &self.index.entries[i])
    }
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.index.entries.iter().map(|e| e.name.as_str())
    }
    pub fn metadata(&self) -> &Metadata {
        &self.index.metadata
    }
    pub fn encoded_bytes(&self) -> usize {
        self.data.len()
    }
    pub fn encoded(&self) -> Bytes {
        self.data.clone()
    }
    pub fn contains(&self, name: &str) -> bool {
        self.entry(name).is_some()
    }
    fn height(
        &self,
        name: &str,
        done: &mut BTreeMap<String, usize>,
        active: &mut BTreeSet<String>,
        depth: usize,
    ) -> Result<usize> {
        if depth > 64 {
            return Err(Error::Invalid("catalog dependency depth"));
        }
        if let Some(height) = done.get(name) {
            return Ok(*height);
        }
        if !active.insert(name.into()) {
            return Err(Error::Invalid("catalog dependency cycle"));
        }
        let e = self.entry(name).ok_or(Error::Invalid("unknown category"))?;
        let mut height = 0;
        for dep in &e.includes {
            height = height.max(1 + self.height(dep, done, active, depth + 1)?);
        }
        if height > 64 {
            return Err(Error::Invalid("catalog dependency depth"));
        }
        active.remove(name);
        done.insert(name.into(), height);
        Ok(height)
    }
    fn visit(
        &self,
        name: &str,
        done: &mut BTreeSet<String>,
        active: &mut BTreeSet<String>,
        depth: usize,
    ) -> Result<()> {
        if done.contains(name) {
            return Ok(());
        }
        if depth > 64 || !active.insert(name.into()) {
            return Err(Error::Invalid("catalog dependency cycle/depth"));
        }
        let e = self.entry(name).ok_or(Error::Invalid("unknown category"))?;
        for dep in &e.includes {
            self.visit(dep, done, active, depth + 1)?;
        }
        active.remove(name);
        done.insert(name.into());
        Ok(())
    }
    pub fn document(&self, name: &str) -> Result<Document> {
        let mut names = BTreeSet::new();
        self.visit(name, &mut names, &mut BTreeSet::new(), 0)?;
        let mut doc = Document::default();
        doc.metadata.name = name.into();
        for name in names {
            let e = self.entry(&name).expect("validated category");
            if e.length == 0 {
                continue;
            }
            let part =
                Document::parse(&self.data[self.body + e.offset..self.body + e.offset + e.length])?;
            check_kind(self.kind, &part)?;
            doc.domains.extend(part.domains);
            doc.suffixes.extend(part.suffixes);
            doc.cidrs.extend(part.cidrs);
            doc.keywords.extend(part.keywords);
            doc.regexes.extend(part.regexes);
            if doc.len() > MAX_ENTRIES {
                return Err(Error::Invalid("category expansion limit"));
            }
        }
        // Empty filtered categories legitimately match nothing.
        if !doc.is_empty() {
            doc.normalize()?;
        }
        Ok(doc)
    }
}

#[cfg(test)]
mod borrowed_storage_tests {
    use super::*;
    #[test]
    fn embedded_catalog_borrows_validated_bytes_and_owned_catalog_keeps_its_storage() {
        static DATA: &[u8] = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/rules/sites.pgr"
        ));
        let borrowed = Catalog::decode_static(DATA).expect("embedded catalog");
        let owned = Catalog::decode(DATA.to_vec()).expect("owned catalog");
        assert_eq!(borrowed.encoded().as_ptr(), DATA.as_ptr());
        assert_ne!(owned.encoded().as_ptr(), DATA.as_ptr());
        assert_eq!(borrowed.encoded(), owned.encoded());
        assert_eq!(
            borrowed.names().collect::<Vec<_>>(),
            owned.names().collect::<Vec<_>>()
        );
        assert_eq!(
            borrowed.document("cn").expect("category").len(),
            owned.document("cn").expect("category").len()
        );
    }
}
