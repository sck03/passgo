use super::*;

impl Client {
    fn subscription_status(&self, status: &str) {
        *self
            .subscription_updates
            .status
            .write()
            .expect("subscription status") = status.into();
        self.changed();
    }
    pub(super) async fn start_subscription_update(self: &Arc<Self>, expected: u64) -> Response {
        let _serial = self.control_lock.lock().await;
        let state = self.state();
        if expected != state.generation {
            return Response::error("CONFLICT");
        }
        if !state.running {
            return Response::error("START_CORE_FOR_SUBSCRIPTION_UPDATE");
        }
        let Some(settings) = &state.config.subscription else {
            return Response::error("NO_SUBSCRIPTION");
        };
        let Ok(url) = crate::subscription::source(&settings.url) else {
            return Response::error("INVALID_SUBSCRIPTION");
        };
        let proxy = format!("socks5h://{}", state.config.listen[0]);
        let Ok(http) = crate::subscription::http(&url, Some(&proxy)) else {
            return Response::error("SUBSCRIPTION_CLIENT");
        };
        if self
            .subscription_updates
            .running
            .swap(true, Ordering::AcqRel)
        {
            return Response::error("SUBSCRIPTION_BUSY");
        }
        self.subscription_status("UPDATING");
        let client = self.clone();
        let progress = self.download_observer();
        tokio::spawn(async move {
            let downloaded = tokio::select! { biased;
                _ = state.cancel.cancelled() => Err(Error::Cancelled),
                _ = state.network_cancel.cancelled() => Err(Error::Cancelled),
                result = crate::subscription::download_with_progress(&http, url, Some(progress), false) => result,
            };
            let status = match downloaded {
                Ok(bytes) => client.apply_subscription(state, bytes).await,
                Err(Error::Cancelled) => "CANCELLED",
                Err(_) => "DOWNLOAD_FAILED",
            };
            *client
                .subscription_updates
                .status
                .write()
                .expect("subscription status") = status.into();
            client
                .subscription_updates
                .running
                .store(false, Ordering::Release);
            client.changed();
        });
        Response::ok(self.snapshot())
    }
    async fn apply_subscription(&self, state: ClientState, bytes: Vec<u8>) -> &'static str {
        let Some(generation) = state.generation.checked_add(1) else {
            return "GENERATION_EXHAUSTED";
        };
        let previous = state.clone();
        let credentials = self.credentials.clone();
        let prepared = tokio::task::spawn_blocking(move || -> Result<_> {
            let next = crate::subscription::merge(&previous.config, &bytes)?;
            next.validate_runtime(passgo_socket::managed())?;
            let transports =
                credentials::validate(&next, &credentials, Some(&previous), generation)?;
            Ok((next, transports))
        })
        .await;
        let Ok(Ok((config, transports))) = prepared else {
            return "INVALID_FEED";
        };
        let _serial = self.control_lock.lock().await;
        let mut next = self.state();
        if next.generation != state.generation
            || next.network_generation != state.network_generation
            || state.cancel.is_cancelled()
            || !next.running
        {
            return "CONFLICT";
        }
        let unchanged = config.nodes == next.config.nodes;
        if unchanged && transports == next.transports {
            return "UNCHANGED";
        }
        let config = Arc::new(config);
        if let Some(store) = &self.store
            && !unchanged
        {
            let writer = store.clone();
            let config = config.clone();
            if !matches!(
                tokio::task::spawn_blocking(move || writer.save(&config)).await,
                Ok(Ok(()))
            ) {
                return "SAVE_FAILED";
            }
            next.active_revision = store.revision().into();
            next.pending_revision = None;
        }
        self.clear_health().await;
        next.catalog = snapshot::Catalog::new(&config);
        next.transports = transports;
        next.config = config;
        next.generation = generation;
        next.path_generation = generation;
        next.url_tests = Default::default();
        self.publish_config(next).await;
        self.event(None, "SUBSCRIPTION_APPLIED");
        "UPDATED"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn configuration() -> ClientConfig {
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
        .expect("configuration")
    }
    fn feed(config: &ClientConfig) -> Vec<u8> {
        let mut config = config.clone();
        config.nodes[0].host = "2001:db8::2".into();
        toml::to_string(&config).expect("feed").into_bytes()
    }
    #[tokio::test]
    async fn subscription_commit_preserves_budget_and_lifecycle_and_rejects_stale_work() {
        let config = configuration();
        let client = Client::with_credentials(config.clone(), Arc::new(|_| Some("ab".repeat(32))))
            .expect("client");
        let state = client.state();
        let budget = client.budget.clone();
        budget.charged.store(12345, Ordering::Relaxed);
        assert_eq!(
            client
                .apply_subscription(state.clone(), feed(&config))
                .await,
            "UPDATED"
        );
        assert!(Arc::ptr_eq(&client.budget, &budget));
        assert_eq!(budget.charged.load(Ordering::Relaxed), 12345);
        assert!(!state.cancel.is_cancelled());
        assert_eq!(client.config().nodes[0].host, "2001:db8::2");
        assert_eq!(
            client
                .apply_subscription(client.state(), feed(&config))
                .await,
            "UNCHANGED"
        );
        assert_eq!(client.snapshot().generation, 2);
        assert_eq!(
            client.apply_subscription(state, feed(&config)).await,
            "CONFLICT"
        );
        let state = client.state();
        client.network_changed().await.expect("network change");
        assert_eq!(
            client.apply_subscription(state, feed(&config)).await,
            "CONFLICT"
        );
        assert!(
            !serde_json::to_string(&client.snapshot())
                .expect("snapshot")
                .contains("secret=hidden")
        );
    }
    #[tokio::test]
    async fn identical_feed_rechecks_external_trust_and_only_retires_changed_nodes() {
        use std::sync::atomic::AtomicBool;
        let dir = crate::scratch::Scratch::new();
        let path = dir.path().join("ca.pem");
        let rotate = || {
            let cert =
                rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("cert");
            std::fs::write(&path, cert.cert.pem()).expect("certificate");
        };
        rotate();
        let mut config = configuration();
        let mut second = config.nodes[0].clone();
        second.name = "secondary".into();
        second.token_env = "SECOND".into();
        config.nodes[0].ca_file = Some(path.clone());
        config.nodes.push(second);
        let rotated = Arc::new(AtomicBool::new(false));
        let flag = rotated.clone();
        let client = Client::with_credentials(
            config.clone(),
            Arc::new(move |key| {
                let changed = key == "SECOND" && flag.load(Ordering::Acquire);
                Some(if changed { "ef" } else { "ab" }.repeat(32))
            }),
        )
        .expect("client");
        config.nodes[0].ca_file = None;
        let feed = toml::to_string(&config).expect("feed").into_bytes();
        let initial = client.state();
        assert_eq!(
            client
                .apply_subscription(initial.clone(), feed.clone())
                .await,
            "UNCHANGED"
        );
        std::fs::write(&path, "invalid").expect("invalid cert");
        assert_eq!(
            client
                .apply_subscription(initial.clone(), feed.clone())
                .await,
            "INVALID_FEED"
        );
        assert!(Arc::ptr_eq(&initial.transports, &client.state().transports));
        rotate();
        assert_eq!(
            client
                .apply_subscription(initial.clone(), feed.clone())
                .await,
            "UPDATED"
        );
        let second = client.state();
        assert_eq!(second.transports["primary"].revision, 2);
        assert_eq!(second.transports["secondary"].revision, 1);
        rotated.store(true, Ordering::Release);
        assert_eq!(client.apply_subscription(second, feed).await, "UPDATED");
        let third = client.state();
        assert_eq!(third.transports["primary"].revision, 2);
        assert_eq!(third.transports["secondary"].revision, 3);
    }
    #[tokio::test]
    async fn failed_disk_save_and_invalid_feed_preserve_previous_configuration() {
        let dir = crate::scratch::Scratch::new();
        let path = dir.path().join("client.toml");
        let config = configuration();
        std::fs::write(&path, toml::to_string(&config).expect("serialize")).expect("write");
        let client = Client::from_file_with_credentials(&path, Arc::new(|_| Some("ab".repeat(32))))
            .expect("persistent client");
        assert_eq!(
            client
                .apply_subscription(client.state(), b"nodes = []".to_vec())
                .await,
            "INVALID_FEED"
        );
        std::fs::write(&path, "# concurrent external edit").expect("external edit");
        assert_eq!(
            client
                .apply_subscription(client.state(), feed(&config))
                .await,
            "SAVE_FAILED"
        );
        assert_eq!(client.snapshot().generation, 1);
        assert_eq!(client.config().nodes[0].host, "192.0.2.1");
        assert_eq!(
            std::fs::read_to_string(&path).expect("disk"),
            "# concurrent external edit"
        );
    }
}
