//! DNS-01 does not depend on Nginx. A durable intent retains cleanup ownership.
use super::{Manager, Result, files};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, process::Command, time::Duration};

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "provider", rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum Settings {
    Cloudflare { zone_id: String, token_env: String },
    Hook { executable: PathBuf },
}
#[derive(Deserialize, Serialize)]
struct Intent {
    settings: Settings,
    name: String,
    value: String,
    id: Option<String>,
}

pub(super) fn validate(settings: &Settings) -> Result<()> {
    match settings {
        Settings::Cloudflare { zone_id, token_env } => {
            if zone_id.len() != 32
                || !zone_id.bytes().all(|b| b.is_ascii_hexdigit())
                || token_env.is_empty()
                || token_env.len() > 128
                || !token_env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err("Cloudflare Zone ID 或凭据环境变量名无效".into());
            }
        }
        Settings::Hook { executable } => {
            if !executable.is_absolute()
                || executable.ancestors().any(|p| p.is_symlink())
                || !executable.is_file()
            {
                return Err("DNS hook 须为现有无符号链接的绝对可执行文件".into());
            }
        }
    }
    Ok(())
}
fn token(manager: &Manager, key: &str) -> Result<String> {
    let path = manager.config.join("acme/environment");
    let token = if let Ok(token) = std::env::var(key) {
        token
    } else {
        files::text(&path, 16384)?
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .ok_or("DNS API 凭据未准备；请设置指定环境变量")?
            .to_owned()
    };
    if token.is_empty()
        || token.len() > 4096
        || token
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("DNS API 凭据格式无效".into());
    }
    if !path.try_exists()? {
        let directory = path.parent().ok_or("credential parent")?;
        if directory.ancestors().any(|p| p.is_symlink()) {
            return Err("DNS credential symlink refused".into());
        }
        std::fs::create_dir_all(directory)?;
        files::mode(directory, 0o700)?;
        files::atomic(
            &path,
            format!("# PassGo DNS credentials v1\n{key}={token}\n").as_bytes(),
            0o600,
        )?;
    }
    Ok(token)
}
async fn request(
    manager: &Manager,
    token_env: &str,
    method: reqwest::Method,
    resource: &str,
    body: Option<serde_json::Value>,
) -> Result<serde_json::Value> {
    let client = passgo_core::subscription::public_http_builder()?
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()?;
    let mut request = client
        .request(
            method,
            format!("https://api.cloudflare.com/client/v4/{resource}"),
        )
        .bearer_auth(token(manager, token_env)?);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let mut response = request.send().await?;
    if !response.status().is_success() || response.content_length().is_some_and(|n| n > 65536) {
        return Err("Cloudflare DNS API 拒绝或返回超限".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > 65536 - bytes.len() {
            return Err("Cloudflare DNS response limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    if value["success"] != true {
        return Err("Cloudflare DNS 操作未确认成功；清理 intent 保留".into());
    }
    Ok(value)
}
fn pending(manager: &Manager) -> PathBuf {
    manager.config.join("acme/pending-dns.json")
}
fn save(manager: &Manager, intent: &Intent) -> Result<()> {
    files::atomic(&pending(manager), &serde_json::to_vec(intent)?, 0o600)
}
fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) async fn cleanup(manager: &Manager) -> Result<()> {
    let path = pending(manager);
    if !path.try_exists()? {
        return Ok(());
    }
    let intent: Intent = serde_json::from_slice(&files::read(&path, 8192)?)?;
    validate(&intent.settings)?;
    if !intent.name.starts_with("_acme-challenge.")
        || intent.name.len() > 270
        || intent.value.len() > 1024
        || !intent
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Err("DNS cleanup intent invalid".into());
    }
    match &intent.settings {
        Settings::Cloudflare { zone_id, token_env } => {
            let response = request(
                manager,
                token_env,
                reqwest::Method::GET,
                &format!(
                    "zones/{zone_id}/dns_records?type=TXT&name={}&per_page=100",
                    intent.name
                ),
                None,
            )
            .await?;
            if response["result_info"]["total_count"]
                .as_u64()
                .is_some_and(|n| n > 100)
            {
                return Err("DNS cleanup listing limit".into());
            }
            for record in response["result"]
                .as_array()
                .ok_or("DNS cleanup listing invalid")?
            {
                if record["name"] == intent.name
                    && record["content"] == intent.value
                    && intent.id.as_ref().is_none_or(|id| record["id"] == *id)
                {
                    let id = record["id"]
                        .as_str()
                        .filter(|id| valid_id(id))
                        .ok_or("DNS record ID invalid")?;
                    request(
                        manager,
                        token_env,
                        reqwest::Method::DELETE,
                        &format!("zones/{zone_id}/dns_records/{id}"),
                        None,
                    )
                    .await?;
                }
            }
        }
        Settings::Hook { executable } => manager.platform.checked(
            Command::new(executable).args(["cleanup", &intent.name, &intent.value]),
            30,
        )?,
    }
    std::fs::remove_file(path)?;
    Ok(())
}
pub(super) async fn present(
    manager: &Manager,
    settings: &Settings,
    domain: &str,
    value: String,
) -> Result<()> {
    validate(settings)?;
    cleanup(manager).await?;
    let directory = manager.config.join("acme");
    if directory.ancestors().any(|p| p.is_symlink()) {
        return Err("DNS intent symlink refused".into());
    }
    std::fs::create_dir_all(&directory)?;
    files::mode(&directory, 0o700)?;
    let mut intent = Intent {
        settings: settings.clone(),
        name: format!("_acme-challenge.{domain}"),
        value,
        id: None,
    };
    save(manager, &intent)?;
    match settings {
        Settings::Cloudflare { zone_id, token_env } => {
            let response = request(manager, token_env, reqwest::Method::POST, &format!("zones/{zone_id}/dns_records"), Some(serde_json::json!({"type":"TXT", "name":intent.name, "content":intent.value, "ttl":60}))).await?;
            let id = response["result"]["id"]
                .as_str()
                .filter(|id| valid_id(id))
                .ok_or("DNS record ID missing; cleanup intent retained")?
                .to_owned();
            intent.id = Some(id);
            save(manager, &intent)?;
        }
        Settings::Hook { executable } => manager.platform.checked(
            Command::new(executable).args(["present", &intent.name, &intent.value]),
            30,
        )?,
    }
    Ok(())
}
