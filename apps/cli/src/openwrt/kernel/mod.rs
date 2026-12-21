//! C transports kernel facts; Rust owns decoding, expected policy and acceptance.
mod attrs;
mod nft;
mod reader;
mod routes;
mod specification;
pub(in crate::openwrt) use attrs::parse as attributes;
pub(in crate::openwrt) use nft::{NftSnapshot, Specification};
pub(in crate::openwrt) use reader::Reader;
pub(in crate::openwrt) use routes::{check_links, check_routes, check_rules};
pub(in crate::openwrt) use specification::prepare;
pub(in crate::openwrt) fn attribute_u32(attributes: &[attrs::Attribute], kind: u16) -> Result<u32> {
    attrs::be32(attrs::required(attributes, kind)?)
}
use super::super::Result;
pub(in crate::openwrt) use nft::{counter_stats, set_names};
pub(in crate::openwrt) const MAX_SPEC: usize = 1024 * 1024;
pub(in crate::openwrt) const MAX_ROUND: usize = 2 * 1024 * 1024;
pub(in crate::openwrt) fn invalid<T>() -> Result<T> {
    Err("invalid kernel facts".into())
}
pub(in crate::openwrt) fn payload(family: u8) -> Vec<u8> {
    vec![family, 0, 0, 0]
}
pub(in crate::openwrt) fn add_attr(out: &mut Vec<u8>, kind: u16, data: &[u8]) {
    let length = data.len() + 4;
    out.extend_from_slice(&(length as u16).to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
pub(in crate::openwrt) fn add_name(out: &mut Vec<u8>, kind: u16, name: &str) {
    let mut data = name.as_bytes().to_vec();
    data.push(0);
    add_attr(out, kind, &data);
}
#[cfg(test)]
mod tests;
