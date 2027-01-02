//! Independent bounded verification. C reads kernel facts; Rust owns acceptance.
use super::super::Result;
use super::kernel::{self, NftSnapshot, Reader, Specification};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
const COLLECTOR: &str = "/usr/libexec/passgo-network";
pub(super) struct Network {
    state: PathBuf,
    tag: String,
    tun: String,
    links: BTreeMap<String, u32>,
    specification: Specification,
    reader: Option<Reader>,
    helper: PathBuf,
}
// One TUN plus one device per validated UCI entry. Each row consists of an
// IFNAMSIZ-1 name, a space, a decimal u32 ifindex and the line terminator.
const LINK_LIMIT: usize = crate::router::LIST_LIMIT + 1;
pub(super) const LINK_RECORD_BYTES: u64 = (LINK_LIMIT * (15 + 1 + 10 + 1)) as u64;
pub(super) fn links(text: &str) -> Result<BTreeMap<String, u32>> {
    let mut result = BTreeMap::new();
    let mut indices = std::collections::BTreeSet::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 2 || !crate::router::device(fields[0]) || result.len() >= LINK_LIMIT {
            return Err("INTERFACE_CHANGED".into());
        }
        let value = fields[1].parse::<u32>()?;
        if value == 0 || !indices.insert(value) || result.insert(fields[0].into(), value).is_some()
        {
            return Err("INTERFACE_CHANGED".into());
        }
    }
    if result.is_empty() {
        return Err("INTERFACE_CHANGED".into());
    }
    Ok(result)
}
#[derive(Debug)]
struct Changed;
impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("concurrent kernel snapshot")
    }
}
impl std::error::Error for Changed {}
fn retry(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    error.downcast_ref::<Changed>().is_some()
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| matches!(e.raw_os_error(), Some(4 | 11 | 105)))
}
async fn query(
    reader: &mut Reader,
    kind: u16,
    payload: &[u8],
    total: &mut usize,
) -> Result<Vec<Vec<u8>>> {
    let rows = reader.query(kind, payload).await?;
    for row in &rows {
        *total = total
            .checked_add(row.len())
            .ok_or("kernel facts overflow")?;
        if *total > kernel::MAX_ROUND {
            return Err("kernel round exceeds bound".into());
        }
    }
    Ok(rows)
}
fn nft_request(table: &str) -> Vec<u8> {
    let mut body = kernel::payload(1);
    kernel::add_name(&mut body, 1, table);
    body
}
fn generation(rows: &[Vec<u8>]) -> Result<u32> {
    if rows.len() != 1 || rows[0].len() < 4 {
        return Err("invalid nft generation".into());
    }
    let attributes = kernel::attributes(&rows[0][4..])?;
    kernel::attribute_u32(&attributes, 1)
}
async fn snapshot(
    reader: &mut Reader,
    links: &BTreeMap<String, u32>,
    tun: &str,
    specification: &Specification,
) -> Result<NftSnapshot> {
    reader.drain_events()?;
    let epoch = reader.epoch;
    reader.changed = false;
    let mut total = 0;
    let begin = generation(&query(reader, 6, &kernel::payload(1), &mut total).await?)?;
    let mut body = vec![0; 16];
    let interfaces = query(reader, 1, &body, &mut total).await?;
    let mut route_results = Vec::new();
    let mut rule_results = Vec::new();
    for (family, route, rule) in [(2, 2, 4), (10, 3, 5)] {
        body = vec![0; 12];
        body[0] = family;
        route_results.push((family, query(reader, route, &body, &mut total).await?));
        rule_results.push((family, query(reader, rule, &body, &mut total).await?));
    }
    let capture = nft_request("passgo_capture");
    let mut facts = NftSnapshot {
        tables: query(reader, 7, &capture, &mut total).await?,
        chains: query(reader, 8, &capture, &mut total).await?,
        rules: query(reader, 9, &capture, &mut total).await?,
        sets: query(reader, 10, &capture, &mut total).await?,
        ..NftSnapshot::default()
    };
    for name in kernel::set_names(&facts.sets)? {
        let mut request = capture.clone();
        kernel::add_name(&mut request, 2, &name);
        facts
            .elements
            .extend(query(reader, 11, &request, &mut total).await?);
    }
    facts.objects = query(reader, 12, &capture, &mut total).await?;
    let mut forward = nft_request("fw4");
    kernel::add_name(&mut forward, 3, "forward");
    facts.forward_chains = query(reader, 8, &forward, &mut total).await?;
    let mut forward = nft_request("fw4");
    kernel::add_name(&mut forward, 2, "forward");
    facts.forward_rules = query(reader, 9, &forward, &mut total).await?;
    let end = generation(&query(reader, 6, &kernel::payload(1), &mut total).await?)?;
    reader.drain_events()?;
    if begin != end || epoch != reader.epoch {
        return Err(Changed.into());
    }
    kernel::check_links(&interfaces, links).map_err(|_| "INTERFACE_CHANGED")?;
    let index = *links.get(tun).ok_or("INTERFACE_CHANGED")?;
    for (family, rows) in route_results {
        kernel::check_routes(&rows, family, index).map_err(|_| "TUN_ROUTE_MISSING")?;
    }
    for (family, rows) in rule_results {
        kernel::check_rules(&rows, family).map_err(|_| "POLICY_RULE_CHANGED")?;
    }
    specification
        .check(&facts)
        .map_err(|_| "FW4_OR_CAPTURE_RULES_CHANGED")?;
    Ok(facts)
}
impl Network {
    pub(super) fn collector(&mut self, path: PathBuf) {
        self.helper = path;
    }
    pub(super) fn load(state: &Path, _sysfs: &Path) -> Result<Self> {
        let tag = super::read(&state.join("owner"), 64)?.trim().to_owned();
        let tun = super::read(&state.join("tun"), 32)?.trim().to_owned();
        if tag.len() != 39
            || !tag.starts_with("passgo-")
            || !tag[7..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        let links = links(&super::read(&state.join("links"), LINK_RECORD_BYTES)?)?;
        if !crate::router::device(&tun) || !links.contains_key(&tun) {
            return Err("INTERFACE_CHANGED".into());
        }
        let specification: Specification = serde_json::from_str(&super::read(
            &state.join("network.expected"),
            kernel::MAX_SPEC as u64,
        )?)?;
        if specification.version != 1 || specification.owner != tag || specification.tun != tun {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        Ok(Self {
            state: state.into(),
            tag,
            tun,
            links,
            specification,
            reader: None,
            helper: COLLECTOR.into(),
        })
    }
    fn identity(&self) -> Result<()> {
        if super::read(&self.state.join("owner"), 64)?.trim() != self.tag
            || super::read(&self.state.join("tun"), 32)?.trim() != self.tun
        {
            return Err("CAPTURE_OWNERSHIP_CHANGED".into());
        }
        if links(&super::read(&self.state.join("links"), LINK_RECORD_BYTES)?)? != self.links {
            return Err("INTERFACE_CHANGED".into());
        }
        Ok(())
    }
    pub(super) async fn connect(&mut self) -> Result<()> {
        if self.reader.is_none() {
            self.reader = Some(Reader::spawn(&self.helper).await?);
        }
        Ok(())
    }
    pub(super) async fn changed(&mut self) -> Result<()> {
        self.connect().await?;
        self.reader
            .as_mut()
            .ok_or("missing kernel reader")?
            .wait_change()
            .await
    }
    async fn checked(&mut self) -> Result<NftSnapshot> {
        self.identity()?;
        self.connect().await?;
        for _ in 0..3 {
            match snapshot(
                self.reader.as_mut().ok_or("missing kernel reader")?,
                &self.links,
                &self.tun,
                &self.specification,
            )
            .await
            {
                Ok(facts) => {
                    self.identity()?;
                    return Ok(facts);
                }
                Err(error) if retry(error.as_ref()) => continue,
                Err(error) => return Err(error),
            }
        }
        Err("OWNERSHIP_CHECK_TIMEOUT".into())
    }
    pub(super) async fn check(&mut self) -> Result<()> {
        self.checked().await.map(|_| ())
    }
    pub(super) async fn direct_stats(&mut self) -> Option<serde_json::Value> {
        let facts = tokio::time::timeout(super::CHECK_TIMEOUT, self.checked())
            .await
            .ok()?
            .ok()?;
        kernel::counter_stats(&facts.objects).ok()
    }
    pub(super) fn record_failure(&self, reason: &str) {
        let reason = if matches!(
            reason,
            "INTERFACE_CHANGED"
                | "FW4_RULES_CHANGED"
                | "CAPTURE_OWNERSHIP_CHANGED"
                | "TUN_ROUTE_MISSING"
                | "POLICY_RULE_CHANGED"
                | "OWNERSHIP_CHECK_TIMEOUT"
        ) {
            reason
        } else {
            "OWNERSHIP_CHECK_TIMEOUT"
        };
        use std::io::Write;
        let path = self.state.join("last_failure.new");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            if file.write_all(reason.as_bytes()).is_ok() {
                drop(file);
                let _ = std::fs::rename(&path, self.state.join("last_failure"));
            }
            let _ = std::fs::remove_file(path);
        }
    }
}
pub(super) async fn policy() -> Result<()> {
    tokio::time::timeout(super::CHECK_TIMEOUT, async {
        let mut reader = Reader::spawn(COLLECTOR.as_ref()).await?;
        for (family, query) in [(2, 4), (10, 5)] {
            let mut body = vec![0; 12];
            body[0] = family;
            kernel::check_rules(&reader.query(query, &body).await?, family)?;
        }
        Result::<()>::Ok(())
    })
    .await?
}
