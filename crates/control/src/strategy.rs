use serde::{Deserialize, Serialize};
use std::str::FromStr;

pub const AUTO_SAMPLE_TTL_SECS: u64 = 300;
pub const AUTO_MIN_SAMPLES: usize = 5;
pub const AUTO_LATENCY_TOLERANCE_MS: u64 = 50;
pub const AUTO_SLOW_KIB_PER_SEC: u64 = 64;
pub const AUTO_TRIAL_KIB_PER_SEC: u64 = AUTO_SLOW_KIB_PER_SEC / 2;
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
                "SLOW_TRANSFER",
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
                "PASSIVE_BOOTSTRAP" => "用新业务补齐样本，TCP 优先在首选承载比较协议",
                "STABILITY_HOLD" => "保留当前路径，其他候选未超过切换容差",
                "SLOW_TRANSFER" => "候选或共享承载持续偏慢，优先使用其他候选",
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
                "样本有效 {} 秒，每项至少 {} 个。成本须降低超过 {}%，比较延迟时还须缩短超过 {} ms。TCP 首选承载没有可用协议或各协议持续低于 {} KiB/s 时可试未测备用承载；已有成功测量的承载继续比较。低于 {} KiB/s 且不足最快一半时降低优先级。速率扣除本地预算等待，已排空的新请求重新计窗；远端停滞仍保留。空闲不探测",
                AUTO_SAMPLE_TTL_SECS,
                AUTO_MIN_SAMPLES,
                ((1.0 - AUTO_COST_RATIO) * 100.0).round(),
                AUTO_LATENCY_TOLERANCE_MS,
                AUTO_TRIAL_KIB_PER_SEC,
                AUTO_SLOW_KIB_PER_SEC,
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

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StrategyView {
    pub key: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

pub type StrategyCatalog = std::sync::Arc<Vec<StrategyView>>;

pub fn strategy_catalog(has_url_test: bool) -> StrategyCatalog {
    use std::sync::LazyLock;
    fn catalog(configured: bool) -> StrategyCatalog {
        std::sync::Arc::new(
            Strategy::ALL
                .into_iter()
                .map(|strategy| StrategyView {
                    key: strategy.key().into(),
                    label: match strategy {
                        Strategy::Manual => "手动选择",
                        Strategy::Fallback => "按顺序回退",
                        Strategy::Auto => "自动选择",
                        Strategy::UrlTest => "延迟优选",
                    }
                    .into(),
                    unavailable: (strategy == Strategy::UrlTest && !configured)
                        .then(|| "请先在配置中设置 URLTest 测速地址".into()),
                })
                .collect(),
        )
    }
    static COMPLETE: LazyLock<StrategyCatalog> = LazyLock::new(|| catalog(true));
    static BASIC: LazyLock<StrategyCatalog> = LazyLock::new(|| catalog(false));
    if has_url_test {
        COMPLETE.clone()
    } else {
        BASIC.clone()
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
    fn availability_is_shared_and_follows_the_measuring_configuration() {
        let basic = strategy_catalog(false);
        assert_eq!(basic.len(), Strategy::ALL.len());
        for item in basic.iter() {
            assert_eq!(
                item.unavailable.is_some(),
                item.key == Strategy::UrlTest.key()
            );
        }
        assert!(
            strategy_catalog(true)
                .iter()
                .all(|item| item.unavailable.is_none())
        );
    }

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
