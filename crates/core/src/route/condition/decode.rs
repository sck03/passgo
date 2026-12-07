//! Enforce nesting/size limits while deserializing, before recursive allocation.
use super::Condition;
use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use std::{collections::HashSet, fmt};
const FIELDS: &[&str] = &[
    "domain",
    "domain_suffix",
    "domain_keyword",
    "domain_regex",
    "ip_cidr",
    "ip_version",
    "port",
    "port_range",
    "network",
    "rule_set",
    "source_ip_cidr",
    "source_port",
    "ingress",
    "application",
    "process",
    "all",
    "any",
    "not",
];
struct Seed<'a> {
    depth: usize,
    remaining: &'a mut usize,
}
impl<'de> Deserialize<'de> for Condition {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Seed {
            depth: 0,
            remaining: &mut 128,
        }
        .deserialize(d)
    }
}
impl<'de> DeserializeSeed<'de> for Seed<'_> {
    type Value = Condition;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        if self.depth >= 8 || *self.remaining == 0 {
            return Err(de::Error::custom("match exceeds 8 levels or 128 nodes"));
        }
        *self.remaining -= 1;
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for Seed<'_> {
    type Value = Condition;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a bounded match expression")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut condition = Condition::default();
        let mut seen = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom("duplicate match field"));
            }
            match key.as_str() {
                "domain" => condition.domain = map.next_value()?,
                "domain_suffix" => condition.domain_suffix = map.next_value()?,
                "domain_keyword" => condition.domain_keyword = map.next_value()?,
                "domain_regex" => condition.domain_regex = map.next_value()?,
                "ip_cidr" => condition.ip_cidr = map.next_value()?,
                "ip_version" => condition.ip_version = map.next_value()?,
                "port" => condition.port = map.next_value()?,
                "port_range" => condition.port_range = map.next_value()?,
                "network" => condition.network = map.next_value()?,
                "rule_set" => condition.rule_set = map.next_value()?,
                "source_ip_cidr" => condition.source_ip_cidr = map.next_value()?,
                "source_port" => condition.source_port = map.next_value()?,
                "ingress" => condition.ingress = map.next_value()?,
                "application" => condition.application = map.next_value()?,
                "process" => condition.process = map.next_value()?,

                "all" | "any" => {
                    let children = map.next_value_seed(Children(Seed {
                        depth: self.depth + 1,
                        remaining: self.remaining,
                    }))?;
                    if key == "all" {
                        condition.all = children
                    } else {
                        condition.any = children
                    }
                }
                "not" => {
                    condition.not = Some(Box::new(map.next_value_seed(Seed {
                        depth: self.depth + 1,
                        remaining: self.remaining,
                    })?))
                }
                _ => return Err(de::Error::unknown_field(&key, FIELDS)),
            }
        }
        Ok(condition)
    }
}
struct Children<'a>(Seed<'a>);
impl<'de> DeserializeSeed<'de> for Children<'_> {
    type Value = Vec<Condition>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Children<'_> {
    type Value = Vec<Condition>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a bounded list of match expressions")
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        let mut children = Vec::new();
        while let Some(child) = seq.next_element_seed(Seed {
            depth: self.0.depth,
            remaining: self.0.remaining,
        })? {
            children.push(child)
        }
        if children.is_empty() {
            return Err(de::Error::custom("logical groups cannot be empty"));
        }
        Ok(children)
    }
}
