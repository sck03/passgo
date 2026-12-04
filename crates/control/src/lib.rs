//! Versioned local control contract. Never carries credentials or proxy payloads.
pub mod ipc;
pub mod profile;
mod strategy;
use serde::{Deserialize, Serialize};
pub use strategy::Strategy;
pub const VERSION: u16 = 1;
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct FlowView {
    pub id: u64,
    pub node: String,
    pub protocol: String,
    pub carrier: String,
    pub mode: String,
    pub node_family: String,
    pub target_family: String,
    #[serde(default)]
    pub application_upload_bytes: u64,
    #[serde(default)]
    pub application_download_bytes: u64,
    #[serde(default)]
    pub configuration_generation: u64,
    #[serde(default)]
    pub network_generation: u64,
}
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct EventView {
    pub id: u64,
    pub flow_id: Option<u64>,
    pub reason: String,
}
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Snapshot {
    pub instance: String,
    pub generation: u64,
    pub sequence: u64,
    pub running: bool,
    pub status: String,
    pub nodes: Vec<String>,
    pub protocol_order: Vec<String>,
    pub node_strategy: String,
    pub protocol_strategy: String,
    #[serde(default)]
    pub node_family: String,
    pub upload_bytes: u64,
    #[serde(default)]
    pub upload_bytes_per_second: u64,
    #[serde(default)]
    pub adaptive_upload: bool,
    #[serde(default)]
    pub bulk_bytes_per_second: u64,
    #[serde(default)]
    pub persistent_configuration: bool,
    #[serde(default)]
    pub network_monitor_active: bool,
    #[serde(default)]
    pub network_generation: u64,
    #[serde(default)]
    pub application_upload_bytes: u64,
    #[serde(default)]
    pub application_download_bytes: u64,
    #[serde(default)]
    pub events: Vec<EventView>,
    pub flows: Vec<FlowView>,
    pub reason: String,
    #[serde(default)]
    pub routing_profile: String,
    #[serde(default)]
    pub outbound_mode: String,
    #[serde(default)]
    pub tun_configured: bool,
    #[serde(default)]
    pub dns_configured: bool,
    #[serde(default)]
    pub rule_set_count: usize,
    #[serde(default)]
    pub cn_rules_ready: bool,
    #[serde(default)]
    pub rule_update_status: String,
    #[serde(default)]
    pub rule_update_running: bool,
    #[serde(default)]
    pub subscription_configured: bool,
    #[serde(default)]
    pub subscription_update_running: bool,
    #[serde(default)]
    pub subscription_update_status: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Snapshot,
    Watch {
        after_sequence: u64,
    },
    Start {
        expected_generation: u64,
    },
    Stop {
        expected_generation: u64,
    },
    Select {
        expected_generation: u64,
        protocol: String,
        strategy: String,
    },
    SelectNode {
        expected_generation: u64,
        name: String,
        strategy: String,
    },
    Family {
        expected_generation: u64,
        family: String,
    },
    UploadLimit {
        expected_generation: u64,
        bytes_per_second: u64,
    },
    NetworkChanged {
        expected_generation: u64,
    },
    AdaptiveUpload {
        expected_generation: u64,
        enabled: bool,
    },
    CloseFlow {
        expected_generation: u64,
        flow_id: u64,
    },
    Routing {
        expected_generation: u64,
        profile: String,
    },
    OutboundMode {
        expected_generation: u64,
        mode: String,
    },
    TestNode {
        expected_generation: u64,
        name: String,
        protocol: String,
    },
    UpdateRules {
        expected_generation: u64,
    },
    UpdateSubscription {
        expected_generation: u64,
    },
    ApplyFile {
        expected_generation: u64,
        path: String,
    },
    Apply {
        expected_generation: u64,
        configuration: String,
    },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u16,
    pub command: Command,
}
#[derive(Serialize, Deserialize)]
pub struct Response {
    pub version: u16,
    pub snapshot: Option<Snapshot>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeView>,
}
#[derive(Serialize, Deserialize)]
pub struct ProbeView {
    pub node: String,
    pub protocol: String,
    pub carrier: String,
    pub delay_ms: u64,
}
impl Response {
    pub fn ok(snapshot: Snapshot) -> Self {
        Self {
            version: VERSION,
            snapshot: Some(snapshot),
            error: None,
            probe: None,
        }
    }
    pub fn error(code: &str) -> Self {
        Self {
            version: VERSION,
            snapshot: None,
            error: Some(code.into()),
            probe: None,
        }
    }
}
