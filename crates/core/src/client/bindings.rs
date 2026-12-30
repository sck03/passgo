//! Bind a download request without issuing another target OPEN.
use super::connections::{ConnectionMode, RequestPlan, pool_key};
use super::*;
impl Client {
    pub(super) async fn bind_download(
        &self,
        plan: &RequestPlan<'_>,
        primary: Arc<ClientConnection>,
        owner: &Capabilities,
        link: &mut Link,
    ) -> Result<()> {
        let state = plan.state;
        let node = plan.node;
        let mut alternative = None;
        if let Some(carrier) = state
            .config
            .carriers
            .iter()
            .copied()
            .find(|carrier| *carrier != primary.carrier)
        {
            let key = pool_key(state, node, carrier, link.n.p);
            match self
                .connection_logged(
                    &key,
                    node,
                    plan.token,
                    carrier,
                    state.config.family,
                    ConnectionMode::CarrierTrial,
                    plan.log,
                )
                .await
            {
                Ok((connection, caps))
                    if caps.instance == owner.instance
                        && caps.supports(plan.protocol, plan.options) =>
                {
                    alternative = Some((connection, caps))
                }
                Err(error) if crate::dial::terminal_rejection(&error).is_some() => {
                    return Err(error);
                }
                // No BIND/target was submitted to this alternative. The confirmed
                // original endpoint is still the sole target/session owner.
                _ => {}
            }
        }
        let (selected, caps) = alternative.unwrap_or_else(|| (primary, owner.clone()));
        let (_, _, mut stream) = plan
            .open(self, selected, caps, Some(&owner.instance))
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
