//! Bounded DNS answer ownership validation, independent of sockets and retries.
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn name(data: &[u8], at: &mut usize) -> io::Result<String> {
    let mut pos = *at;
    let mut end = None;
    let mut result = String::new();
    let mut jumps = 0;
    loop {
        let n = *data.get(pos).ok_or_else(invalid)? as usize;
        if n & 0xc0 == 0xc0 {
            let low = *data.get(pos + 1).ok_or_else(invalid)? as usize;
            let target = ((n & 63) << 8) | low;
            jumps += 1;
            if target < 12 || target >= pos || jumps > 16 {
                return Err(invalid());
            }
            end.get_or_insert(pos + 2);
            pos = target;
            continue;
        }
        pos += 1;
        if n == 0 {
            *at = end.unwrap_or(pos);
            return Ok(result);
        }
        if n > 63 {
            return Err(invalid());
        }
        let label = data.get(pos..pos + n).ok_or_else(invalid)?;
        if label.iter().any(|c| !c.is_ascii_graphic() || *c == b'.') {
            return Err(invalid());
        }
        if !result.is_empty() {
            result.push('.');
        }
        for &c in label {
            result.push(c.to_ascii_lowercase() as char);
        }
        if result.len() > 253 {
            return Err(invalid());
        }
        pos += n;
    }
}
pub(super) fn addresses(data: &[u8], question_end: usize, kind: u16) -> io::Result<Vec<IpAddr>> {
    let count = |at| u16::from_be_bytes([data[at], data[at + 1]]) as usize;
    let answers = count(6);
    let total = answers + count(8) + count(10);
    if answers > 64 || total > 128 {
        return Err(invalid());
    }
    let mut q = 12;
    let mut current = name(data, &mut q)?;
    if q + 4 != question_end {
        return Err(invalid());
    }
    let mut at = question_end;
    let mut aliases = Vec::new();
    let mut addresses = Vec::new();
    for index in 0..total {
        let owner = name(data, &mut at)?;
        let fields = data.get(at..at + 10).ok_or_else(invalid)?;
        let typ = u16::from_be_bytes([fields[0], fields[1]]);
        let class = u16::from_be_bytes([fields[2], fields[3]]);
        let size = u16::from_be_bytes([fields[8], fields[9]]) as usize;
        at += 10;
        let body = data.get(at..at + size).ok_or_else(invalid)?;
        if index < answers && class == 1 {
            if typ == 5 {
                let mut end = at;
                let target = name(data, &mut end)?;
                if end != at + size || target.is_empty() {
                    return Err(invalid());
                }
                aliases.push((owner, target));
            } else if typ == kind {
                let ip = match (typ, size) {
                    (1, 4) => IpAddr::V4(Ipv4Addr::new(body[0], body[1], body[2], body[3])),
                    (28, 16) => IpAddr::V6(Ipv6Addr::from(
                        <[u8; 16]>::try_from(body).map_err(|_| invalid())?,
                    )),
                    _ => return Err(invalid()),
                };
                addresses.push((owner, ip));
            }
        }
        at += size;
    }
    if at != data.len() {
        return Err(invalid());
    }
    let mut visited = Vec::new();
    for _ in 0..=16 {
        if visited.contains(&current) {
            return Err(invalid());
        }
        visited.push(current.clone());
        let mut next = aliases
            .iter()
            .filter(|(owner, _)| owner == &current)
            .map(|(_, target)| target);
        if let Some(target) = next.next() {
            if next.any(|other| other != target)
                || addresses.iter().any(|(owner, _)| owner == &current)
            {
                return Err(invalid());
            }
            current = target.clone();
        } else {
            return Ok(addresses
                .into_iter()
                .filter_map(|(owner, ip)| (owner == current).then_some(ip))
                .collect());
        }
    }
    Err(invalid())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn encoded(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for part in name.split('.') {
            out.push(part.len() as u8);
            out.extend_from_slice(part.as_bytes());
        }
        out.push(0);
        out
    }
    fn reply(records: &[(&str, u16, Vec<u8>)]) -> (Vec<u8>, usize) {
        let mut b = vec![0, 1, 0x81, 0x80, 0, 1, 0, records.len() as u8, 0, 0, 0, 0];
        b.extend(encoded("query.test"));
        b.extend([0, 1, 0, 1]);
        let end = b.len();
        for (owner, kind, value) in records {
            b.extend(encoded(owner));
            b.extend(kind.to_be_bytes());
            b.extend([0, 1, 0, 0, 0, 30]);
            b.extend((value.len() as u16).to_be_bytes());
            b.extend(value);
        }
        (b, end)
    }
    #[test]
    fn ownership_aliases_and_compression_are_bounded() {
        let ip = vec![127, 0, 0, 1];
        let (b, end) = reply(&[("unrelated.test", 1, ip.clone())]);
        assert!(
            addresses(&b, end, 1)
                .expect("valid unrelated answer")
                .is_empty()
        );
        let (b, end) = reply(&[
            ("final.test", 1, ip.clone()),
            ("query.test", 5, encoded("Alias.Test")),
            ("alias.test", 5, encoded("final.test")),
        ]);
        assert_eq!(
            addresses(&b, end, 1).expect("chain"),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
        );
        for records in [
            vec![("query.test", 5, encoded("query.test"))],
            vec![
                ("query.test", 5, encoded("one.test")),
                ("query.test", 5, encoded("two.test")),
            ],
            vec![("query.test", 5, vec![0xc0, 0])],
            vec![("query.test", 5, vec![0xc0, 255])],
            vec![("query.test", 5, [encoded("one.test"), vec![0]].concat())],
        ] {
            let (b, end) = reply(&records);
            assert!(addresses(&b, end, 1).is_err());
        }
        let (b, end) = reply(&[("query.test", 1, ip)]);
        for size in end..b.len() {
            assert!(addresses(&b[..size], end, 1).is_err());
        }
    }
}
