use serde::{Deserialize, Serialize};
use std::str::FromStr;

pub const AUTO_SAMPLE_TTL_SECS: u64 = 300;
pub const AUTO_MIN_SAMPLES: usize = 5;
pub const AUTO_HOLD_SECS: u64 = 30;
pub const AUTO_COST_RATIO: f64 = 0.8;

pub fn selection_reasons() -> crate::SharedLabels {
    static LABELS: std::sync::LazyLock<crate::SharedLabels> = std::sync::LazyLock::new(|| {
        std::sync::Arc::new(
            [
                "DIRECT_RULE",
                "RULE_PIN",
                "PINNED",
                "ELIGIBLE_ORDER",
                "INSUFFICIENT_SAMPLES",
                "PASSIVE_BOOTSTRAP",
                "STABILITY_HOLD",
                "HTTP_DELAY_TOLERANCE",
                "OPEN_LATENCY",
                "FIRST_BYTE_P95",
                "APPLICATION_GOODPUT",
                "UDP_SEQUENCE_COVERAGE",
            ]
            .into_iter()
            .map(|code| (code.into(), selection_explanation(code)))
            .collect(),
        )
    });
    LABELS.clone()
}

/// Presentation of core reason codes. Unknown codes never imply a successful choice.
pub fn selection_explanation(reason: &str) -> String {
    reason
        .split(';')
        .take(2)
        .map(|part| {
            let (prefix, code) = if let Some(code) = part.strip_prefix("node:") {
                ("节点：", code)
            } else if let Some(code) = part.strip_prefix("path:") {
                ("协议：", code)
            } else {
                ("", part)
            };
            let text = match code {
                "DIRECT_RULE" => "规则要求直连",
                "RULE_PIN" => "规则指定候选",
                "PINNED" => "手动固定候选",
                "ELIGIBLE_ORDER" => "按合格候选配置顺序选择",
                "INSUFFICIENT_SAMPLES" => "有效业务样本不足，保留候选顺序",
                "PASSIVE_BOOTSTRAP" => "用新业务补齐样本，空闲不探测",
                "STABILITY_HOLD" => "仍在稳定保持期，或优势未达到切换阈值",
                "HTTP_DELAY_TOLERANCE" => "按有效 HTTP 延迟和切换容差选择",
                "OPEN_LATENCY" => "按业务开流延迟选择",
                "FIRST_BYTE_P95" => "按业务首响应 p95 选择",
                "APPLICATION_GOODPUT" => "按业务有效速率选择",
                "UDP_SEQUENCE_COVERAGE" => "按业务 UDP 序列覆盖率选择",
                _ => "选择依据未知",
            };
            format!("{prefix}{text}")
        })
        .collect::<Vec<_>>()
        .join("；")
}

/// Group selection vocabulary shared by configuration, local control and frontends.
#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Manual,
    #[default]
    Fallback,
    Auto,
    UrlTest,
}

impl Strategy {
    pub fn description(self) -> String {
        match self {
            Self::Manual => "手动固定；不可用时明确失败".into(),
            Self::Fallback => "按配置顺序选择合格候选；拒绝和不明确 OPEN 不回退".into(),
            Self::UrlTest => {
                "按需使用 HTTP 延迟和配置容差；样本过期时等待显式测量或新业务，空闲不探测".into()
            }
            Self::Auto => format!(
                "业务样本有效 {} 秒，每个候选至少 {} 个；冷启动由新业务补齐样本，稳定保持 {} 秒且候选成本须改善超过 {}% 才切换，空闲不探测",
                AUTO_SAMPLE_TTL_SECS,
                AUTO_MIN_SAMPLES,
                AUTO_HOLD_SECS,
                ((1.0 - AUTO_COST_RATIO) * 100.0).round()
            ),
        }
    }
    pub const ALL: [Self; 4] = [Self::Manual, Self::Fallback, Self::UrlTest, Self::Auto];

    /// Canonical spelling in configuration and local control commands.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Fallback => "fallback",
            Self::Auto => "auto",
            Self::UrlTest => "urltest",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "Selector",
            Self::Fallback => "Fallback",
            Self::Auto => "Auto",
            Self::UrlTest => "URLTest",
        }
    }
}

impl FromStr for Strategy {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|s| input == s.key())
            .ok_or("expected manual, fallback, urltest or auto")
    }
}

pub fn selection_policy(node: Strategy, protocol: Strategy) -> String {
    format!(
        "节点：{}。协议：{}。策略只影响新连接；已有连接保持原路径。仅用认证公布的协议，观测 5 秒有效；原生 UDP/补页须 H3 数据报，续接须 Anchor。规则硬要求和冷却优先。HTTP 延迟不代表 UDP 质量；Auto 只用业务样本。{}",
        node.description(),
        protocol.description(),
        if cfg!(windows) {
            "进程身份仅 Windows TUN TCP 按需采集；其他入口保持未知。"
        } else {
            "本平台尚无系统身份采集；未提供的身份保持未知。"
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_keys_round_trip_and_obsolete_aliases_are_rejected() {
        for strategy in Strategy::ALL {
            let key = strategy.key();
            assert_eq!(key.parse(), Ok(strategy));
            assert_eq!(
                serde_json::from_value::<Strategy>(key.into()).expect("canonical config"),
                strategy
            );
            assert_eq!(serde_json::to_value(strategy).expect("canonical key"), key);
        }
        for spelling in [
            "unknown", "Selector", "Manual", "Fallback", "Auto", "URLTest", "selector", "select",
            "url-test",
        ] {
            assert!(spelling.parse::<Strategy>().is_err());
            assert!(serde_json::from_value::<Strategy>(spelling.into()).is_err());
        }
    }
}
