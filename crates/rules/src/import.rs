use super::*;
#[derive(Clone, Copy)]
pub enum Format {
    Toml,
    Dnsmasq,
    Domains,
    Cidr,
}
impl std::str::FromStr for Format {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "toml" => Ok(Self::Toml),
            "dnsmasq" => Ok(Self::Dnsmasq),
            "domains" => Ok(Self::Domains),
            "cidr" => Ok(Self::Cidr),
            _ => Err(Error::Invalid("format: toml/dnsmasq/domains/cidr")),
        }
    }
}
/// Converts data, never imports upstream DNS servers or executable configuration.
pub fn import(bytes: &[u8], format: Format) -> Result<Document> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::Invalid("input too large"));
    }
    if matches!(format, Format::Toml) {
        return Document::parse(bytes);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Invalid("UTF-8 required"))?;
    let mut doc = Document::default();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        match format {
            Format::Dnsmasq => {
                let rule = line
                    .strip_prefix("server=/")
                    .ok_or(Error::Invalid("unsupported dnsmasq line"))?;
                let (name, resolver) = rule
                    .split_once('/')
                    .ok_or(Error::Invalid("invalid dnsmasq line"))?;
                if resolver.parse::<IpAddr>().is_err() {
                    return Err(Error::Invalid("invalid dnsmasq resolver"));
                }
                doc.suffixes.push(domain(name)?);
            }
            Format::Domains => doc.suffixes.push(domain(line)?),
            Format::Cidr => doc.cidrs.push(
                line.parse()
                    .map_err(|_| Error::Invalid("invalid CIDR line"))?,
            ),
            Format::Toml => unreachable!(),
        }
        if doc.len() > MAX_ENTRIES {
            return Err(Error::Invalid("too many imported entries"));
        }
    }
    doc.normalize()?;
    Ok(doc)
}
