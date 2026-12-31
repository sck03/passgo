//! Small, time-bounded reuse without keepalive traffic.
use super::*;

const RETAIN_FOR: Duration = Duration::from_secs(2);

pub(in crate::client) struct Warm {
    connection: Arc<ClientConnection>,
    expires: tokio::time::Instant,
    cancel: CancellationToken,
}
impl Drop for Warm {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Client {
    /// Publish a configuration and retire stale cache entries under the same
    /// locks as insertion. Existing streams still own their original carrier.
    pub(in crate::client) async fn publish_config(&self, next: ClientState) {
        let old = self.state();
        if old.transports == next.transports
            && next.running
            && old.running
            && old.config.carriers == next.config.carriers
        {
            *self.state.write().expect("state lock") = next;
            return;
        }
        let mut warm = self.warm.lock().await;
        let mut pool = self.pool.lock().await;
        self.pool_epoch.fetch_add(1, Ordering::AcqRel);
        warm.retain(|key, _| key.current(&next));
        pool.retain(|key, _| key.current(&next));
        *self.state.write().expect("state lock") = next;
    }
    pub(in crate::client) async fn clear_connections(&self) {
        let mut warm = self.warm.lock().await;
        self.pool_epoch.fetch_add(1, Ordering::AcqRel);
        warm.clear();
        self.pool.lock().await.clear();
    }
    pub(in crate::client) async fn release_idle_connections(&self) {
        let mut warm = self.warm.lock().await;
        self.pool_epoch.fetch_add(1, Ordering::AcqRel);
        warm.clear();
    }
    /// Invalidate only the failed candidate. Existing streams keep their
    /// connection, and another carrier for the same endpoint remains reusable.
    pub(super) async fn retire_connection(&self, key: &PoolKey, conn: &Arc<ClientConnection>) {
        let mut warm = self.warm.lock().await;
        if warm
            .get(key)
            .is_some_and(|entry| Arc::ptr_eq(&entry.connection, conn))
        {
            warm.remove(key);
        }
        let mut pool = self.pool.lock().await;
        if let Some(entries) = pool.get_mut(key) {
            let failed = Arc::downgrade(conn);
            entries.retain(|(other, ..)| !other.ptr_eq(&failed) && other.strong_count() > 0);
            if entries.is_empty() {
                pool.remove(key);
            }
        }
    }
    pub(super) async fn retain_connection(
        &self,
        key: &PoolKey,
        connection: &Arc<ClientConnection>,
        epoch: u64,
    ) {
        let mut warm = self.warm.lock().await;
        if self.pool_epoch.load(Ordering::Acquire) != epoch
            || self.budget.under_memory_pressure()
            || !key.current(&self.state.read().expect("state lock"))
        {
            return;
        }
        let mut expires = tokio::time::Instant::now() + RETAIN_FOR;
        if let Some(entry) = warm.get_mut(key)
            && Arc::ptr_eq(&entry.connection, connection)
        {
            // Slide only the strong reference, not the capabilities timestamp
            // or DNS lifetime. Reuse the existing sleeper even under bursts.
            entry.expires = expires;
            return;
        }
        let cancel = CancellationToken::new();
        warm.insert(
            key.into(),
            Warm {
                connection: connection.clone(),
                expires,
                cancel: cancel.clone(),
            },
        );
        let weak = Arc::downgrade(&self.warm);
        let key = key.to_owned();
        tokio::spawn(async move {
            loop {
                tokio::select! { biased;
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep_until(expires) => {}
                }
                let Some(warm) = weak.upgrade() else { return };
                let mut warm = warm.lock().await;
                // Replacement/eviction cancels the old owner under this lock,
                // even if its timer fired before it acquired the lock.
                let Some(entry) = warm.get(&key).filter(|_| !cancel.is_cancelled()) else {
                    return;
                };
                expires = entry.expires;
                if expires <= tokio::time::Instant::now() {
                    warm.remove(&key);
                    return;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use passgo_transport::{Gateway, Identity};

    #[tokio::test]
    async fn reuse_is_bounded_expires_and_clears_on_stop_or_network_change() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).expect("cert");
        let pem = cert.cert.pem();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listen");
        let address = listener.local_addr().expect("address");
        let tls = passgo_transport::tls::server(
            pem.as_bytes(),
            cert.signing_key.serialize_pem().as_bytes(),
            b"h2",
        )
        .expect("tls");
        let (incoming, _requests) = tokio::sync::mpsc::channel(1);
        let stop = CancellationToken::new();
        let serving = tokio::spawn(passgo_transport::serve_h2(
            listener,
            tls,
            Gateway {
                pending: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
                reserve_connection: std::sync::Arc::new(|_| Some(Box::new(()))),
                download: None,
                authenticate: Arc::new(|_| {
                    Some(Identity {
                        id: "retention".into(),
                        cancel: CancellationToken::new(),
                    })
                }),
                capabilities: Arc::new(|_| bytes::Bytes::new()),
                incoming,
                path: "/passgo".into(),
            },
            stop.clone(),
        ));
        let connection =
            ClientConnection::connect(address, "localhost", Some(pem.as_bytes()), Carrier::H2)
                .await
                .expect("connect");
        assert!(!connection.is_closed().await);
        let config: ClientConfig = toml::from_str("listen=['127.0.0.1:0']\n[[nodes]]\nname='test'\nhost='127.0.0.1'\nport=443\nserver_name='localhost'\ntoken_env='TOKEN'").expect("config");
        let client =
            Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).expect("client");
        let make_key = |port| {
            PoolKey::at_endpoint(
                &client.state(),
                &client.state().config.nodes[0],
                Carrier::H2,
                port,
            )
        };
        let stale = make_key(443);
        for n in 1..=7 {
            client.retain_connection(&make_key(n), &connection, 0).await;
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        {
            let warm = client.warm.lock().await;
            assert_eq!(warm.len(), 7);
        }
        client.network_changed().await.expect("network");
        assert!(client.warm.lock().await.is_empty());
        // A dial that began before invalidation cannot repopulate the cache.
        client.retain_connection(&stale, &connection, 0).await;
        assert!(client.warm.lock().await.is_empty());
        client
            .retain_connection(&make_key(443), &connection, 1)
            .await;
        let snapshot = client.snapshot();
        let response = client
            .command(Command::Stop {
                expected_instance: snapshot.instance,
                expected_generation: snapshot.generation,
            })
            .await;
        assert!(response.error.is_none());
        assert!(client.warm.lock().await.is_empty());
        let stopped = client.snapshot();
        assert!(
            client
                .command(Command::Start {
                    expected_instance: stopped.instance,
                    expected_generation: stopped.generation
                })
                .await
                .error
                .is_none()
        );
        // Only the cache owns this connection; expiration must free it even
        // when there is no next request to prune the pool.
        let weak = Arc::downgrade(&connection);
        client
            .retain_connection(
                &make_key(443),
                &connection,
                client.pool_epoch.load(Ordering::Acquire),
            )
            .await;
        drop(connection);
        assert!(weak.upgrade().is_some());
        tokio::time::sleep(Duration::from_millis(2100)).await;
        assert!(client.warm.lock().await.is_empty());
        assert!(weak.upgrade().is_none());
        stop.cancel();
        serving.abort();
    }
}
