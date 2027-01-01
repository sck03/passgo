//! Reserve a CONNECT before sending any OPEN, BIND or ATTACH record.
use super::*;

pub(in crate::client) struct RequestPlan<'a> {
    pub state: &'a ClientState,
    pub node: &'a Node,
    pub token: &'a str,
    pub protocol: Protocol,
    pub options: &'a FlowOptions,
    pub log: Option<super::super::telemetry::LogContext>,
}

impl RequestPlan<'_> {
    pub async fn open(
        &self,
        client: &Client,
        mut conn: Arc<ClientConnection>,
        mut caps: Capabilities,
        instance: Option<&str>,
    ) -> Result<(
        Arc<ClientConnection>,
        Capabilities,
        passgo_transport::Stream,
    )> {
        let config = &self.state.config;
        let mut blocked = Vec::new();
        let mut retry_by = None;
        loop {
            if instance.is_some_and(|owner| caps.instance != owner) {
                return Err(Reject::Expired.into());
            }
            if !caps.supports(self.protocol, self.options) {
                return Err(passgo_transport::Error::Capability.into());
            }
            match conn
                .open_limited(
                    &authority_at(self.node, conn.peer.port()),
                    &config.path,
                    self.token,
                    self.protocol,
                    config.resources.streams,
                )
                .await
            {
                Ok(stream) => return Ok((conn, caps, stream)),
                // Busy is raised only before submission. A lost response is
                // terminal for this request, never a reason to replay a record.
                Err(passgo_transport::Error::Busy) => {}
                Err(error) => return Err(error.into()),
            }
            // Races for the last peer stream can involve any number of live
            // carriers. Share one setup deadline and never pin busy carriers
            // in memory solely for the retry list.
            let deadline = *retry_by
                .get_or_insert_with(|| tokio::time::Instant::now() + crate::dial::OPEN_TIMEOUT);
            if tokio::time::Instant::now() >= deadline {
                return Err(passgo_transport::Error::Timeout.into());
            }
            let carrier = conn.carrier;
            let key =
                pool_key(self.state, self.node, carrier, self.protocol).at_port(conn.peer.port());
            blocked.retain(|old: &Weak<ClientConnection>| old.strong_count() != 0);
            blocked.push(Arc::downgrade(&conn));
            drop(conn);
            let acquire = client.connection_logged(
                &key,
                self.node,
                self.token,
                carrier,
                config.family,
                ConnectionMode::Avoid(&blocked),
                self.log,
            );
            (conn, caps) = tokio::time::timeout_at(deadline, acquire)
                .await
                .map_err(|_| passgo_transport::Error::Timeout)??;
            client
                .observe_capabilities(self.state, self.node, &key, &conn, &caps)
                .await;
        }
    }
}
