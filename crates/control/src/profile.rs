//! Bounded offline editor. Ordinary views omit credentials; explicit backups retain inline tokens.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub mod framing;
pub mod rules;
pub mod transfer;

pub const VERSION: u16 = 1;
pub const MAX_MESSAGE: usize = 65536;

/// Callers canonicalize before hashing, so snapshots never disclose file paths.
pub fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    encode_hex(&Sha256::digest(bytes))
}
pub fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}").expect("string writer");
    }
    out
}
pub fn identity(path: &std::path::Path) -> String {
    digest(path.as_os_str().as_encoded_bytes())
}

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
    Verify {
        revision: String,
    },
    /// Private, inert field overlays; never replayed or applied automatically.
    SaveDraft {
        revision: String,
        values: BTreeMap<String, String>,
    },
    ReadDraft {},
    SaveRuleDraft {
        revision: String,
        rule: RuleDraft,
        values: BTreeMap<String, String>,
    },
    ReadRuleDraft {},
    ClearRuleDraft {},
    ClearDraft {},
    /// Continue a field snapshot at the same file revision.
    InspectPage {
        revision: String,
        offset: usize,
    },
    /// Bounded UTF-8 backup chunks, bound to the source revision and export digest.
    ExportChunk {
        revision: Option<String>,
        offset: usize,
    },
    ImportChunk {
        upload: Option<String>,
        offset: usize,
        total: usize,
        text: String,
    },
    CommitImport {
        upload: String,
        revision: String,
        candidate: String,
    },
    AbortImport {
        upload: String,
    },
    /// Validate a bounded field overlay without writing or changing live state.
    Preview {
        revision: String,
        values: BTreeMap<String, String>,
        #[serde(default)]
        confirm_remove: Vec<String>,
    },
    History {},
    Restore {
        revision: String,
        expected_revision: Option<String>,
    },
    Save {
        revision: String,
        values: BTreeMap<String, String>,
        /// A new file, or None to replace an inactive profile under its owner lock.
        output: Option<String>,
        #[serde(default)]
        confirm_remove: Vec<String>,
    },
    /// Validate the file and display its original fingerprint before confirmation.
    PreviewCa {
        certificate: String,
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
    ClearFakeIpCache {
        revision: String,
    },
    Rules {
        kind: rules::Kind,
        #[serde(default)]
        offset: usize,
    },
    Rule {
        kind: rules::Kind,
        index: Option<usize>,
    },
    Draft {
        revision: String,
        index: Option<usize>,
        kind: rules::Kind,
        document: serde_json::Value,
        #[serde(default)]
        selection: Vec<String>,
        edit: Option<rules::Edit>,
    },
    PutRule {
        revision: String,
        kind: rules::Kind,
        index: Option<usize>,
        document: serde_json::Value,
        output: Option<String>,
    },
    MoveRule {
        revision: String,
        kind: rules::Kind,
        from: usize,
        to: usize,
        output: Option<String>,
    },
    RemoveRule {
        revision: String,
        kind: rules::Kind,
        index: usize,
        output: Option<String>,
    },
    Explain {
        host: String,
        port: u16,
        network: String,
        query_type: Option<String>,
    },
}

impl Action {
    pub fn writes_profile(&self) -> bool {
        matches!(
            self,
            Self::Save { .. }
                | Self::CommitImport { .. }
                | Self::ImportCa { .. }
                | Self::ClearCa { .. }
                | Self::ClearFakeIpCache { .. }
                | Self::Restore {
                    expected_revision: Some(_),
                    ..
                }
                | Self::PutRule { .. }
                | Self::MoveRule { .. }
                | Self::RemoveRule { .. }
        )
    }

    /// Only these operations may borrow the active profile's owner lock.
    pub fn edits_in_place(&self) -> bool {
        matches!(
            self,
            Self::Save { output: None, .. }
                | Self::CommitImport { .. }
                | Self::ImportCa { .. }
                | Self::ClearCa { .. }
                | Self::Restore {
                    expected_revision: Some(_),
                    ..
                }
                | Self::PutRule { output: None, .. }
                | Self::MoveRule { output: None, .. }
                | Self::RemoveRule { output: None, .. }
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuleDraft {
    pub kind: rules::Kind,
    pub index: Option<usize>,
    pub document: serde_json::Value,
    pub selection: Vec<String>,
}
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub group: String,
    pub value: String,
    pub boolean: bool,
    #[serde(default)]
    pub input: String,
    #[serde(default)]
    pub hint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// Stable configuration section; display labels never determine navigation.
    pub section: String,
    /// Sensitive input must never enter persistent draft storage.
    pub sensitive: bool,
    /// Disabling this field removes its section and requires confirmation.
    pub removable: bool,
}
impl Field {
    pub fn with_metadata(mut self) -> Self {
        self.section = self.key.split('.').next().unwrap_or_default().into();
        self.sensitive = self.input == "password";
        self.removable = self.boolean && self.key.ends_with(".enabled");
        self.choices = match self.key.as_str() {
            "transport.congestion" => vec!["cubic", "bbr", "new-reno"],
            "transport.udp_mode" => vec!["auto", "stream-dgram", "native-dgram"],
            key if key.starts_with("nodes.") && key.ends_with(".port_strategy") => {
                vec!["ordered", "random"]
            }
            _ => Vec::new(),
        }
        .into_iter()
        .map(str::to_owned)
        .collect();
        self
    }
}
pub fn removal_sections(fields: &[Field], changes: &BTreeMap<String, String>) -> Vec<String> {
    fields
        .iter()
        .filter(|field| {
            field.removable
                && field.value == "true"
                && changes
                    .get(&field.key)
                    .is_some_and(|value| value == "false")
        })
        .map(|field| field.section.clone())
        .collect()
}
#[derive(Clone, Deserialize, Serialize)]
pub struct Node {
    pub name: String,
    pub private_ca: bool,
}
#[derive(Clone, Deserialize, Serialize)]
pub struct View {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile_id: String,
    /// Explicit offline inspection only; used to verify a daemon's launch endpoint.
    #[serde(default)]
    pub control: Option<String>,
    pub revision: String,
    pub fields: Vec<Field>,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub total: usize,
}
#[derive(Deserialize, Serialize)]
pub struct Response {
    #[serde(default)]
    pub protocol_catalog: crate::ProtocolCatalog,
    pub version: u16,
    pub profile: Option<View>,
    pub error: Option<String>,
    #[serde(default)]
    pub outcome: String,
    /// Human-readable confirmation scope; never implies live application or OS capture.
    #[serde(default)]
    pub notice: String,
    #[serde(default)]
    pub error_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<rules::Page>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<rules::Draft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<serde_json::Value>,
}

impl Response {
    pub fn empty() -> Self {
        Self {
            protocol_catalog: crate::protocol_catalog(),
            version: 1,
            profile: None,
            error: None,
            outcome: "read_only".into(),
            notice: String::new(),
            error_field: None,
            rules: None,
            rule: None,
            explanation: None,
        }
    }
}

pub fn outcome_notice(outcome: &str) -> &'static str {
    match outcome {
        "saved" => {
            "文件已保存；核心尚未应用。下次启动生效，需要重启的监听或接管变更由后台管理器执行；系统接管须另行确认。"
        }
        "draft_saved" => "私有草稿已保存，24 小时内可恢复。未改变配置和运行状态。",
        "draft_cleared" => "磁盘草稿已清除，当前表单与配置保持不变。",
        "not_committed" | "validation_failed" => "未提交；草稿保留，请修正提示后重新预览。",
        "read_failed" => "读取失败；不改变已确认状态与草稿，可再次只读核对。",
        "read_only" => "只读结果；未改变文件、核心或系统接管。",
        _ => "结果未知待核对；保留草稿，使用只读核对或状态刷新，勿重复提交。",
    }
}
