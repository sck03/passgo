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
            if blocked.len() == 31 {
                return Err(passgo_transport::Error::Timeout.into());
            }
            let carrier = conn.carrier;
            let key =
                pool_key(self.state, self.node, carrier, self.protocol).at_port(conn.peer.port());
            blocked.push(conn);
            (conn, caps) = client
                .connection_logged(
                    &key,
                    self.node,
                    self.token,
                    carrier,
                    config.family,
                    ConnectionMode::Avoid(&blocked),
                    self.log,
                )
                .await?;
            client
                .observe_capabilities(self.state, self.node, &key, &conn, &caps)
                .await;
        }
    }
}
