//! A single catalogue for native controls, snapshots and offline editors.
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtocolSelection {
    pub enabled: bool,
    pub selectable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtocolView {
    pub key: String,
    pub label: String,
    pub resume: bool,
    pub repair: bool,
    pub bounded_age: bool,
    pub directional: bool,
    pub fragmented_udp: bool,
    pub profiles: Vec<String>,
    pub description: String,
    /// Only a live snapshot has the configuration required for selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<ProtocolSelection>,
}
pub type ProtocolCatalog = Arc<Vec<ProtocolView>>;
pub fn protocol_catalog() -> ProtocolCatalog {
    static CATALOG: LazyLock<ProtocolCatalog> = LazyLock::new(|| {
        Arc::new(
            passgo_protocol::registry::DESCRIPTORS
                .iter()
                .map(|descriptor| ProtocolView {
                    selection: None,
                    key: descriptor.key.into(),
                    label: descriptor.label.into(),
                    resume: descriptor.resume,
                    repair: descriptor.repair,
                    bounded_age: descriptor.bounded_age,
                    description: descriptor.description().into(),
                    directional: descriptor.directional(),
                    fragmented_udp: descriptor.fragmented_udp(),
                    profiles: descriptor
                        .profiles()
                        .iter()
                        .map(|profile| (*profile).into())
                        .collect(),
                })
                .collect(),
        )
    });
    CATALOG.clone()
}
