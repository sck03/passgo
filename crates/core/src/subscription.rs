//! Bounded HTTPS node feeds. Local policy, trust and credentials remain locally owned.
#[cfg(any(feature = "client", test))]
use crate::config::{ClientConfig, Strategy};
use crate::{Error, Result, config::MAX_CONFIG};
use serde::{Deserialize, Serialize};
mod published;
pub use published::{MAX_PROFILE, Published, TEMPLATES};

/// The one node owned by a PassGo server's private nodes.yaml endpoint.
pub const PUBLISHED_NODE: &str = "my-vps";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub url: String,
    /// Zero disables periodic updates. Manual refresh remains available.
    #[serde(default)]
    pub interval_hours: u32,
}
impl Settings {
    pub fn validate(&self) -> Result<()> {
        source(&self.url)?;
        if self.interval_hours > 8760 {
            return Err(Error::Config("invalid subscription interval"));
        }
        Ok(())
    }
}
pub fn source(input: &str) -> Result<reqwest::Url> {
    if input.len() > 4096 {
        return Err(Error::Config("subscription URL too long"));
    }
    let url =
        reqwest::Url::parse(input.trim()).map_err(|_| Error::Config("invalid subscription URL"))?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some_and(|fragment| {
            fragment
                .strip_prefix("pin-sha256=")
                .is_none_or(|pin| pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    {
        return Err(Error::Config(
            "expected HTTPS without user info, with an optional SHA-256 certificate pin",
        ));
    }
    Ok(url)
}
pub(crate) fn source_without_pin(input: &str) -> Result<reqwest::Url> {
    let url = source(input)?;
    if url.fragment().is_some() {
        return Err(Error::Config(
            "certificate pins are supported only for profile and node subscriptions",
        ));
    }
    Ok(url)
}
pub async fn download(http: &reqwest::Client, url: reqwest::Url) -> Result<Vec<u8>> {
    download_with_progress(http, url, None, false).await
}
pub async fn download_with_progress(
    http: &reqwest::Client,
    mut url: reqwest::Url,
    observer: Option<crate::download::Observer>,
    retry_connect: bool,
) -> Result<Vec<u8>> {
    // Certificate pins are local trust metadata, never HTTP parameters.
    url.set_fragment(None);
    crate::download::get(
        http,
        url,
        MAX_CONFIG,
        std::time::Duration::from_secs(120),
        retry_connect,
        observer,
        "subscription",
    )
    .await
    .map_err(|failure| {
        Error::Config(match failure {
            crate::download::Failure::TooLarge => "subscription too large",
            crate::download::Failure::Refused | crate::download::Failure::Incomplete => {
                "subscription refused or too large"
            }
            crate::download::Failure::Interrupted => "subscription interrupted",
            crate::download::Failure::Timeout => "subscription timed out",
            crate::download::Failure::Request => "subscription unavailable",
        })
    })
}

/// Explicit user-initiated bootstrap, outside proxy routing; never follows redirects.
pub async fn bootstrap(input: &str) -> Result<Vec<u8>> {
    bootstrap_with_progress(input, None).await
}
pub async fn bootstrap_with_progress(
    input: &str,
    observer: Option<crate::download::Observer>,
) -> Result<Vec<u8>> {
    let url = source(input)?;
    let client = http(&url, None)?;
    download_with_progress(&client, url, observer, true).await
}
/// Pins fix the source leaf; sources without pins use the built-in public roots.
/// Explicit bootstrap and routed periodic updates use the same TLS policy.
pub fn public_http_builder() -> Result<reqwest::ClientBuilder> {
    let mut tls = (*passgo_transport::tls::client(None, b"h2")?).clone();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(reqwest::Client::builder().tls_backend_preconfigured(tls))
}
pub fn http(url: &reqwest::Url, proxy: Option<&str>) -> Result<reqwest::Client> {
    source(url.as_str())?;
    let mut builder = public_http_builder()?
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(8))
        .read_timeout(std::time::Duration::from_secs(20))
        .timeout(std::time::Duration::from_secs(120));
    if let Some(pin) = url.fragment().and_then(|f| f.strip_prefix("pin-sha256=")) {
        let tls = passgo_transport::tls::client_pinned(pin)?;
        builder = builder.tls_backend_preconfigured((*tls).clone());
    }
    if let Some(proxy) = proxy {
        if !proxy.starts_with("socks5h://") {
            return Err(Error::Config("subscription proxy requires socks5h"));
        }
        builder = builder.proxy(
            reqwest::Proxy::all(proxy).map_err(|_| Error::Config("invalid subscription proxy"))?,
        );
    }
    builder
        .build()
        .map_err(|_| Error::Config("subscription client unavailable"))
}

#[cfg(any(feature = "client", test))]
pub(crate) fn merge(current: &ClientConfig, bytes: &[u8]) -> Result<ClientConfig> {
    if bytes.len() > MAX_CONFIG {
        return Err(Error::Config("subscription too large"));
    }
    let mut nodes = crate::config::document::subscription_nodes(bytes, &current.nodes)?;
    for node in &mut nodes {
        let existing = current.nodes.iter().find(|n| n.name == node.name);
        // Credentials belong to a local identity. A feed can move its address
        // and ports, but cannot rebind that identity to another TLS name.
        let same_identity = |n: &crate::config::Node| {
            n.token_env == node.token_env && n.server_name.eq_ignore_ascii_case(&node.server_name)
        };
        let allowed = match existing {
            Some(n) => same_identity(n),
            None => current.nodes.iter().any(|n| {
                same_identity(n) && n.token.is_none() && n.ca_pem.is_none() && n.ca_file.is_none()
            }),
        };
        if node.ca_file.is_some() || node.ca_pem.is_some() || node.token.is_some() || !allowed {
            return Err(Error::Config(
                "node refresh cannot change TLS identity, trust or credentials; preview a full profile",
            ));
        }
        node.ca_file = existing.and_then(|n| n.ca_file.clone());
        node.ca_pem = existing.and_then(|n| n.ca_pem.clone());
        node.token = existing.and_then(|n| n.token.clone());
    }
    let mut next = current.clone();
    if let Some(settings) = &current.subscription
        && let Some((_, "nodes.yaml")) = published::export_path(source(&settings.url)?.path())
    {
        // A PassGo server owns one node. Leave other VPSes, their order and
        // the local group selection alone, even if they share a token_env.
        if nodes.len() != 1 || nodes[0].name != PUBLISHED_NODE {
            return Err(Error::Config("invalid private VPS subscription"));
        }
        let local = next
            .nodes
            .iter_mut()
            .find(|n| n.name == PUBLISHED_NODE && n.token_env == nodes[0].token_env)
            .ok_or(Error::Config(
                "private VPS subscription does not match local node",
            ))?;
        *local = nodes.remove(0);
    } else {
        if current.node_strategy == Strategy::Manual {
            let selected = &current.nodes[0].name;
            let index = nodes
                .iter()
                .position(|n| &n.name == selected)
                .ok_or(Error::Config("subscription removed selected node"))?;
            nodes.swap(0, index);
        }
        next.nodes = nodes;
    }
    next.validate()?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_sha256_pin_fragments_are_accepted() {
        assert!(
            source(&format!(
                "https://example.test/feed#pin-sha256={}",
                "ab".repeat(32)
            ))
            .is_ok()
        );
        for fragment in [
            "pin-sha256=",
            "pin-sha256=abc",
            "pin-sha256=not-a-hash",
            "other=value",
        ] {
            assert!(source(&format!("https://example.test/feed#{fragment}")).is_err());
        }
        assert!(
            source(&format!(
                "https://example.test/feed#pin-sha256={}&extra=1",
                "ab".repeat(32)
            ))
            .is_err()
        );
    }
    pub(super) fn config() -> ClientConfig {
        toml::from_str(
            r#"
listen = ["127.0.0.1:1080"]
[[nodes]]
name = "primary"
host = "192.0.2.1"
port = 443
server_name = "example.com"
token_env = "TOKEN"
[subscription]
url = "https://example.com/feed?secret=hidden"
"#,
        )
        .expect("config")
    }
    fn feed(name: &str) -> String {
        format!(
            r#"[[nodes]]
name = "{name}"
host = "2001:db8::2"
port = 443
server_name = "example.com"
token_env = "TOKEN"
"#
        )
    }
    #[test]
    fn feeds_preserve_local_policy_trust_and_identity() {
        let mut current = config();
        current.nodes[0].ca_file = Some("local-ca.pem".into());
        let mut remote = current.clone();
        remote.nodes[0].ca_file = None;
        remote.listen = vec!["127.0.0.1:9999".parse().expect("address")];
        remote.upload_bytes_per_second = 999999;
        remote.routing.mode = crate::route::OutboundMode::Direct;
        let next = merge(
            &current,
            toml::to_string(&remote).expect("profile").as_bytes(),
        )
        .expect("merge");
        assert_eq!(next.listen, current.listen);
        assert_eq!(
            next.upload_bytes_per_second,
            current.upload_bytes_per_second
        );
        assert_eq!(next.routing.mode, current.routing.mode);
        assert_eq!(next.nodes[0].ca_file, current.nodes[0].ca_file);
        assert_eq!(
            next.subscription.as_ref().expect("subscription").url,
            current.subscription.as_ref().expect("subscription").url
        );
    }
    #[test]
    fn subscriptions_preserve_inline_trust_and_cannot_inject_a_new_certificate() {
        let mut current = config();
        let certificate =
            rcgen::generate_simple_self_signed(vec!["example.com".into()]).expect("certificate");
        current.nodes[0].ca_pem = Some(certificate.cert.pem());
        let next = merge(&current, feed("primary").as_bytes()).expect("preserve trust");
        assert_eq!(next.nodes[0].ca_pem, current.nodes[0].ca_pem);
        let injected = toml::to_string(&current).expect("feed");
        assert!(merge(&current, injected.as_bytes()).is_err());
    }
    #[test]
    fn node_updates_preserve_full_profile_tokens_and_reject_remote_replacements() {
        let mut current = config();
        current.nodes[0].token = Some("12".repeat(32));
        let next = merge(&current, feed("primary").as_bytes()).expect("preserve token");
        assert_eq!(next.nodes[0].token, current.nodes[0].token);
        let injected = feed("primary") + &format!("token = '{}'", "34".repeat(32));
        assert!(merge(&current, injected.as_bytes()).is_err());
        assert_eq!(
            current.nodes[0].token.as_deref(),
            Some("12".repeat(32).as_str())
        );
    }
    #[test]
    fn node_only_refresh_uses_local_name_and_never_reassigns_another_nodes_identity() {
        let mut current = config();
        current.nodes[0].token = Some("12".repeat(32));
        let mut secondary = current.nodes[0].clone();
        secondary.name = "secondary".into();
        secondary.token_env = "SECOND".into();
        secondary.token = Some("34".repeat(32));
        current.nodes.push(secondary);
        let update = feed("primary").replace("token_env = \"TOKEN\"\n", "");
        let imported = merge(&current, update.as_bytes()).expect("local identity");
        assert_eq!(imported.nodes[0].token_env, "TOKEN");
        assert_eq!(imported.nodes[0].token, current.nodes[0].token);
        for changed in [
            feed("primary").replace("TOKEN", "SECOND"),
            update.replace("example.com", "other.example"),
            feed("new"),
        ] {
            assert!(merge(&current, changed.as_bytes()).is_err());
        }
        assert!(crate::config::document::encode_nodes(&current.nodes).is_err());
        current.nodes[0].token = None;
        current.nodes[0].ca_file = Some("private-ca.pem".into());
        assert!(crate::config::document::encode_nodes(&current.nodes[..1]).is_err());
    }
    #[test]
    fn invalid_feeds_cannot_remove_pins_rules_or_introduce_local_files() {
        let mut current = config();
        current.node_strategy = Strategy::Manual;
        assert!(merge(&current, feed("other").as_bytes()).is_err());
        assert!(
            merge(
                &current,
                (feed("primary") + "ca_file = 'arbitrary.pem'").as_bytes()
            )
            .is_err()
        );
        assert!(
            merge(
                &current,
                feed("primary").replace("TOKEN", "NEW_TOKEN").as_bytes()
            )
            .is_err()
        );
        assert!(merge(&current, (feed("primary") + &feed("primary")).as_bytes()).is_err());
        assert!(merge(&current, b"nodes = []").is_err());
        assert!(merge(&current, feed("primary").repeat(17).as_bytes()).is_err());
        current.node_strategy = Strategy::Fallback;
        current.rules =
            vec![toml::from_str("name = 'pin'\nnode = 'primary'\naction = 'proxy'").expect("rule")];
        current.validate().expect("valid pin");
        assert!(merge(&current, feed("other").as_bytes()).is_err());
    }
    #[test]
    fn subscription_urls_and_intervals_are_bounded() {
        let mut random_listener = config();
        random_listener.listen[0].set_port(0);
        assert!(random_listener.validate().is_err());
        for invalid in [
            "http://example.com/feed",
            "https://user:password@example.com/feed",
            "https://example.com/#secret",
        ] {
            assert!(source(invalid).is_err());
        }
        assert!(source(&format!("https://example.com/{}", "x".repeat(4096))).is_err());
        assert!(
            Settings {
                url: "https://example.com/feed".into(),
                interval_hours: 8761
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn private_node_refresh_preserves_other_vpses_order_secrets_and_group_selection() {
        let mut current = config();
        current.subscription.as_mut().expect("subscription").url = format!(
            "https://example.com/subscription/{}/nodes.yaml#pin-sha256={}",
            "ab".repeat(32),
            "cd".repeat(32)
        );
        current.node_strategy = Strategy::Manual;
        for (name, byte) in [(PUBLISHED_NODE, "12"), ("third", "34")] {
            let mut node = current.nodes[0].clone();
            node.name = name.into();
            node.token = Some(byte.repeat(32));
            current.nodes.push(node);
        }
        current.nodes[0].token_env = "FIRST_TOKEN".into();
        current.nodes[1].ca_file = Some("local.pem".into());
        current.proxy_groups = vec![crate::config::NodeGroup {
            name: "fixed".into(),
            strategy: Strategy::Manual,
            proxies: current.nodes.iter().map(|n| n.name.clone()).collect(),
            selected: Some("third".into()),
        }];
        current.validate().expect("three VPSes");
        let update = feed(PUBLISHED_NODE).replace("port = 443", "port = 8443\nports = [443]");
        let next = merge(&current, update.as_bytes()).expect("private update");
        let mut expected = current.clone();
        expected.nodes[1].host = "2001:db8::2".into();
        expected.nodes[1].port = 8443;
        expected.nodes[1].ports = vec![443];
        assert!(next.nodes == expected.nodes);
        assert_eq!(next.proxy_groups[0].selected_member(), Some("third"));
        for invalid in [
            feed("third"),
            feed("unknown"),
            feed(PUBLISHED_NODE) + &feed("third"),
            update.replace("TOKEN", "FIRST_TOKEN"),
            update + "token = 'invalid'",
        ] {
            assert!(merge(&current, invalid.as_bytes()).is_err());
        }
        current.nodes[1].name = "renamed".into();
        current.proxy_groups[0].proxies[1] = "renamed".into();
        assert!(merge(&current, feed(PUBLISHED_NODE).as_bytes()).is_err());
    }
    #[test]
    fn feeds_cannot_remove_named_group_members_or_change_local_selection() {
        let mut current = config();
        current.proxy_groups = vec![crate::config::NodeGroup {
            name: "fixed".into(),
            strategy: Strategy::Manual,
            proxies: vec!["primary".into()],
            selected: Some("primary".into()),
        }];
        let mut feed = current.clone();
        feed.nodes[0].name = "replacement".into();
        current.node_strategy = Strategy::Fallback;
        assert!(
            merge(
                &current,
                crate::config::document::encode(&feed)
                    .expect("valid fixture")
                    .as_bytes()
            )
            .is_err()
        );
        let restored = merge(
            &current,
            crate::config::document::encode(&current)
                .expect("valid fixture")
                .as_bytes(),
        )
        .expect("valid fixture");
        assert_eq!(
            restored.proxy_groups[0].selected.as_deref(),
            Some("primary")
        );
    }
}
