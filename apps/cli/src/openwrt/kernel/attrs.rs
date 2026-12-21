use super::{Result, invalid};
#[derive(Clone)]
pub(in crate::openwrt) struct Attribute {
    pub kind: u16,
    pub data: Vec<u8>,
}
pub(in crate::openwrt) fn parse(mut data: &[u8]) -> Result<Vec<Attribute>> {
    let mut result = Vec::new();
    while !data.is_empty() {
        if data.len() < 4 || result.len() >= 4096 {
            return invalid();
        }
        let length = u16::from_ne_bytes(data[..2].try_into()?) as usize;
        let kind = u16::from_ne_bytes(data[2..4].try_into()?) & 0x3fff;
        if length < 4 || length > data.len() {
            return invalid();
        }
        result.push(Attribute {
            kind,
            data: data[4..length].to_vec(),
        });
        let aligned = (length + 3) & !3;
        if aligned > data.len() {
            if length != data.len() {
                return invalid();
            }
            break;
        }
        data = &data[aligned..];
    }
    Ok(result)
}
pub(in crate::openwrt) fn field(attrs: &[Attribute], kind: u16) -> Result<Option<&[u8]>> {
    let mut found = None;
    for a in attrs.iter().filter(|a| a.kind == kind) {
        if found.is_some() {
            return invalid();
        }
        found = Some(a.data.as_slice());
    }
    Ok(found)
}
pub(in crate::openwrt) fn required(attrs: &[Attribute], kind: u16) -> Result<&[u8]> {
    field(attrs, kind)?.ok_or_else(|| "missing kernel attribute".into())
}
pub(in crate::openwrt) fn name(data: &[u8]) -> Result<String> {
    if data.is_empty()
        || data.len() > 256
        || data.last() != Some(&0)
        || data[..data.len() - 1].contains(&0)
    {
        return invalid();
    }
    Ok(std::str::from_utf8(&data[..data.len() - 1])?.into())
}
pub(in crate::openwrt) fn be32(data: &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(data.try_into()?))
}
pub(in crate::openwrt) fn ne32(data: &[u8]) -> Result<u32> {
    Ok(u32::from_ne_bytes(data.try_into()?))
}
pub(in crate::openwrt) fn comment(data: &[u8]) -> Result<Option<String>> {
    let mut left = data;
    let mut result = None;
    while !left.is_empty() {
        if left.len() < 2 {
            return invalid();
        }
        let kind = left[0];
        let length = left[1] as usize;
        if length > left.len() - 2 {
            return invalid();
        }
        if kind == 0 {
            if result.is_some() {
                return invalid();
            }
            result = Some(name(&left[2..2 + length])?);
        }
        left = &left[2 + length..];
    }
    Ok(result)
}
