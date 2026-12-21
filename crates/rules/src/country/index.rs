use crate::{Document, Result};
use std::net::IpAddr;

/// Separate address/prefix arrays keep IPv6 entries at 17 bytes rather than 32.
/// Aggregation removes overlapping ranges before predecessor lookup is used.
pub(super) struct IpIndex {
    v4: Box<[u32]>,
    p4: Box<[u8]>,
    v6: Box<[u128]>,
    p6: Box<[u8]>,
}
impl IpIndex {
    pub(super) fn compile(mut document: Document) -> Result<Self> {
        document.normalize()?;
        let mut v4 = Vec::new();
        let mut v6 = Vec::new();
        for net in document.cidrs {
            match net.network() {
                IpAddr::V4(ip) => v4.push((u32::from(ip), net.prefix_len())),
                IpAddr::V6(ip) => v6.push((u128::from(ip), net.prefix_len())),
            }
        }
        v4.sort_unstable();
        v6.sort_unstable();
        let (v4, p4): (Vec<_>, Vec<_>) = v4.into_iter().unzip();
        let (v6, p6): (Vec<_>, Vec<_>) = v6.into_iter().unzip();
        Ok(Self {
            v4: v4.into_boxed_slice(),
            p4: p4.into_boxed_slice(),
            v6: v6.into_boxed_slice(),
            p6: p6.into_boxed_slice(),
        })
    }
    pub(super) fn matches(&self, ip: IpAddr) -> bool {
        match ip.to_canonical() {
            IpAddr::V4(ip) => {
                let value = u32::from(ip);
                let index = self.v4.partition_point(|start| *start <= value);
                index != 0 && value & mask4(self.p4[index - 1]) == self.v4[index - 1]
            }
            IpAddr::V6(ip) => {
                let value = u128::from(ip);
                let index = self.v6.partition_point(|start| *start <= value);
                index != 0 && value & mask6(self.p6[index - 1]) == self.v6[index - 1]
            }
        }
    }
    pub(super) fn bytes(&self) -> usize {
        self.v4.len() * 5 + self.v6.len() * 17
    }
}
fn mask4(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}
fn mask6(prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    }
}
