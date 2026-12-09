//! Bound YAML expansion during deserialization, before allocating a document tree.
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::{cell::Cell, fmt};
struct Budget {
    nodes: Cell<usize>,
    bytes: Cell<usize>,
}
struct Seed<'a> {
    budget: &'a Budget,
    depth: usize,
}
impl<'de> DeserializeSeed<'de> for Seed<'_> {
    type Value = Value;
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        if self.depth > 24 || self.budget.nodes.get() >= 32768 {
            return Err(de::Error::custom("YAML structure limit"));
        }
        self.budget.nodes.set(self.budget.nodes.get() + 1);
        deserializer.deserialize_any(self)
    }
}
impl Seed<'_> {
    fn child(&self) -> Seed<'_> {
        Seed {
            budget: self.budget,
            depth: self.depth + 1,
        }
    }
    fn string<E: de::Error>(&self, value: &str) -> Result<(), E> {
        let bytes = self.budget.bytes.get().saturating_add(value.len());
        if bytes > 2 * super::MAX_CONFIG {
            return Err(E::custom("YAML expansion limit"));
        }
        self.budget.bytes.set(bytes);
        Ok(())
    }
}
impl<'de> Visitor<'de> for Seed<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("bounded YAML configuration")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Value, E> {
        Err(E::custom("floating-point configuration is unsupported"))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        self.string(v)?;
        Ok(Value::String(v.into()))
    }
    fn visit_string<E: de::Error>(self, v: String) -> Result<Value, E> {
        self.string(&v)?;
        Ok(Value::String(v))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element_seed(self.child())? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut values = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if key.len() > 128 || values.contains_key(&key) {
                return Err(de::Error::custom("duplicate/oversized YAML key"));
            }
            self.string(&key)?;
            values.insert(key, map.next_value_seed(self.child())?);
        }
        Ok(Value::Object(values))
    }
}
pub(super) fn decode(bytes: &[u8]) -> crate::Result<Value> {
    let budget = Budget {
        nodes: Cell::new(0),
        bytes: Cell::new(0),
    };
    Seed {
        budget: &budget,
        depth: 0,
    }
    .deserialize(serde_yaml_ng::Deserializer::from_slice(bytes))
    .map_err(|_| crate::Error::Config("invalid or oversized YAML configuration"))
}

pub(super) fn toml(text: &str) -> crate::Result<Value> {
    let budget = Budget {
        nodes: Cell::new(0),
        bytes: Cell::new(0),
    };
    let de = toml::de::Deserializer::parse(text)
        .map_err(|_| crate::Error::Config("invalid TOML configuration"))?;
    Seed {
        budget: &budget,
        depth: 0,
    }
    .deserialize(de)
    .map_err(|_| crate::Error::Config("invalid or oversized TOML configuration"))
}
