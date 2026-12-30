//! Bind a download request without issuing another target OPEN.
use super::connections::{ConnectionMode, pool_key};
use super::*;
impl Client {
    pub(super) async fn bind_download(
        &self,
        state: &ClientState,
        node: &Node,
        primary: Arc<ClientConnection>,
        instance: &str,
        link: &mut Link,
    ) -> Result<()> {
        let token = super::token(node, &self.credentials)?;
        let mut selected = primary;
        if let Some(carrier) = state
            .config
            .carriers
            .iter()
            .copied()
            .find(|carrier| *carrier != selected.carrier)
        {
            let key = pool_key(state, node, carrier, link.n.p);
            match self
                .connection(
                    &key,
                    node,
                    &token,
                    carrier,
                    state.config.family,
                    ConnectionMode::CarrierTrial,
                )
                .await
            {
                Ok((connection, caps))
                    if caps.instance == instance && caps.protocols.contains(&link.n.p) =>
                {
                    selected = connection
                }
                Err(Error::Transport(
                    passgo_transport::Error::Auth | passgo_transport::Error::Tls,
                )) => return Err(Reject::Auth.into()),
                // No BIND/target was submitted to this alternative. The confirmed
                // original endpoint is still the sole target/session owner.
                _ => {}
            }
        }
        let mut stream = selected
            .open_limited(
                &authority_at(node, selected.peer.port()),
                &state.config.path,
                &token,
                link.n.p,
                state.config.resources.streams,
            )
            .await?;
        let attempt = rand::random::<[u8; 16]>();
        let session = link.n.lease.ok_or(Reject::Protocol)?;
        session::send_control(
            &stream,
            &self.budget,
            crate::budget::local_owner(),
            &link.n.p.bind_request(session, attempt)?,
        )
        .await?;
        let reply = tokio::time::timeout(Duration::from_secs(5), stream.recv_control())
            .await
            .map_err(|_| Reject::Timeout)??;
        link.n.p.verify_binding(&reply.frame, attempt)?;
        link.stream.pair(stream, false)?;
        Ok(())
    }
}
