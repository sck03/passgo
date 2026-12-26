//! A single catalogue for native controls, snapshots and offline editors.
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};

#[derive(Clone, Serialize, Deserialize)]
pub struct ProtocolView {
    pub key: String,
    pub label: String,
    pub resume: bool,
    pub repair: bool,
    pub bounded_age: bool,
}
pub type ProtocolCatalog = Arc<Vec<ProtocolView>>;
pub fn protocol_catalog() -> ProtocolCatalog {
    static CATALOG: LazyLock<ProtocolCatalog> = LazyLock::new(|| {
        Arc::new(
            passgo_protocol::registry::DESCRIPTORS
                .iter()
                .map(|descriptor| ProtocolView {
                    key: descriptor.key.into(),
                    label: descriptor.label.into(),
                    resume: descriptor.resume,
                    repair: descriptor.repair,
                    bounded_age: descriptor.bounded_age,
                })
                .collect(),
        )
    });
    CATALOG.clone()
}
pub fn protocol_labels() -> Vec<&'static str> {
    passgo_protocol::registry::DESCRIPTORS
        .iter()
        .map(|d| d.label)
        .collect()
}
pub fn protocol_key(index: usize) -> Option<&'static str> {
    passgo_protocol::registry::DESCRIPTORS
        .get(index)
        .map(|d| d.key)
}
