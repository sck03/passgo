//! Bounded, offline profile editor contract; never returns node credentials.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_MESSAGE: usize = 65536;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u16,
    pub action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Inspect {},
    Save {
        revision: String,
        values: BTreeMap<String, String>,
        /// A new file, or None to replace an inactive profile under its owner lock.
        output: Option<String>,
    },
    ImportCa {
        revision: String,
        node: String,
        /// Hex-encoded PEM or DER, limited to 16 KiB before encoding.
        certificate: String,
    },
    ClearCa {
        revision: String,
        node: String,
    },
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub group: String,
    pub value: String,
    pub boolean: bool,
}
#[derive(Clone, Deserialize, Serialize)]
pub struct Node {
    pub name: String,
    pub private_ca: bool,
}
#[derive(Clone, Deserialize, Serialize)]
pub struct View {
    pub revision: String,
    pub fields: Vec<Field>,
    pub nodes: Vec<Node>,
}
#[derive(Deserialize, Serialize)]
pub struct Response {
    pub version: u16,
    pub profile: Option<View>,
    pub error: Option<String>,
}
