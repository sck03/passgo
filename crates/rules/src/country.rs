//! Numeric country authorization from the same PGR catalog used by routing.
use crate::{
    Document, Error, MAX_ENTRIES, Result,
    catalog::{Catalog, Kind},
};
use std::net::IpAddr;
mod index;
use index::IpIndex;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Country {
    China,
    Foreign,
    Unknown,
}
pub struct CountryIndex {
    china: IpIndex,
    foreign: IpIndex,
}
// Accept country/territory categories only, never service or ASN aliases.
const CODES: &str = "ad ae af ag ai al am ao aq ar as at au aw ax az ba bb bd be bf bg bh bi bj bl bm bn bo bq br bs bt bv bw by bz ca cc cd cf cg ch ci ck cl cm co cr cu cv cw cx cy cz de dj dk dm do dz ec ee eg eh er es et fi fj fk fm fo fr ga gb gd ge gf gg gh gi gl gm gn gp gq gr gs gt gu gw gy hk hm hn hr ht hu id ie il im in io iq ir is it je jm jo jp ke kg kh ki km kn kp kr kw ky kz la lb lc li lk lr ls lt lu lv ly ma mc md me mf mg mh mk ml mm mn mo mp mq mr ms mt mu mv mw mx my mz na nc ne nf ng ni nl no np nr nu nz om pa pe pf pg ph pk pl pm pn pr ps pt pw py qa re ro rs ru rw sa sb sc sd se sg sh si sj sk sl sm sn so sr ss st sv sx sy sz tc td tf tg th tj tk tl tm tn to tr tt tv tw tz ua ug um us uy uz va vc ve vg vi vn vu wf ws ye yt za zm zw";
impl CountryIndex {
    pub fn from_catalog(catalog: &Catalog) -> Result<Self> {
        if catalog.kind != Kind::Ip {
            return Err(Error::Invalid("country data must be an IP catalog"));
        }
        let china = catalog.document("cn")?;
        let mut foreign = Document::default();
        let mut total = china.cidrs.len();
        for name in catalog
            .names()
            .filter(|name| CODES.split_ascii_whitespace().any(|code| code == *name))
        {
            let doc = catalog.document(name)?;
            total = total
                .checked_add(doc.cidrs.len())
                .ok_or(Error::Invalid("country index overflow"))?;
            if total > MAX_ENTRIES * 4 {
                return Err(Error::Invalid("country index too large"));
            }
            foreign.cidrs.extend(doc.cidrs);
        }
        for doc in [&china, &foreign] {
            if !doc.cidrs.iter().any(|n| n.addr().is_ipv4())
                || !doc.cidrs.iter().any(|n| n.addr().is_ipv6())
            {
                return Err(Error::Invalid(
                    "country catalog needs known IPv4 and IPv6 ranges",
                ));
            }
        }
        foreign.cidrs = ipnet::IpNet::aggregate(&foreign.cidrs);
        Ok(Self {
            china: IpIndex::compile(china)?,
            foreign: IpIndex::compile(foreign)?,
        })
    }
    pub fn country(&self, ip: IpAddr) -> Country {
        if self.china.matches(ip) {
            Country::China
        } else if self.foreign.matches(ip) {
            Country::Foreign
        } else {
            Country::Unknown
        }
    }
    pub fn index_bytes(&self) -> usize {
        self.china.bytes() + self.foreign.bytes()
    }
}
