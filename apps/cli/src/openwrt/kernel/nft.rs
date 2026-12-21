use super::{
    Result,
    attrs::{self, Attribute},
    invalid,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Value {
    Bytes(String),
    Map(BTreeMap<u16, Value>),
    List(Vec<Value>),
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Object {
    kind: u8,
    attrs: BTreeMap<u16, Value>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::openwrt) struct Specification {
    pub version: u8,
    pub owner: String,
    pub tun: String,
    capture: Vec<Object>,
    forward: Vec<Object>,
}
#[derive(Default, Serialize, Deserialize)]
pub(in crate::openwrt) struct NftSnapshot {
    pub tables: Vec<Vec<u8>>,
    pub chains: Vec<Vec<u8>>,
    pub rules: Vec<Vec<u8>>,
    pub sets: Vec<Vec<u8>>,
    pub elements: Vec<Vec<u8>>,
    pub objects: Vec<Vec<u8>>,
    pub forward_chains: Vec<Vec<u8>>,
    pub forward_rules: Vec<Vec<u8>>,
}
#[derive(Clone, Copy)]
enum Schema {
    Table,
    Chain,
    Hook,
    Rule,
    Expressions,
    Expression,
    ExprData,
    Data,
    Verdict,
    Set,
    Description,
    Object,
    Counter,
    Element,
}
#[derive(Default)]
struct Names {
    sets: BTreeMap<String, String>,
    set_ids: BTreeMap<u32, String>,
    chain_ids: BTreeMap<u32, String>,
}
fn raw(payload: &[u8]) -> Result<Vec<Attribute>> {
    if payload.len() < 4 || payload[0] != 1 || payload[1] != 0 {
        return invalid();
    }
    attrs::parse(&payload[4..])
}
fn string(attrs: &[Attribute], kind: u16) -> Result<String> {
    attrs::name(attrs::required(attrs, kind)?)
}
fn table(attrs: &[Attribute], _kind: u8) -> Result<String> {
    string(attrs, 1)
}
fn zero(data: &[u8]) -> bool {
    data.iter().all(|b| *b == 0)
}
fn register(data: &[u8]) -> Result<Vec<u8>> {
    let value = attrs::be32(data)?;
    let offset = match value {
        0 => u32::MAX,
        1..=4 => (value - 1) * 16,
        8..=23 => (value - 8) * 4,
        _ => return invalid(),
    };
    Ok(offset.to_be_bytes().to_vec())
}
fn map(
    attributes: &[Attribute],
    schema: Schema,
    names: &Names,
    expression: Option<&str>,
    depth: usize,
) -> Result<BTreeMap<u16, Value>> {
    if depth > 16 {
        return invalid();
    }
    let mut result = BTreeMap::new();
    let expr_name = if matches!(schema, Schema::Expression) {
        Some(string(attributes, 1)?)
    } else {
        None
    };
    for attribute in attributes {
        let kind = attribute.kind;
        let data = &attribute.data;
        let skip = match schema {
            Schema::Table => matches!(kind, 3 | 4 | 5 | 7),
            Schema::Chain => matches!(kind, 2 | 6 | 8 | 10),
            Schema::Rule => matches!(kind, 3 | 6 | 8 | 9 | 10 | 11),
            // Transaction ID, padding, handle, backend name and element count.
            // Membership and all unknown/semantic fields remain in the comparison.
            Schema::Set => matches!(kind, 10 | 14 | 16 | 19 | 20),
            Schema::Object => matches!(kind, 5..=7),
            Schema::Counter => matches!(kind, 1..=3),
            Schema::Element => matches!(kind, 5 | 6 | 8),
            Schema::Description => kind == 1,
            _ => false,
        };
        if skip
            || matches!(schema, Schema::ExprData)
                && expression == Some("counter")
                && matches!(kind, 1..=3)
        {
            continue;
        }
        if matches!(schema, Schema::Table) && kind == 2 && zero(data) {
            continue;
        }
        if matches!(schema, Schema::Chain) && kind == 9 {
            let flags = attrs::be32(data)? & !1;
            if flags == 0 {
                continue;
            }
            result.insert(kind, Value::Bytes(hex::encode(flags.to_be_bytes())));
            continue;
        }
        if matches!(schema, Schema::Set) && matches!(kind, 3 | 8 | 11 | 12) && zero(data) {
            continue;
        }
        if matches!(schema, Schema::Element) && kind == 3 && zero(data) {
            continue;
        }
        if matches!(schema, Schema::Verdict) && kind == 3 {
            continue;
        }
        if matches!(schema, Schema::ExprData) && expression == Some("lookup") && kind == 4 {
            continue;
        }
        if matches!(schema, Schema::ExprData) && expression == Some("objref") && kind == 5 {
            continue;
        }
        if matches!(schema, Schema::ExprData)
            && expression == Some("bitwise")
            && kind == 6
            && zero(data)
        {
            continue;
        }
        if matches!(schema, Schema::ExprData)
            && ((expression == Some("lookup") && kind == 5)
                || (expression == Some("nat") && kind == 7))
            && zero(data)
        {
            continue;
        }
        if matches!(schema, Schema::ExprData)
            && expression == Some("nat")
            && matches!(kind, 4 | 6)
            && attrs::field(attributes, kind - 1)? == Some(data.as_slice())
        {
            continue;
        }
        if matches!(schema, Schema::ExprData) && expression == Some("nat") && kind == 7 {
            let implicit = u32::from(attrs::field(attributes, 3)?.is_some())
                | (u32::from(attrs::field(attributes, 5)?.is_some()) * 2);
            let flags = attrs::be32(data)? & !implicit;
            if flags == 0 {
                continue;
            }
            result.insert(kind, Value::Bytes(hex::encode(flags.to_be_bytes())));
            continue;
        }
        let nested = match (schema, kind) {
            (Schema::Chain, 4) => Some(Schema::Hook),
            (Schema::Rule, 4) => Some(Schema::Expressions),
            (Schema::Expression, 2) => Some(Schema::ExprData),
            (Schema::Data, 2) => Some(Schema::Verdict),
            (Schema::Set, 9) => Some(Schema::Description),
            (Schema::Object, 4) => Some(Schema::Counter),
            (Schema::Element, 1 | 2 | 10) => Some(Schema::Data),
            _ => None,
        };
        let nested = if matches!(schema, Schema::ExprData) {
            match expression {
                Some("immediate") if kind == 2 => Some(Schema::Data),
                Some("cmp") if kind == 3 => Some(Schema::Data),
                Some("range") if matches!(kind, 3 | 4) => Some(Schema::Data),
                Some("bitwise") if matches!(kind, 4 | 5 | 7) => Some(Schema::Data),
                _ => nested,
            }
        } else {
            nested
        };
        let value = if let Some(nested) = nested {
            if matches!(nested, Schema::Expressions) {
                let children = attrs::parse(data)?;
                let mut values = Vec::new();
                for child in children {
                    if child.kind != 1 || values.len() >= 256 {
                        return invalid();
                    }
                    values.push(Value::Map(map(
                        &attrs::parse(&child.data)?,
                        Schema::Expression,
                        names,
                        None,
                        depth + 1,
                    )?));
                }
                Value::List(values)
            } else {
                let expr = expr_name.as_deref().or(expression);
                let fields = map(&attrs::parse(data)?, nested, names, expr, depth + 1)?;
                if fields.is_empty() && matches!(nested, Schema::Description | Schema::Counter) {
                    continue;
                }
                Value::Map(fields)
            }
        } else {
            let is_register = matches!(schema, Schema::ExprData)
                && match expression {
                    Some("meta") => matches!(kind, 1 | 3),
                    Some("payload") => matches!(kind, 1 | 5),
                    Some("bitwise") => matches!(kind, 1 | 2 | 8),
                    Some("byteorder") => matches!(kind, 1 | 2),
                    Some("cmp" | "range") => kind == 1,
                    Some("immediate") => kind == 1,
                    Some("lookup") => matches!(kind, 2 | 3),
                    Some("ct") => matches!(kind, 2 | 4),
                    Some("fib") => kind == 1,
                    Some("nat") => matches!(kind, 3..=6),
                    Some("tproxy") => matches!(kind, 2 | 3),
                    Some("redir") => matches!(kind, 1 | 2),
                    Some("objref") => kind == 3,
                    _ => false,
                };
            if matches!(schema, Schema::ExprData) && expression == Some("objref") && kind == 2 {
                let name = data.strip_suffix(&[0]).unwrap_or(data);
                if name.is_empty() || name.len() > 255 || name.contains(&0) {
                    return invalid();
                }
                std::str::from_utf8(name)?;
                let mut name = name.to_vec();
                name.push(0);
                Value::Bytes(hex::encode(name))
            } else if is_register {
                Value::Bytes(hex::encode(register(data)?))
            } else if matches!(schema, Schema::ExprData)
                && ((expression == Some("lookup") && kind == 1)
                    || (expression == Some("objref") && kind == 4))
            {
                let name = attrs::name(data)?;
                let id =
                    attrs::field(attributes, if expression == Some("lookup") { 4 } else { 5 })?
                        .map(attrs::be32)
                        .transpose()?;
                let name = if let Some(id) = id {
                    names.set_ids.get(&id)
                } else {
                    names.sets.get(&name)
                }
                .ok_or("missing referenced kernel set")?;
                let mut bytes = name.as_bytes().to_vec();
                bytes.push(0);
                Value::Bytes(hex::encode(bytes))
            } else {
                Value::Bytes(hex::encode(data))
            }
        };
        if result.insert(kind, value).is_some() {
            return invalid();
        }
    }
    if matches!(schema, Schema::Verdict)
        && !result.contains_key(&2)
        && let Some(id) = attrs::field(attributes, 3)?
    {
        let name = names
            .chain_ids
            .get(&attrs::be32(id)?)
            .ok_or("missing referenced chain")?;
        let mut data = name.as_bytes().to_vec();
        data.push(0);
        result.insert(2, Value::Bytes(hex::encode(data)));
    }
    if matches!(schema, Schema::ExprData)
        && expression == Some("lookup")
        && !result.contains_key(&1)
        && let Some(id) = attrs::field(attributes, 4)?
    {
        let name = names
            .set_ids
            .get(&attrs::be32(id)?)
            .ok_or("missing referenced set")?;
        let mut data = name.as_bytes().to_vec();
        data.push(0);
        result.insert(1, Value::Bytes(hex::encode(data)));
    }
    Ok(result)
}
fn order(objects: &mut [Object]) -> Result<()> {
    let mut ordered = objects
        .iter()
        .cloned()
        .map(|o| Ok((serde_json::to_vec(&o)?, o)))
        .collect::<Result<Vec<_>>>()?;
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    for (target, (_, value)) in objects.iter_mut().zip(ordered) {
        *target = value;
    }
    Ok(())
}
fn own_rule(payload: &[u8], owner: &str) -> Result<bool> {
    let fields = raw(payload)?;
    Ok(attrs::field(&fields, 7)?
        .map(attrs::comment)
        .transpose()?
        .flatten()
        .as_deref()
        == Some(owner))
}
fn build(snapshot: &NftSnapshot, owner: &str, tun: &str) -> Result<Specification> {
    let mut names = Names::default();
    let mut sets = Vec::new();
    let mut element_map: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for payload in &snapshot.elements {
        let fields = raw(payload)?;
        if table(&fields, 11)? != "passgo_capture" {
            continue;
        }
        let name = string(&fields, 2)?;
        let key = if let Some(id) = attrs::field(&fields, 4)? {
            format!("{name}#{}", attrs::be32(id)?)
        } else {
            name
        };
        let children = attrs::parse(attrs::required(&fields, 3)?)?;
        let target = element_map.entry(key).or_default();
        for child in children {
            if child.kind == 0 || target.len() >= 8192 {
                return invalid();
            }
            target.push(Value::Map(map(
                &attrs::parse(&child.data)?,
                Schema::Element,
                &names,
                None,
                0,
            )?));
        }
    }
    for payload in &snapshot.sets {
        let fields = raw(payload)?;
        if table(&fields, 10)? != "passgo_capture" {
            continue;
        }
        let name = string(&fields, 2)?;
        let key = if let Some(id) = attrs::field(&fields, 10)? {
            format!("{name}#{}", attrs::be32(id)?)
        } else {
            name.clone()
        };
        let mut definition = map(&fields, Schema::Set, &names, None, 0)?;
        let mut elements = element_map.remove(&key).unwrap_or_default();
        elements.sort_by_cached_key(|v| serde_json::to_vec(v).unwrap_or_default());
        definition.insert(0x7fff, Value::List(elements));
        let flags = attrs::field(&fields, 3)?
            .map(attrs::be32)
            .transpose()?
            .unwrap_or(0);
        let canonical = if flags & 1 != 0 {
            definition.remove(&2);
            format!(
                "anonymous:{}",
                hex::encode(Sha256::digest(serde_json::to_vec(&definition)?))
            )
        } else {
            name.clone()
        };
        if names.sets.insert(name, canonical.clone()).is_some()
            && attrs::field(&fields, 10)?.is_none()
        {
            return invalid();
        }
        if let Some(id) = attrs::field(&fields, 10)?
            && names.set_ids.insert(attrs::be32(id)?, canonical).is_some()
        {
            return invalid();
        }
        sets.push(Object {
            kind: 9,
            attrs: definition,
        });
    }
    if !element_map.is_empty() {
        return invalid();
    }
    for payload in &snapshot.chains {
        let fields = raw(payload)?;
        if table(&fields, 3)? == "passgo_capture"
            && let Some(id) = attrs::field(&fields, 10)?
        {
            names
                .chain_ids
                .insert(attrs::be32(id)?, string(&fields, 3)?);
        }
    }
    let mut capture = Vec::new();
    let mut tables = 0;
    for payload in &snapshot.tables {
        let fields = raw(payload)?;
        if string(&fields, 1)? != "passgo_capture" {
            continue;
        }
        if attrs::field(&fields, 6)?
            .map(attrs::comment)
            .transpose()?
            .flatten()
            .as_deref()
            != Some(owner)
        {
            return invalid();
        }
        tables += 1;
        capture.push(Object {
            kind: 0,
            attrs: map(&fields, Schema::Table, &names, None, 0)?,
        });
    }
    if tables != 1 {
        return invalid();
    }
    for payload in &snapshot.chains {
        let fields = raw(payload)?;
        if table(&fields, 3)? == "passgo_capture" {
            capture.push(Object {
                kind: 3,
                attrs: map(&fields, Schema::Chain, &names, None, 0)?,
            });
        }
    }
    capture.extend(sets);
    for payload in &snapshot.objects {
        let fields = raw(payload)?;
        if table(&fields, 18)? == "passgo_capture" {
            if attrs::be32(attrs::required(&fields, 3)?)? != 1 {
                return invalid();
            }
            capture.push(Object {
                kind: 18,
                attrs: map(&fields, Schema::Object, &names, None, 0)?,
            });
        }
    }
    order(&mut capture)?;
    // Preserve order within each owned chain; handles never form part of policy.
    let mut rules: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for payload in &snapshot.rules {
        let fields = raw(payload)?;
        if table(&fields, 6)? != "passgo_capture" {
            continue;
        }
        let chain = string(&fields, 2)?;
        rules.entry(chain).or_default().push(Value::Map(map(
            &fields,
            Schema::Rule,
            &names,
            None,
            0,
        )?));
    }
    for (chain, values) in rules {
        capture.push(Object {
            kind: 6,
            attrs: BTreeMap::from([
                (2, Value::Bytes(hex::encode(chain.as_bytes()))),
                (4, Value::List(values)),
            ]),
        });
    }
    let mut forward = Vec::new();
    for payload in &snapshot.forward_rules {
        if !own_rule(payload, owner)? {
            continue;
        }
        let fields = raw(payload)?;
        if table(&fields, 6)? != "fw4" || string(&fields, 2)? != "forward" {
            return invalid();
        }
        forward.push(Object {
            kind: 6,
            attrs: map(&fields, Schema::Rule, &names, None, 0)?,
        });
    }
    if forward.len() != 2 {
        return invalid();
    }
    order(&mut forward)?;
    Ok(Specification {
        version: 1,
        owner: owner.into(),
        tun: tun.into(),
        capture,
        forward,
    })
}
impl Specification {
    #[cfg(test)]
    pub(in crate::openwrt) fn inspect_pair(
        &self,
        snapshot: &NftSnapshot,
        path: &std::path::Path,
    ) -> Result<()> {
        std::fs::write(path.join("expected.json"), serde_json::to_vec(self)?)?;
        std::fs::write(
            path.join("observed.json"),
            serde_json::to_vec(&build(snapshot, &self.owner, &self.tun)?)?,
        )?;
        Ok(())
    }
    pub(in crate::openwrt) fn from_compiler(data: &[u8], owner: &str, tun: &str) -> Result<Self> {
        if data.len() < 10 || &data[..6] != b"PGNT\0\x01" {
            return invalid();
        }
        let mut left = &data[6..];
        let mut snapshot = NftSnapshot::default();
        let mut complete = false;
        while left.len() >= 4 {
            let length = u32::from_be_bytes(left[..4].try_into()?) as usize;
            left = &left[4..];
            if length == 0 {
                complete = left.is_empty();
                break;
            }
            if !(16..=65536).contains(&length) || length > left.len() {
                return invalid();
            }
            let message = &left[..length];
            if u32::from_ne_bytes(message[..4].try_into()?) as usize != length {
                return invalid();
            }
            left = &left[length..];
            let kind = u16::from_ne_bytes(message[4..6].try_into()?);
            if kind >> 8 != 10 {
                continue;
            }
            let payload = message[16..].to_vec();
            match kind & 255 {
                0 => snapshot.tables.push(payload),
                3 => snapshot.chains.push(payload),
                6 => {
                    let fields = raw(&payload)?;
                    if table(&fields, 6)? == "fw4" {
                        snapshot.forward_rules.push(payload);
                    } else {
                        snapshot.rules.push(payload);
                    }
                }
                9 => snapshot.sets.push(payload),
                12 => snapshot.elements.push(payload),
                18 => snapshot.objects.push(payload),
                _ => {}
            }
        }
        if !complete {
            return invalid();
        }
        build(&snapshot, owner, tun)
    }
    pub(in crate::openwrt) fn check(&self, snapshot: &NftSnapshot) -> Result<()> {
        let observed = build(snapshot, &self.owner, &self.tun)?;
        if self != &observed {
            #[cfg(debug_assertions)]
            {
                fn differences(
                    a: &serde_json::Value,
                    b: &serde_json::Value,
                    path: &str,
                    count: &mut usize,
                ) {
                    if *count >= 16 || a == b {
                        return;
                    }
                    match (a, b) {
                        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
                            for key in a
                                .keys()
                                .chain(b.keys())
                                .collect::<std::collections::BTreeSet<_>>()
                            {
                                differences(
                                    a.get(key).unwrap_or(&serde_json::Value::Null),
                                    b.get(key).unwrap_or(&serde_json::Value::Null),
                                    &format!("{path}/{key}"),
                                    count,
                                );
                            }
                        }
                        (serde_json::Value::Array(a), serde_json::Value::Array(b))
                            if a.len() == b.len() =>
                        {
                            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                                differences(a, b, &format!("{path}/{index}"), count);
                            }
                        }
                        _ => {
                            eprintln!("nft specification mismatch at {path}");
                            *count += 1;
                        }
                    }
                }
                differences(
                    &serde_json::to_value(self)?,
                    &serde_json::to_value(&observed)?,
                    "",
                    &mut 0,
                );
            }
            return invalid();
        }
        let mut found = false;
        for payload in &snapshot.forward_chains {
            let fields = raw(payload)?;
            if table(&fields, 3)? == "fw4" && string(&fields, 3)? == "forward" {
                let hook = attrs::parse(attrs::required(&fields, 4)?)?;
                if attrs::be32(attrs::required(&hook, 1)?)? != 2 || string(&fields, 7)? != "filter"
                {
                    return invalid();
                }
                found = true;
            }
        }
        if !found {
            return invalid();
        }
        Ok(())
    }
}
pub(in crate::openwrt) fn set_names(payloads: &[Vec<u8>]) -> Result<Vec<String>> {
    let mut result = Vec::new();
    for payload in payloads {
        let fields = raw(payload)?;
        if string(&fields, 1)? == "passgo_capture" {
            if result.len() >= 256 {
                return invalid();
            }
            result.push(string(&fields, 2)?);
        }
    }
    Ok(result)
}
pub(in crate::openwrt) fn counter_stats(payloads: &[Vec<u8>]) -> Result<serde_json::Value> {
    let mut result = serde_json::Map::new();
    for payload in payloads {
        let fields = raw(payload)?;
        if string(&fields, 1)? != "passgo_capture" {
            continue;
        }
        let name = string(&fields, 2)?;
        let family = match name.as_str() {
            "pg_direct4" => "IPv4",
            "pg_direct6" => "IPv6",
            _ => continue,
        };
        if attrs::be32(attrs::required(&fields, 3)?)? != 1 {
            return invalid();
        }
        let counter = attrs::parse(attrs::required(&fields, 4)?)?;
        let bytes = u64::from_be_bytes(attrs::required(&counter, 1)?.try_into()?);
        let packets = u64::from_be_bytes(attrs::required(&counter, 2)?.try_into()?);
        if result
            .insert(
                family.into(),
                serde_json::json!({"bytes":bytes.to_string(),"packets":packets.to_string()}),
            )
            .is_some()
        {
            return invalid();
        }
    }
    Ok(serde_json::Value::Object(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn attribute(kind: u16, data: &[u8]) -> Attribute {
        Attribute {
            kind,
            data: data.to_vec(),
        }
    }
    fn normalized(expression: &str, fields: &[Attribute]) -> BTreeMap<u16, Value> {
        map(
            fields,
            Schema::ExprData,
            &Names::default(),
            Some(expression),
            0,
        )
        .expect("expression")
    }
    #[test]
    fn object_reference_terminators_and_register_aliases_normalize() {
        assert!(
            normalized("objref", &[attribute(2, b"pg_direct4")])
                == normalized("objref", &[attribute(2, b"pg_direct4\0")])
        );
        assert!(
            normalized("meta", &[attribute(1, &1u32.to_be_bytes())])
                == normalized("meta", &[attribute(1, &8u32.to_be_bytes())])
        );
        assert!(
            normalized("meta", &[attribute(1, &2u32.to_be_bytes())])
                == normalized("meta", &[attribute(1, &12u32.to_be_bytes())])
        );
        assert!(
            normalized("meta", &[attribute(1, &1u32.to_be_bytes())])
                != normalized("meta", &[attribute(1, &9u32.to_be_bytes())])
        );
        assert!(
            map(
                &[attribute(2, b"bad\0name")],
                Schema::ExprData,
                &Names::default(),
                Some("objref"),
                0
            )
            .is_err()
        );
    }
    #[test]
    fn only_known_counter_state_and_nat_defaults_are_removed() {
        assert!(normalized("counter", &[attribute(1, &[1; 8]), attribute(2, &[2; 8])]).is_empty());
        assert!(!normalized("counter", &[attribute(99, &[1])]).is_empty());
        let base = [
            attribute(3, &1u32.to_be_bytes()),
            attribute(5, &2u32.to_be_bytes()),
        ];
        let mut defaults = base.to_vec();
        defaults.extend([
            attribute(4, &1u32.to_be_bytes()),
            attribute(6, &2u32.to_be_bytes()),
            attribute(7, &3u32.to_be_bytes()),
        ]);
        assert!(normalized("nat", &base) == normalized("nat", &defaults));
        defaults.last_mut().expect("flags").data = 7u32.to_be_bytes().to_vec();
        assert!(normalized("nat", &base) != normalized("nat", &defaults));
        assert!(!normalized("lookup", &[attribute(5, &1u32.to_be_bytes())]).is_empty());
    }
    #[test]
    fn semantic_element_fields_and_unknown_fields_are_retained() {
        for kind in [4, 7, 9, 11, 99] {
            let fields = map(
                &[attribute(kind, &[1; 8])],
                Schema::Element,
                &Names::default(),
                None,
                0,
            )
            .expect("element");
            assert!(fields.contains_key(&kind));
        }
    }
    #[test]
    fn set_backend_and_count_do_not_change_policy_or_anonymous_identity() {
        let fields = map(
            &[
                attribute(19, b"hash\0"),
                attribute(20, &12u32.to_be_bytes()),
                attribute(99, &[1]),
            ],
            Schema::Set,
            &Names::default(),
            None,
            0,
        )
        .expect("set");
        assert!(!fields.contains_key(&19));
        assert!(!fields.contains_key(&20));
        assert!(fields.contains_key(&99));
    }
    #[test]
    fn incomplete_or_oversized_compiler_records_are_rejected() {
        for data in [
            b"PGNT\0\x01".to_vec(),
            b"PGNT\0\x01\0\0\0\x10".to_vec(),
            [b"PGNT\0\x01".as_slice(), &65537u32.to_be_bytes()].concat(),
        ] {
            assert!(Specification::from_compiler(&data, "fixture", "pgtest").is_err());
        }
    }
}
