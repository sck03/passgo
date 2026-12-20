//! Readiness and private credentials. No DNS, sockets, routing or proxy runtime.
use super::super::Result;
use passgo_core::config::ClientConfig;
use serde_json::json;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};
const MAX_ENV: u64 = 16384;
fn name(value: &str) -> bool {
    value == "PASSGO_TOKEN"
        || value.starts_with("PASSGO_")
            && value.ends_with("_TOKEN")
            && value.len() <= 128
            && value
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}
fn value(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}
fn parse(text: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (key, raw) = line.split_once('=').ok_or("凭据文件格式错误")?;
        let raw = raw.trim();
        let token = if raw.starts_with('\'') && raw.ends_with('\'')
            || raw.starts_with('"') && raw.ends_with('"')
        {
            raw.get(1..raw.len().saturating_sub(1))
                .ok_or("凭据文件格式错误")?
        } else {
            raw
        };
        if !name(key)
            || !value(token)
            || values.insert(key.into(), token.into()).is_some()
            || values.len() > 16
        {
            return Err("凭据文件含无效名称、令牌或重复项".into());
        }
    }
    Ok(values)
}
fn read(path: &Path) -> Result<BTreeMap<String, String>> {
    if !path.try_exists()? {
        return Ok(BTreeMap::new());
    }
    parse(&super::read(path, MAX_ENV)?)
}
fn report(config: &Path, environment: &Path) -> serde_json::Value {
    let config = match ClientConfig::load(config) {
        Ok(config) => config,
        Err(_) => {
            return json!({"ok":false,"ready":false,"code":"INVALID_CONFIGURATION","message":"配置无法读取或字段不合法，请重新导入完整的 OpenWrt 配置。","nodes":[],"checks":[]});
        }
    };
    let credentials = match read(environment) {
        Ok(credentials) => credentials,
        Err(_) => {
            return json!({"ok":false,"ready":false,"code":"CREDENTIAL_FILE_INVALID","message":"节点凭据文件格式不正确，请在节点管理中重新配置认证令牌。","nodes":[],"checks":[]});
        }
    };
    let nodes: Vec<_> = config
        .nodes
        .iter()
        .enumerate()
        .map(|(index, node)| {
            json!({
                "index":index,"name":node.name,"credential_name":node.token_env,
                "credential_in_profile":node.token.is_some(),
                "credential_configured":node.token.is_some() || credentials.contains_key(&node.token_env)
            })
        })
        .collect();
    let missing: Vec<_> = config
        .nodes
        .iter()
        .filter(|node| node.token.is_none() && !credentials.contains_key(&node.token_env))
        .map(|node| node.name.as_str())
        .collect();
    let (code, message) = if !missing.is_empty() {
        (
            "MISSING_CREDENTIAL",
            format!(
                "节点 {} 缺少认证令牌，请进入「配置订阅 → 节点管理」填写。",
                missing.join("、")
            ),
        )
    } else if config.validate_runtime(true).is_err() {
        (
            "BOOTSTRAP_DNS_REQUIRED",
            "域名节点需要配置独立的引导 DNS，请编辑对应节点。".into(),
        )
    } else if config.control.as_deref() != Some("/var/run/passgo/control.sock") {
        (
            "CONTROL_ENDPOINT_REQUIRED",
            "OpenWrt 配置缺少本地控制地址，请更新 OpenWrt 完整订阅配置。".into(),
        )
    } else if config.tun.is_none() {
        (
            "TUN_NOT_CONFIGURED",
            "当前配置未启用 TUN，请导入 OpenWrt 完整配置或在网络设置中启用。".into(),
        )
    } else {
        ("READY", "配置与节点凭据检查通过。".into())
    };
    let ready = code == "READY";
    json!({"ok":ready,"ready":ready,"code":code,"message":message,"nodes":nodes,"routing_profile":config.routing.profile.text(),
        "checks":[{"label":"配置文件","ok":true},{"label":"节点认证","ok":missing.is_empty()},{"label":"TUN 配置","ok":config.tun.is_some()}]})
}
pub(super) fn print() -> Result<()> {
    println!(
        "{}",
        report(
            Path::new("/etc/passgo/client.toml"),
            Path::new("/etc/passgo/environment")
        )
    );
    Ok(())
}
fn information(config: &Path, environment: &Path) -> Result<serde_json::Value> {
    let text = super::read(config, 1024 * 1024)?;
    let config = passgo_core::config::document::decode(text.as_bytes())?;
    if config.nodes.len() > 16 {
        return Err("节点数量超出限制".into());
    }
    let credentials = read(environment).ok();
    let nodes: Vec<_> = config.nodes.iter().enumerate().map(|(index, node)| {
        let inline = node.token.as_deref().is_some_and(value);
        json!({"index":index,"name":node.name,"credential_name":node.token_env,
            "credential_in_profile":inline,"credential_configured":if inline {Some(true)} else {credentials.as_ref().map(|c|c.contains_key(&node.token_env))}})
    }).collect();
    Ok(
        json!({"ok":true,"nodes":nodes,"routing_profile":config.routing.profile.text(),
        "source_name":if config.profile_source.is_some() {"在线订阅配置"} else {"本地配置"}}),
    )
}
pub(super) fn info() -> Result<()> {
    match information(
        Path::new("/etc/passgo/client.toml"),
        Path::new("/etc/passgo/environment"),
    ) {
        Ok(value) => println!("{value}"),
        Err(_) => println!(
            "{}",
            json!({"ok":false,"code":"CONFIGURATION_UNAVAILABLE","message":"配置无法读取，请导入完整配置。"})
        ),
    }
    Ok(())
}
fn merge(path: &Path, text: &str) -> Result<usize> {
    if text.len() > MAX_ENV as usize {
        return Err("凭据输入过大".into());
    }
    let supplied: BTreeMap<String, String> =
        serde_json::from_str(text).map_err(|_| "凭据应为名称与令牌组成的 JSON 对象")?;
    if supplied.is_empty()
        || supplied.len() > 16
        || supplied
            .iter()
            .any(|(key, token)| !name(key) || !value(token))
    {
        return Err("凭据名称或令牌无效；令牌须为 64 位十六进制".into());
    }
    let mut values = read(path)?;
    values.extend(supplied);
    if values.len() > 16 {
        return Err("节点凭据最多 16 项".into());
    }
    if path.is_symlink() {
        return Err("拒绝修改链接形式的凭据文件".into());
    }
    let parent = path.parent().ok_or("凭据目录缺失")?;
    fs::create_dir_all(parent)?;
    if parent.is_symlink() {
        return Err("拒绝使用链接形式的凭据目录".into());
    }
    #[cfg(unix)]
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    let temporary = parent.join(format!(
        ".environment-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temporary)?;
        for (key, token) in &values {
            writeln!(file, "{key}={token}")?;
        }
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        Ok(values.len())
    })();
    let _ = fs::remove_file(temporary);
    result
}
pub(super) fn save() -> Result<()> {
    let mut text = String::new();
    std::io::stdin()
        .take(MAX_ENV + 1)
        .read_to_string(&mut text)?;
    match merge(Path::new("/etc/passgo/environment"), &text) {
        Ok(count) => println!(
            "{}",
            json!({"ok":true,"code":"CREDENTIALS_SAVED","message":"节点凭据已保存，下次启动生效。","count":count})
        ),
        Err(_) => println!(
            "{}",
            json!({"ok":false,"code":"INVALID_CREDENTIALS","message":"凭据名称或令牌无效；请填写 64 位十六进制认证令牌。"})
        ),
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_metadata_does_not_prepare_datasets_or_return_secrets() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("metadata-{:032x}", rand::random::<u128>()));
        fs::create_dir_all(&root).expect("directory");
        let config = root.join("client.toml");
        fs::write(&config,format!("listen=['127.0.0.1:1080']\n[[nodes]]\nname='one'\nhost='node.invalid'\nport=443\nserver_name='node.invalid'\ntoken='{}'\n[profile_source]\nurl='https://example.invalid/private-source'\n[[routing.rule_sets]]\nname='fixture'\npath='missing.pgr'\nsha256='0000000000000000000000000000000000000000000000000000000000000000'\n", "ab".repeat(32))).expect("profile");
        let result = information(&config, &root.join("environment")).expect("metadata");
        assert_eq!(result["nodes"][0]["credential_in_profile"], true);
        assert_eq!(result["source_name"], "在线订阅配置");
        let text = result.to_string();
        assert!(
            !text.contains(&"ab".repeat(32))
                && !text.contains("private-source")
                && !text.contains("node.invalid")
        );
        assert!(ClientConfig::load(&config).is_err());
        fs::remove_file(config).expect("remove");
        fs::remove_dir(root).expect("directory");
    }
    #[test]
    fn canonical_credentials_are_supported_and_existing_values_survive() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/tests")
            .join(format!("credentials-{:032x}", rand::random::<u128>()));
        fs::create_dir_all(&root).expect("directory");
        let path = root.join("environment");
        fs::write(&path, format!("PASSGO_TEST_TOKEN={}\n", "ab".repeat(32)))
            .expect("old credentials");
        merge(
            &path,
            &format!(r#"{{"PASSGO_TOKEN":"{}"}}"#, "cd".repeat(32)),
        )
        .expect("save canonical token");
        let values = read(&path).expect("read");
        assert_eq!(values.len(), 2);
        assert!(values.contains_key("PASSGO_TEST_TOKEN") && values.contains_key("PASSGO_TOKEN"));
        let before = fs::read(&path).expect("before");
        assert!(merge(&path, r#"{"PATH":"malicious"}"#).is_err());
        assert_eq!(fs::read(&path).expect("after"), before);
        assert!(
            parse(&format!(
                "PASSGO_TOKEN={}\nPASSGO_TOKEN={}\n",
                "ab".repeat(32),
                "cd".repeat(32)
            ))
            .is_err()
        );
        assert!(parse("PASSGO_TOKEN=$(id)").is_err());
        fs::remove_file(path).expect("remove");
        fs::remove_dir(root).expect("directory");
    }
}
