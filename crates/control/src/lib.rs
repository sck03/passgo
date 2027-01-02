//! Versioned local control contract. Never carries credentials or proxy payloads.
mod capabilities;
pub mod diagnostics;
mod protocols;
pub use protocols::{ProtocolCatalog, ProtocolSelection, ProtocolView, protocol_catalog};
#[cfg(feature = "ipc")]
pub mod ipc;
pub mod profile;
pub mod rate;
mod strategy;
mod validation;
pub use capabilities::ingress_capabilities;
use serde::{Deserialize, Serialize};
pub use strategy::{
    AUTO_COST_RATIO, AUTO_LATENCY_TOLERANCE_MS, AUTO_MIN_SAMPLES, AUTO_SAMPLE_TTL_SECS,
    AUTO_SLOW_KIB_PER_SEC, AUTO_TRIAL_KIB_PER_SEC, Strategy, StrategyCatalog, StrategyView,
    selection_explanation, selection_policy, selection_reasons, strategy_catalog,
};
pub use validation::{OperationKind, operation_kind};
pub const VERSION: u16 = 4;
/// Desktop defaults shared by the UI and the server's cross-platform exports.
pub const DESKTOP_WINDOWS_PIPE: &str = r"\\.\pipe\passgo";
pub const DESKTOP_UNIX_SOCKET: &str = "/tmp/passgo-desktop/control.sock";
/// Snapshot summary only. The measurement cache and individual results are independent.
pub const URL_TEST_VIEW_LIMIT: usize = 6;
/// Leave space for recent events, escaped node names and diagnostics in a 64 KiB response.
pub const FLOW_PAGE_SIZE: usize = 10;
/// Explicit endpoint pages reserve additional space for validated local metadata.
pub const FLOW_ENDPOINT_PAGE_SIZE: usize = 7;
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct FlowEndpointView {
    pub host: String,
    pub port: u16,
}
/// Sensitive local details, returned only by an explicit FlowPage request.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct FlowEndpointsView {
    pub target: FlowEndpointView,
    pub source: Option<FlowEndpointView>,
    pub ingress: Option<String>,
    pub network: String,
    /// Actual connected destination socket, only available for core direct flows.
    pub connected_peer: Option<String>,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct FakeIpView {
    pub capacity: usize,
    pub used: Option<usize>,
    pub state: String,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ProbeSampleView {
    #[serde(default)]
    pub source: String,
    pub node: String,
    pub protocol: String,
    pub carrier: String,
    pub age_ms: Option<u64>,
    pub delay_ms: Option<u64>,
    pub fresh: bool,
    pub reason: String,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct UrlTestView {
    pub interval_secs: u64,
    pub tolerance_ms: u64,
    pub samples: Vec<ProbeSampleView>,
    pub total: usize,
    pub busy: bool,
}
/// Shared by local snapshots; encoded as the same JSON object as an owned map.
pub type SharedLabels = std::sync::Arc<std::collections::BTreeMap<String, String>>;
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct FlowView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<FlowEndpointsView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_port: Option<u16>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub download_carrier: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub download_family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_quality: Option<PathQualityView>,
    #[serde(default)]
    pub negotiated_window: Option<usize>,
    #[serde(default)]
    pub selection_reason: String,
    #[serde(default)]
    pub datagrams: Option<DatagramView>,
    /// Business packets, independent of native transport record counters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp: Option<UdpView>,
    #[serde(default)]
    pub negotiated_payload: Option<usize>,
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
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct UdpView {
    pub sent: u64,
    pub received: u64,
    pub dropped: u64,
    pub fair_share_dropped: u64,
    pub stale_dropped: u64,
    pub send_waits: u64,
    pub send_queue_bytes: usize,
    pub reply_queue_bytes: usize,
    pub send_peak_bytes: usize,
    pub reply_peak_bytes: usize,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct DatagramView {
    pub detail: DatagramDetail,
    pub sent: u64,
    /// Matched records/native frames; Mosaic may include fragments and repair symbols.
    /// This is not the number of business packets delivered to the application.
    pub received: u64,
    pub inactive_dropped: u64,
    pub queue_dropped: u64,
    pub too_large: u64,
    pub send_failed: u64,
    pub send_wait_micros: u64,
}
/// Native H3 records and reliable repair traffic, never business UDP packets.
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct DatagramDetail {
    pub enqueued: u64,
    pub byte_dropped: u64,
    pub fair_dropped: u64,
    pub closed_dropped: u64,
    pub repair_dropped: u64,
    pub queued_bytes: usize,
    pub peak_bytes: usize,
    pub max_queue_micros: u64,
    pub needs: u64,
    pub need_bytes: u64,
    pub repair_bytes: u64,
    pub repair_peak_bytes: usize,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct EventView {
    pub id: u64,
    pub flow_id: Option<u64>,
    pub reason: String,
}
impl EventView {
    /// Reason-coded process logging. Routine per-flow success stays in diagnostics.
    pub fn log_level(&self) -> Option<&'static str> {
        let reason = self.reason.split_whitespace().next().unwrap_or("");
        match reason {
            "OPENED" | "COMPLETED" | "CANCELLED" | "CANCEL_REQUESTED" | "UDP_PATH" => None,
            "NETWORK_MONITOR_READY"
            | "NETWORK_CHANGED"
            | "CONFIGURATION_APPLIED"
            | "LIFECYCLE_CHANGED"
            | "PLATFORM_CONFIRMED"
            | "MEMORY_CACHE_RELEASED"
            | "MEMORY_PRESSURE_NORMAL"
            | "SUBSCRIPTION_APPLIED"
            | "RULES_UPDATED"
            | "DNS_CACHE_CLEARED"
            | "ANCHOR_REATTACHED"
            | "FLOW_AFTER_SETUP"
            | "DOWNLOAD_STARTED"
            | "DOWNLOAD_PROGRESS"
            | "DOWNLOAD_COMPLETE" => Some("info"),
            "MEMORY_PRESSURE_APPLIED"
            | "DNS_CAPACITY"
            | "DENIED"
            | "OPEN_DENIED"
            | "LIMIT"
            | "OPEN_LIMIT"
            | "DEVICE_LIMIT"
            | "GLOBAL_LIMIT"
            | "QUEUE_LIMIT"
            | "QUEUE_TIMEOUT"
            | "OPEN_DEVICE_LIMIT"
            | "OPEN_GLOBAL_LIMIT"
            | "OPEN_QUEUE_LIMIT"
            | "OPEN_QUEUE_TIMEOUT"
            | "UDP_QUEUE_DROP"
            | "UDP_APP_DROP"
            | "UDP_TOO_LARGE" => Some("warning"),
            "DOWNLOAD_RETRY" => Some("warning"),
            _ if reason.starts_with("ANCHOR_RECOVERY_") => Some("warning"),
            _ => Some("error"),
        }
    }
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PathQualityView {
    pub rtt_ms: u64,
    pub sent_packets: u64,
    pub lost_packets: u64,
    pub datagram_mtu: u16,
}
pub const PATH_QUALITY_VIEW_LIMIT: usize = 4;
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PathView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_port: Option<u16>,
    pub node: String,
    pub carrier: String,
    pub node_family: String,
    pub native_udp: Option<bool>,
    #[serde(default)]
    pub native_payload: Option<usize>,
    #[serde(default)]
    pub reliable_payload: Option<usize>,
    #[serde(default)]
    pub udp_reason: String,
    pub folio_repair: Option<bool>,
    pub anchor_resume: Option<bool>,
    pub protocols: Vec<String>,
    pub verified_seconds_ago: Option<u64>,
    pub reason: String,
    /// Live QUIC path counters; never an application datagram delivery claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<PathQualityView>,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct BackpressureView {
    /// Display timestamp of an explicit diagnostic observation, never a timeout clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_at: Option<String>,
    /// Actual resident bytes sampled with explicit diagnostics; unknown is omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident_bytes: Option<u64>,
    /// Cumulative local waits, including cancellation; concurrent waits overlap.
    #[serde(default)]
    pub budget_wait_micros: u64,
    #[serde(default)]
    pub transport_send_wait_micros: u64,
    #[serde(default)]
    pub tcp_window_blocked_micros: u64,
    #[serde(default)]
    pub tcp_write_pending_micros: u64,
    #[serde(default)]
    pub tcp_socket_written_bytes: u64,
    #[serde(default)]
    pub tcp_pending_peak_bytes: u64,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct BudgetView {
    pub encoded_data_bytes: u64,
    pub control_bytes: u64,
    pub repair_bytes: u64,
    pub redundancy_bytes: u64,
    pub recovery_control_bytes: u64,
    pub udp_expired_before_send: u64,
    pub optional_send_unconfirmed: u64,
    pub pending_jobs: usize,
    pub wan_bytes: Option<u64>,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct CooldownView {
    pub layer: String,
    pub reason: String,
    pub cooling_scopes: usize,
    pub awaiting_confirmation_scopes: usize,
    pub max_retry_after_ms: u64,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct IngressView {
    /// Rejection events across all ingress paths, including packets whose
    /// transport could not be determined. These are not received UDP totals.
    pub packets: u64,
    /// Bytes attributed to those events, when the size was known.
    pub bytes: u64,
    pub queue_full: u64,
    pub queue_closed: u64,
    pub flow_limit: u64,
    pub dns_limit: u64,
    #[serde(default)]
    pub packet_rejections: std::collections::BTreeMap<String, u64>,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ResourceView {
    #[serde(default)]
    pub pending_used: usize,
    #[serde(default)]
    pub pending_limit: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteResourceView>,
    pub memory: MemoryView,
    #[serde(default)]
    pub capabilities: SharedLabels,
    #[serde(default)]
    pub limits: String,
    #[serde(default)]
    pub udp_ingress: IngressView,
    pub flows_used: usize,
    pub flows_limit: usize,
    pub flow_buffer_used: usize,
    /// Portion of flow_buffer_used owned by active and warm transport connections.
    pub connection_buffer_used: usize,
    pub flow_buffer_limit: usize,
    #[serde(default)]
    pub connections_used: usize,
    #[serde(default)]
    pub streams_per_connection: Option<usize>,
    pub measurements_used: usize,
    pub measurements_limit: usize,
    pub commands_used: usize,
    pub commands_limit: usize,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct FlowCapacity {
    pub global_limit: usize,
    pub global_used: usize,
    pub buffer_used: usize,
    pub buffer_limit: usize,
    pub connection_buffer_used: usize,
    pub pending_limit: usize,
    pub pending_used: usize,
    /// None means no extra quota for this authenticated identity.
    pub device_limit: Option<usize>,
    pub device_used: usize,
    pub device_pending_limit: usize,
    pub device_pending_used: usize,
    pub opening: usize,
    pub tcp: usize,
    pub udp: usize,
    pub detached: usize,
}
impl FlowCapacity {
    pub fn valid(&self) -> bool {
        self.global_limit <= usize::MAX / 16
            && self.global_used <= usize::MAX / 16
            && (self.global_limit == 0 || self.global_used <= self.global_limit)
            && self.buffer_limit <= usize::MAX / 16
            // A lower host estimate stops new grants, but does not revoke live
            // credit or already queued requests. These figures are telemetry.
            && self.buffer_used <= usize::MAX / 16
            && self.connection_buffer_used <= self.buffer_used
            && self.pending_limit <= usize::MAX / 16
            && self.pending_used <= usize::MAX / 16
            && self.device_limit.is_none_or(|n| {
                n > 0
                    && n <= usize::MAX / 16
                    && (self.global_limit == 0 || n <= self.global_limit)
                    && self.device_used <= n
            })
            && self.device_used <= self.global_used
            && self.device_pending_limit <= self.pending_limit
            && self.device_pending_used <= self.pending_used
            && [self.opening, self.tcp, self.udp, self.detached]
                .into_iter()
                .try_fold(0usize, usize::checked_add)
                == Some(self.device_used)
    }
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct RemoteResourceView {
    pub node: String,
    pub carrier: String,
    pub age_ms: u64,
    pub capacity: FlowCapacity,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct MemoryView {
    /// Pool statistics are independent of RSS/PSS and kernel/TLS allocations.
    pub cached_bytes: Option<u64>,
    pub in_use_bytes: u64,
    pub cache_limit_bytes: u64,
    /// Retention is suppressed while stopped or after a platform signal, independently of OS free memory.
    pub retention_suppressed: Option<bool>,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct NodeGroupView {
    pub name: String,
    pub strategy: String,
    pub member_indices: Vec<u8>,
    pub selected_index: Option<u8>,
}
#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Opaque canonical file identity and the exact bytes loaded into this instance.
    #[serde(default)]
    pub profile_id: String,
    #[serde(default)]
    pub active_revision: String,
    #[serde(default)]
    pub pending_revision: Option<String>,
    /// Local process identity; permits a launcher to confirm its own daemon.
    #[serde(default)]
    pub process_id: u32,
    #[serde(default)]
    pub protocol_catalog: ProtocolCatalog,
    pub strategy_catalog: StrategyCatalog,
    /// Explicit diagnostics only; omitted from periodic snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backpressure: Option<BackpressureView>,
    #[serde(default)]
    pub proxy_groups: std::sync::Arc<[NodeGroupView]>,
    #[serde(default)]
    pub selection_reasons: SharedLabels,
    #[serde(default)]
    pub selection_policy: String,
    #[serde(default)]
    pub resources: ResourceView,
    #[serde(default)]
    pub url_test: Option<UrlTestView>,
    /// None on unsupported platforms or while ownership is unconfirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_proxy: Option<bool>,
    /// Sampled application bytes, not WAN throughput. None means no fresh interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_upload_rate: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_download_rate: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fake_ip: Option<FakeIpView>,
    #[serde(default)]
    pub cooldowns: Vec<CooldownView>,
    pub instance: String,
    #[serde(default)]
    pub paths: Vec<PathView>,
    #[serde(default)]
    pub budget: BudgetView,
    #[serde(default)]
    pub egress_managed: bool,
    pub generation: u64,
    pub sequence: u64,
    pub running: bool,
    pub status: String,
    pub nodes: std::sync::Arc<[String]>,
    pub protocol_order: std::sync::Arc<[String]>,
    pub node_strategy: String,
    pub protocol_strategy: String,
    #[serde(default)]
    pub node_family: String,
    pub upload_bytes: u64,
    #[serde(default)]
    pub upload_bytes_per_second: u64,
    pub upload_rates: Vec<rate::DisplayRate>,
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
    pub flows_total: usize,
    pub flows_next: Option<u64>,
    pub flows_after: Option<u64>,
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
    /// Minimal readiness response; no flow list, selector locks or rate sampling.
    Health,
    /// Explicit, read-only comparison with the daemon's saved profile. No file contents returned.
    VerifySavedConfig,
    /// Read cumulative backpressure using the exact observed configuration.
    Diagnostics {
        expected_instance: String,
        expected_generation: u64,
    },
    SystemProxy {
        expected_instance: String,
        expected_generation: u64,
        enabled: bool,
    },
    Snapshot,
    FlowPage {
        expected_instance: String,
        expected_generation: u64,
        after: Option<u64>,
    },
    Watch {
        after_instance: String,
        after_sequence: u64,
    },
    Start {
        expected_instance: String,
        expected_generation: u64,
    },
    Stop {
        expected_instance: String,
        expected_generation: u64,
    },
    Select {
        expected_instance: String,
        expected_generation: u64,
        protocol: String,
        strategy: String,
    },
    SelectGroup {
        expected_instance: String,
        expected_generation: u64,
        group: String,
        member: String,
    },
    SelectNode {
        expected_instance: String,
        expected_generation: u64,
        name: String,
        strategy: String,
    },
    Family {
        expected_instance: String,
        expected_generation: u64,
        family: String,
    },
    UploadLimit {
        expected_instance: String,
        expected_generation: u64,
        bytes_per_second: u64,
    },
    NetworkChanged {
        expected_instance: String,
        expected_generation: u64,
    },
    AdaptiveUpload {
        expected_instance: String,
        expected_generation: u64,
        enabled: bool,
    },
    ReleaseMemory {
        expected_instance: String,
        expected_generation: u64,
    },
    /// Clear positive DNS answers without changing stable Fake-IP mappings or live flows.
    ClearDnsCache {
        expected_instance: String,
        expected_generation: u64,
    },
    CloseFlow {
        expected_instance: String,
        expected_generation: u64,
        flow_id: u64,
    },
    Routing {
        expected_instance: String,
        expected_generation: u64,
        profile: String,
    },
    OutboundMode {
        expected_instance: String,
        expected_generation: u64,
        mode: String,
    },
    TestNode {
        expected_instance: String,
        expected_generation: u64,
        name: String,
        protocol: String,
    },
    UpdateRules {
        expected_instance: String,
        expected_generation: u64,
    },
    UpdateSubscription {
        expected_instance: String,
        expected_generation: u64,
    },
    /// Commit a private, digest-bound local edit without applying it.
    SaveProfile {
        expected_instance: String,
        expected_generation: u64,
        active_revision: String,
        ticket: String,
    },
    RestartFile {
        expected_instance: String,
        expected_generation: u64,
        path: String,
        source_revision: String,
        active_revision: String,
    },
    ApplyFile {
        expected_instance: String,
        expected_generation: u64,
        path: String,
        source_revision: String,
        active_revision: String,
    },
    Apply {
        expected_instance: String,
        expected_generation: u64,
        configuration: String,
    },
}
impl Command {
    /// Read classification shared by native scheduling and core consumers.
    pub fn read_only(&self) -> bool {
        matches!(
            self,
            Self::Health
                | Self::VerifySavedConfig
                | Self::Snapshot
                | Self::Watch { .. }
                | Self::Diagnostics { .. }
                | Self::FlowPage { .. }
        )
    }
    /// Required mutation precondition. A restart must invalidate every old command.
    pub fn precondition(&self) -> Option<(&str, u64)> {
        match self {
            Self::Health | Self::VerifySavedConfig | Self::Snapshot | Self::Watch { .. } => None,
            Self::Start {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::Diagnostics {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::FlowPage {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::SystemProxy {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::Stop {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::Select {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::SelectGroup {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::SelectNode {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::Family {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::UploadLimit {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::NetworkChanged {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::AdaptiveUpload {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::ReleaseMemory {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::ClearDnsCache {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::CloseFlow {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::Routing {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::OutboundMode {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::TestNode {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::UpdateRules {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::UpdateSubscription {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::SaveProfile {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::RestartFile {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::ApplyFile {
                expected_instance,
                expected_generation,
                ..
            }
            | Self::Apply {
                expected_instance,
                expected_generation,
                ..
            } => Some((expected_instance, *expected_generation)),
        }
    }
    pub fn expected_instance(&self) -> Option<&str> {
        self.precondition().map(|(instance, _)| instance)
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_page: Option<FlowPage>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthView>,
}
/// Sensitive endpoint metadata is confined to an explicit, bounded page.
#[derive(Clone, Serialize, Deserialize)]
pub struct FlowPage {
    pub health: HealthView,
    pub flows: Vec<FlowView>,
    pub after: Option<u64>,
    pub next: Option<u64>,
}
impl FlowPage {
    /// Merge only confirmed flow data; a changed core requires a full snapshot.
    pub fn apply_to(self, snapshot: &mut Snapshot) -> bool {
        let health = self.health;
        if !health.same_scope(snapshot) || snapshot.sequence > health.sequence {
            return false;
        }
        snapshot.sequence = health.sequence;
        health.apply_counters(snapshot);
        snapshot.flows = self.flows;
        snapshot.flows_after = self.after;
        snapshot.flows_next = self.next;
        true
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct HealthView {
    pub active_flows: usize,
    pub application_upload_bytes: u64,
    pub application_download_bytes: u64,
    /// The same monotonic sample as Snapshot. Missing while establishing a
    /// baseline, stopped, or after a change of scope or counter discontinuity.
    pub application_upload_rate: Option<u64>,
    pub application_download_rate: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_file_matches: Option<bool>,
    pub instance: String,
    pub generation: u64,
    pub running: bool,
    pub sequence: u64,
    pub network_generation: u64,
}
impl HealthView {
    fn same_scope(&self, snapshot: &Snapshot) -> bool {
        snapshot.instance == self.instance
            && snapshot.generation == self.generation
            && snapshot.network_generation == self.network_generation
            && snapshot.running == self.running
    }
    /// A lightweight observation can only update its exact full baseline.
    pub fn refresh(&self, snapshot: &mut Snapshot) -> Option<bool> {
        if !self.same_scope(snapshot) || snapshot.sequence != self.sequence {
            return None;
        }
        Some(self.apply_counters(snapshot))
    }
    fn apply_counters(&self, snapshot: &mut Snapshot) -> bool {
        let changed = snapshot.application_upload_bytes != self.application_upload_bytes
            || snapshot.application_download_bytes != self.application_download_bytes
            || snapshot.application_upload_rate != self.application_upload_rate
            || snapshot.application_download_rate != self.application_download_rate
            || snapshot.flows_total != self.active_flows;
        snapshot.application_upload_bytes = self.application_upload_bytes;
        snapshot.application_download_bytes = self.application_download_bytes;
        snapshot.application_upload_rate = self.application_upload_rate;
        snapshot.application_download_rate = self.application_download_rate;
        snapshot.flows_total = self.active_flows;
        changed
    }
}
#[derive(Serialize, Deserialize)]
pub struct ProbeView {
    #[serde(default)]
    pub source: String,
    pub node: String,
    pub protocol: String,
    pub carrier: String,
    pub delay_ms: u64,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub age_ms: u64,
}
impl Response {
    pub fn page(flow_page: FlowPage) -> Self {
        Self {
            version: VERSION,
            flow_page: Some(flow_page),
            snapshot: None,
            error: None,
            probe: None,
            health: None,
        }
    }
    pub fn ok(snapshot: Snapshot) -> Self {
        Self {
            version: VERSION,
            flow_page: None,
            snapshot: Some(snapshot),
            error: None,
            probe: None,
            health: None,
        }
    }
    pub fn error(code: &str) -> Self {
        Self {
            version: VERSION,
            flow_page: None,
            snapshot: None,
            error: Some(code.into()),
            probe: None,
            health: None,
        }
    }
}
