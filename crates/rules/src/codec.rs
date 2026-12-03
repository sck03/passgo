use super::*;
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr};
const HEADER: usize = 52;
const MAX_META: usize = 65_536;
pub fn encode(mut doc: Document) -> Result<Vec<u8>> {
    doc.normalize()?;
    let metadata = serde_json::to_vec(&doc.metadata).map_err(|_| Error::Invalid("metadata"))?;
    if metadata.len() > MAX_META {
        return Err(Error::Invalid("metadata too large"));
    }
    let mut body = Vec::new();
    for (tag, names) in [(1, &doc.domains), (2, &doc.suffixes)] {
        let mut names: Vec<Vec<u8>> = names.iter().map(|s| s.bytes().rev().collect()).collect();
        names.sort_unstable();
        let mut previous: &[u8] = &[];
        for name in &names {
            let common = previous
                .iter()
                .zip(name)
                .take_while(|(a, b)| a == b)
                .count();
            body.push(tag);
            body.extend_from_slice(&[common as u8, (name.len() - common) as u8]);
            body.extend_from_slice(&name[common..]);
            previous = name;
        }
    }
    for n in &doc.cidrs {
        match n {
            IpNet::V4(n) => {
                body.extend_from_slice(&[3, n.prefix_len()]);
                body.extend_from_slice(&n.network().octets());
            }
            IpNet::V6(n) => {
                body.extend_from_slice(&[4, n.prefix_len()]);
                body.extend_from_slice(&n.network().octets());
            }
        }
    }
    for (tag, patterns) in [(5, &doc.keywords), (6, &doc.regexes)] {
        for s in patterns {
            body.push(tag);
            body.extend_from_slice(&(s.len() as u16).to_be_bytes());
            body.extend_from_slice(s.as_bytes());
        }
    }
    if HEADER + metadata.len() + body.len() > MAX_BYTES {
        return Err(Error::Invalid("compiled data too large"));
    }
    let mut out = Vec::with_capacity(HEADER + metadata.len() + body.len());
    out.extend_from_slice(b"PGR1\0\x01\0\x01");
    for n in [metadata.len(), doc.len(), body.len()] {
        out.extend_from_slice(&(n as u32).to_be_bytes());
    }
    let mut digest = Sha256::new();
    digest.update(&out);
    digest.update(&metadata);
    digest.update(&body);
    out.extend_from_slice(&digest.finalize());
    out.extend_from_slice(&metadata);
    out.extend_from_slice(&body);
    Ok(out)
}
pub fn decode(bytes: &[u8]) -> Result<Document> {
    if bytes.len() < HEADER || bytes.len() > MAX_BYTES || &bytes[..8] != b"PGR1\0\x01\0\x01" {
        return Err(Error::Invalid("unsupported PGR header"));
    }
    let n = |at| u32::from_be_bytes(bytes[at..at + 4].try_into().expect("fixed header")) as usize;
    let (meta, count, body) = (n(8), n(12), n(16));
    if meta > MAX_META
        || count == 0
        || count > MAX_ENTRIES
        || body > MAX_BYTES
        || HEADER + meta + body != bytes.len()
    {
        return Err(Error::Invalid("invalid PGR bounds"));
    }
    let mut hash = Sha256::new();
    hash.update(&bytes[..20]);
    hash.update(&bytes[HEADER..]);
    if hash.finalize().as_slice() != &bytes[20..HEADER] {
        return Err(Error::Invalid("PGR checksum mismatch"));
    }
    let metadata = serde_json::from_slice(&bytes[HEADER..HEADER + meta])
        .map_err(|_| Error::Invalid("invalid PGR metadata"))?;
    let mut doc = Document {
        metadata,
        ..Document::default()
    };
    let mut input = &bytes[HEADER + meta..];
    let mut previous = [Vec::<u8>::new(), Vec::<u8>::new()];
    let mut expanded = 0;
    for _ in 0..count {
        let tag = take(&mut input, 1)?[0];
        match tag {
            1 | 2 => {
                let lengths = take(&mut input, 2)?;
                let (common, rest) = (lengths[0] as usize, lengths[1] as usize);
                let prev = &mut previous[(tag - 1) as usize];
                expanded += common + rest;
                if common > prev.len() || rest == 0 || common + rest > 253 || expanded > MAX_BYTES {
                    return Err(Error::Invalid("invalid PGR domain length"));
                }
                let mut name = prev[..common].to_vec();
                name.extend_from_slice(take(&mut input, rest)?);
                if !prev.is_empty() && name <= *prev {
                    return Err(Error::Invalid("unsorted PGR domain"));
                }
                let s = String::from_utf8(name.iter().rev().copied().collect())
                    .map_err(|_| Error::Invalid("PGR domain encoding"))?;
                *prev = name;
                if domain(&s)? != s {
                    return Err(Error::Invalid("noncanonical PGR domain"));
                }
                if tag == 1 {
                    doc.domains.push(s);
                } else {
                    doc.suffixes.push(s);
                }
            }
            3 | 4 => {
                let prefix = take(&mut input, 1)?[0];
                let ip = if tag == 3 {
                    IpAddr::V4(Ipv4Addr::from(
                        <[u8; 4]>::try_from(take(&mut input, 4)?).expect("IPv4"),
                    ))
                } else {
                    IpAddr::V6(Ipv6Addr::from(
                        <[u8; 16]>::try_from(take(&mut input, 16)?).expect("IPv6"),
                    ))
                };
                let net =
                    IpNet::new(ip, prefix).map_err(|_| Error::Invalid("invalid PGR prefix"))?;
                if net != net.trunc() {
                    return Err(Error::Invalid("noncanonical PGR CIDR"));
                }
                doc.cidrs.push(net);
            }
            5 | 6 => {
                let n =
                    u16::from_be_bytes(take(&mut input, 2)?.try_into().expect("length")) as usize;
                if n == 0 || n > 1024 {
                    return Err(Error::Invalid("PGR pattern length"));
                }
                expanded += n;
                if expanded > MAX_BYTES {
                    return Err(Error::Invalid("PGR expansion limit"));
                }
                let s = std::str::from_utf8(take(&mut input, n)?)
                    .map_err(|_| Error::Invalid("PGR pattern encoding"))?
                    .to_string();
                if tag == 5 {
                    doc.keywords.push(s)
                } else {
                    doc.regexes.push(s)
                }
            }
            _ => return Err(Error::Invalid("unknown PGR record")),
        }
    }
    if !input.is_empty() {
        return Err(Error::Invalid("trailing PGR data"));
    }
    doc.normalize()?;
    if doc.len() != count {
        return Err(Error::Invalid("duplicate PGR record"));
    }
    Ok(doc)
}
fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (head, tail) = input
        .split_at_checked(len)
        .ok_or(Error::Invalid("truncated PGR record"))?;
    *input = tail;
    Ok(head)
}
