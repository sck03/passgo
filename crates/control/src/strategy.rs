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
    #[serde(
        alias = "select",
        alias = "selector",
        alias = "Selector",
        alias = "Manual"
    )]
    Manual,
    #[default]
    #[serde(alias = "Fallback")]
    Fallback,
    #[serde(alias = "Auto")]
    Auto,
    #[serde(alias = "URLTest", alias = "url-test")]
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

    /// Canonical spelling in TOML and v1 commands, including commands to older daemons.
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
        if input.eq_ignore_ascii_case("url-test") {
            return Ok(Self::UrlTest);
        }
        Self::ALL
            .into_iter()
            .find(|s| input.eq_ignore_ascii_case(s.key()) || input.eq_ignore_ascii_case(s.label()))
            .ok_or("expected Selector, Fallback, URLTest or Auto")
    }
}

pub fn selection_policy(node: Strategy, protocol: Strategy) -> String {
    format!(
        "节点：{}。协议：{}。排名和策略调整只影响新连接；已有连接保持原路径。能力来自认证握手，5 秒后显示未知；对端未公布的协议不合格，原生 UDP 还需 H3 数据报，补页需 Folio，续接需 Anchor。规则硬要求和业务冷却仍须分别满足。HTTP 延迟不代表 UDP 质量；Auto 只使用业务样本。当前未采集进程身份。",
        node.description(),
        protocol.description()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_labels_round_trip_through_v1_keys_and_snapshot_spellings() {
        for (strategy, label, key, snapshot) in [
            (Strategy::Manual, "Selector", "manual", "Manual"),
            (Strategy::Fallback, "Fallback", "fallback", "Fallback"),
            (Strategy::Auto, "Auto", "auto", "Auto"),
            (Strategy::UrlTest, "URLTest", "urltest", "URLTest"),
        ] {
            assert_eq!((strategy.label(), strategy.key()), (label, key));
            for spelling in [label, key, snapshot, &label.to_ascii_lowercase()] {
                assert_eq!(spelling.parse(), Ok(strategy));
                let value = serde_json::Value::from(spelling);
                assert_eq!(
                    serde_json::from_value::<Strategy>(value).expect("config spelling"),
                    strategy
                );
            }
            assert_eq!(serde_json::to_value(strategy).expect("canonical key"), key);
        }
        assert_eq!("url-test".parse(), Ok(Strategy::UrlTest));
        assert!("unknown".parse::<Strategy>().is_err());
    }
}
