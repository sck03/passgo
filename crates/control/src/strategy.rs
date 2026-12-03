use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Group selection vocabulary shared by configuration, local control and frontends.
#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    #[serde(alias = "selector", alias = "Selector", alias = "Manual")]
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

    pub const fn snapshot_name(self) -> &'static str {
        match self {
            Self::Manual => "Manual", // Preserve the v1 spelling for existing clients.
            _ => self.label(),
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
            assert_eq!(strategy.snapshot_name(), snapshot);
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
