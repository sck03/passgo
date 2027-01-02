//! Edit explicit policy only. Device selection is by position in the confirmed
//! document, never by a normalized ID, credential, or partially typed name.
use super::{Result, ServerConfig};

fn label(n: Option<usize>, empty: &str) -> String {
    n.map_or_else(|| empty.into(), |n| n.to_string())
}

pub(super) fn overview(config: &ServerConfig) {
    let r = &config.resources;
    println!(
        "并发总上限 {}，每设备默认 {}。全局排队 {}，每设备排队 {}，等待 {} ms。",
        label((r.flows > 0).then_some(r.flows), "自动"),
        label(r.device_flows, "共享"),
        label(r.pending, "自动"),
        label((r.device_pending > 0).then_some(r.device_pending), "共享"),
        r.queue_ms
    );
    for (i, d) in config.devices.iter().enumerate() {
        println!(
            " {}. {:?} · 并发上限 {}",
            i + 1,
            d.id,
            label(r.device_overrides.get(&d.id).copied(), "跟随默认")
        );
    }
}

fn optional(input: &str, old: Option<usize>) -> Result<Option<usize>> {
    Ok(match input {
        "" => old,
        "-" => None,
        s => Some(s.parse().map_err(|_| "请输入非负整数、- 或留空")?),
    })
}

pub(super) fn edit(
    config: &mut ServerConfig,
    mut ask: impl FnMut(&str) -> Result<String>,
) -> Result<bool> {
    overview(config);
    let mut r = config.resources.clone();
    match ask("设备序号，A 修改共享设置，0 返回。留空保留原值。 ")?.as_str() {
        "" | "0" => return Ok(false),
        "a" | "A" => {
            r.flows = optional(&ask("全部设备并发上限（0 自动） ")?, Some(r.flows))?.unwrap_or(0);
            r.device_flows = optional(&ask("每设备并发上限（正整数，- 共享） ")?, r.device_flows)?;
            r.pending = optional(&ask("全局排队上限（- 自动，0 不排队） ")?, r.pending)?;
            r.device_pending =
                optional(&ask("每设备排队上限（0 共享） ")?, Some(r.device_pending))?.unwrap_or(0);
            let wait = ask("排队等待毫秒（0 到 2000） ")?;
            if !wait.is_empty() {
                r.queue_ms = wait.parse().map_err(|_| "等待时间须为 0 到 2000 毫秒")?;
            }
        }
        index => {
            let device = index
                .parse::<usize>()
                .ok()
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| config.devices.get(i))
                .ok_or("请输入列表中的设备序号")?;
            let old = r.device_overrides.get(&device.id).copied();
            let value = ask(&format!("{:?} 并发上限（正整数，- 恢复默认） ", device.id))?;
            if let Some(n) = optional(&value, old)? {
                r.device_overrides.insert(device.id.clone(), n);
            } else {
                r.device_overrides.remove(&device.id);
            }
        }
    }
    r.validate(&config.devices).map_err(|_| "限制无效。每设备并发须为正数且不超过已设总上限，排队项不得超过显式全局上限，等待时间最多 2000 毫秒。")?;
    if config.resources == r {
        return Ok(false);
    }
    config.resources = r;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(config: &mut ServerConfig, answers: &[&str]) -> Result<bool> {
        let mut input = answers.iter();
        edit(config, |_| {
            Ok(input.next().expect("missing answer").to_string())
        })
    }

    #[test]
    fn exact_ids_default_removal_and_explicit_zero_survive_real_reload() {
        let text = format!(
            "listen=['127.0.0.1:8443']\ncertificate='server.pem'\nprivate-key='server-key.pem'\n\
             devices=[{{id='a-b', token-sha256='{}'}}, {{id='a_b', token-sha256='{}'}}]\n",
            "ab".repeat(32),
            "cd".repeat(32)
        );
        let mut config = ServerConfig::decode(text.as_bytes()).expect("config");
        assert!(!change(&mut config, &["0"]).expect("cancel"));
        assert!(change(&mut config, &["2", "7"]).expect("underscore"));
        assert!(change(&mut config, &["1", "2"]).expect("hyphen"));
        assert!(change(&mut config, &["A", "10", "4", "0", "", "550"]).expect("shared"));
        let before = config.resources.clone();
        for invalid in [
            &["1", "11"][..],
            &["1", "0"],
            &["3"],
            &["A", "5", "", "", "", ""],
            &["A", "", "", "0", "1", ""],
        ] {
            assert!(change(&mut config, invalid).is_err());
            assert!(config.resources == before);
        }
        let dir = crate::scratch::Scratch::new();
        let path = dir.path().join("server.toml");
        super::super::write_candidate(&path, &config).expect("candidate");
        let saved = ServerConfig::load(&path).expect("reload");
        assert!(saved.resources == before);
        assert_eq!(saved.certificate, dir.path().join("server.pem"));
        assert_eq!(saved.resources.pending, Some(0));
        assert_eq!(saved.resources.device_overrides["a_b"], 7);
        assert_eq!(saved.resources.device_overrides["a-b"], 2);
        assert!(!change(&mut config, &["2", ""]).expect("no change"));
        assert!(change(&mut config, &["1", "-"]).expect("default"));
        assert!(!config.resources.device_overrides.contains_key("a-b"));
        assert_eq!(config.resources.device_overrides["a_b"], 7);
        assert!(change(&mut config, &["a", "", "-", "-", "0", ""]).expect("auto"));
        assert_eq!(config.resources.pending, None);
        assert_eq!(config.resources.device_flows, None);
    }
}
