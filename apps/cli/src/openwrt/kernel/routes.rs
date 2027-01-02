use super::{Result, attrs, invalid};
use crate::openwrt::interfaces::{IFF_LOOPBACK, IFF_UP};
use std::collections::BTreeMap;
pub(in crate::openwrt) fn check_links(
    payloads: &[Vec<u8>],
    expected: &BTreeMap<String, u32>,
) -> Result<()> {
    let mut found = BTreeMap::new();
    for data in payloads {
        if data.len() < 16 {
            return invalid();
        }
        let index = i32::from_ne_bytes(data[4..8].try_into()?);
        let flags = u32::from_ne_bytes(data[8..12].try_into()?);
        let attributes = attrs::parse(&data[16..])?;
        let name = attrs::name(attrs::required(&attributes, 3)?)?;
        if expected.contains_key(&name)
            && (index <= 0
                || flags & (IFF_LOOPBACK | IFF_UP) != IFF_UP
                || found.insert(name, index as u32).is_some())
        {
            return invalid();
        }
    }
    if &found != expected {
        return invalid();
    }
    Ok(())
}
pub(in crate::openwrt) fn check_routes(payloads: &[Vec<u8>], family: u8, tun: u32) -> Result<()> {
    let mut count = 0;
    for data in payloads {
        if data.len() < 12 {
            return invalid();
        }
        let attributes = attrs::parse(&data[12..])?;
        let table = attrs::field(&attributes, 15)?
            .map(attrs::ne32)
            .transpose()?
            .unwrap_or(data[4] as u32);
        if table != 20391 {
            continue;
        }
        count += 1;
        if count > 1
            || data[0] != family
            || data[1] != 0
            || data[2] != 0
            || data[3] != 0
            || data[5] != 242
            || (data[6] != 253 && !(family == 10 && data[6] == 0))
            || data[7] != 1
            || attrs::ne32(&data[8..12])? != 0
            || attrs::ne32(attrs::required(&attributes, 4)?)? != tun
        {
            return invalid();
        }
        for attribute in attributes {
            match attribute.kind {
                4 | 15 => {}
                1 if attribute.data.iter().all(|b| *b == 0) => {}
                6 if family == 10 && attrs::ne32(&attribute.data)? == 1024 => {}
                20 if family == 10 && attribute.data == [0] => {}
                12 if attribute.data.len() == 32
                    && attribute.data[8..16].iter().all(|b| *b == 0) => {}
                _ => return invalid(),
            }
        }
    }
    if count != 1 {
        return invalid();
    }
    Ok(())
}
pub(in crate::openwrt) fn check_rules(payloads: &[Vec<u8>], family: u8) -> Result<()> {
    let mut count = 0;
    for data in payloads {
        if data.len() < 12 {
            return invalid();
        }
        let attributes = attrs::parse(&data[12..])?;
        let priority = attrs::field(&attributes, 6)?
            .map(attrs::ne32)
            .transpose()?
            .unwrap_or(0);
        if priority != 12010 {
            continue;
        }
        count += 1;
        let table = attrs::field(&attributes, 15)?
            .map(attrs::ne32)
            .transpose()?
            .unwrap_or(data[4] as u32);
        if count > 1
            || data[0] != family
            || data[1] != 0
            || data[2] != 0
            || data[3] != 0
            || data[7] != 1
            || attrs::ne32(&data[8..12])? != 0
            || table != 20391
            || attrs::ne32(attrs::required(&attributes, 10)?)? != 0x39000000
            || attrs::ne32(attrs::required(&attributes, 16)?)? != 0xff000000
            || attrs::required(&attributes, 21)? != [242]
        {
            return invalid();
        }
        for attribute in attributes {
            if !matches!(attribute.kind, 6 | 10 | 15 | 16 | 21)
                && !(attribute.kind == 14 && attrs::ne32(&attribute.data)? == u32::MAX)
            {
                return invalid();
            }
        }
    }
    if count != 1 {
        return invalid();
    }
    Ok(())
}
