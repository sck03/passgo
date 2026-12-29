//! Integer byte rates on the wire. The same units drive every editor.
use serde::{Deserialize, Serialize};

pub const UNITS: [(&str, u32); 4] = [
    ("Mbps", 125_000),
    ("MB/s", 1_000_000),
    ("KiB/s", 1024),
    ("B/s", 1),
];
pub const DEFAULT: &str = UNITS[0].0;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayRate {
    pub unit: String,
    pub scale: u32,
    /// Rendered on the server so a JavaScript client never rounds a large limit.
    pub value: String,
}

pub fn catalog(bytes: u64) -> Vec<DisplayRate> {
    UNITS
        .into_iter()
        .map(|(unit, scale)| DisplayRate {
            unit: unit.into(),
            scale,
            value: format(bytes, scale),
        })
        .collect()
}

pub fn format(bytes: u64, scale: u32) -> String {
    let scale = u64::from(scale.max(1));
    let whole = bytes / scale;
    let mut rest = bytes % scale;
    let mut text = whole.to_string();
    if rest > 0 {
        text.push('.');
        for _ in 0..10 {
            rest *= 10;
            text.push((b'0' + (rest / scale) as u8) as char);
            rest %= scale;
            if rest == 0 {
                break;
            }
        }
    }
    text
}

/// Exact decimal input, bounded by the signed integer range of the TOML file.
pub fn parse(text: &str, scale: u32) -> Result<u64, &'static str> {
    let invalid = "请输入非负数，换算后须为整数 B/s 且不超过配置范围";
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || whole.len() > 19
        || fraction.len() > 10
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
        || text.ends_with('.')
        || !UNITS.iter().any(|u| u.1 == scale)
    {
        return Err(invalid);
    }
    let power = 10u64.pow(fraction.len() as u32);
    let part = fraction.parse::<u64>().unwrap_or(0) * u64::from(scale);
    if !part.is_multiple_of(power) {
        return Err(invalid);
    }
    whole
        .parse::<u64>()
        .ok()
        .and_then(|v| v.checked_mul(u64::from(scale)))
        .and_then(|v| v.checked_add(part / power))
        .filter(|&v| i64::try_from(v).is_ok())
        .ok_or(invalid)
}

pub fn admin_input(text: &str) -> Result<u64, &'static str> {
    for (unit, scale) in UNITS {
        if let Some(number) = text.trim().strip_suffix(unit) {
            return parse(number.trim(), scale);
        }
    }
    parse(text.trim(), UNITS[0].1)
}

pub fn describe(bytes: u64) -> String {
    if bytes == 0 {
        "不限速".into()
    } else {
        format!("{} {DEFAULT}", format(bytes, UNITS[0].1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_decimals_and_limits() {
        for bytes in [0, 1, 125_001, 10_000_000_000, i64::MAX as u64] {
            for item in catalog(bytes) {
                assert_eq!(parse(&item.value, item.scale), Ok(bytes));
                assert_eq!(
                    admin_input(&format!("{} {}", item.value, item.unit)),
                    Ok(bytes)
                );
            }
        }
        assert_eq!(admin_input("1.25"), Ok(156_250));
        for value in [
            "1.0.1",
            "0.000001 Mbps",
            "1.1 B/s",
            ".5",
            "-1",
            "1e6",
            "9223372036854775808 B/s",
        ] {
            assert!(admin_input(value).is_err());
        }
    }
}
