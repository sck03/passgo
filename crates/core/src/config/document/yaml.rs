//! Presentation order only. All schema decisions belong to the typed config.
use super::{Result, Value, invalid};
use serde::{Serialize, Serializer, ser::SerializeMap};

// Put the editable fields of a node, group or rule first. The second pass
// emits every other key, including future fields, in its original order.
const SECTIONS: &[&str] = &[
    "listen",
    "control",
    "proxies",
    "proxy-groups",
    "routing",
    "rules",
    "dns",
    "tun",
    "protocols",
    "carriers",
    "node-strategy",
    "protocol-strategy",
    "default-udp-mode",
    "path",
    "family",
    "upload-bytes-per-second",
    "adaptive-upload",
    "resources",
    "url-test",
    "subscription",
    "profile-source",
];
const FIELDS: &[&str] = &[
    "name",
    "type",
    "host",
    "port",
    "ports",
    "protocol-ports",
    "server-name",
    "token-env",
    "token",
    "proxies",
    "selected",
    "match",
    "action",
    "node",
    "protocol",
    "listen",
    "mode",
    "profile",
];

struct Ordered<'a>(&'a Value, &'static [&'static str]);
impl Serialize for Ordered<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(fields) => {
                let mut map = serializer.serialize_map(Some(fields.len()))?;
                for &key in self.1 {
                    if let Some(value) = fields.get(key) {
                        map.serialize_entry(key, &Ordered(value, FIELDS))?;
                    }
                }
                for (key, value) in fields {
                    if !self.1.contains(&key.as_str()) {
                        map.serialize_entry(key, &Ordered(value, FIELDS))?;
                    }
                }
                map.end()
            }
            Value::Array(values) => {
                serializer.collect_seq(values.iter().map(|v| Ordered(v, FIELDS)))
            }
            value => value.serialize(serializer),
        }
    }
}

pub(super) fn render(value: &Value) -> Result<String> {
    serde_yaml_ng::to_string(&Ordered(value, SECTIONS)).map_err(|_| invalid())
}
