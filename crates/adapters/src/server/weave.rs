//! The running flow is the only owner allowed to install a download binding.
use super::*;
pub(super) async fn bind(
    link: &mut Link,
    stream: Stream,
    frame: Frame,
    available: bool,
) -> Result<()> {
    if link.n.p != Protocol::Weave {
        return Err(passgo_protocol::Error::Protocol.into());
    }
    let attempt = match passgo_protocol::weave::attempt(&frame) {
        Ok(attempt) if available && !link.stream.is_paired() => attempt,
        result => {
            let reason = result.err().unwrap_or(passgo_protocol::Error::Capability);
            // A cancelled duplicate does not own the established flow. Only
            // its own request may fail during rejection.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                session::send_control(
                    &stream,
                    &link.budget,
                    link.n.budget_owner.clone(),
                    &Frame::failure(Protocol::Weave, reason),
                )
                .await?;
                stream.finish().await?;
                Result::<()>::Ok(())
            })
            .await;
            return Ok(());
        }
    };
    let bound = passgo_protocol::weave::bound(attempt);
    session::send_control(&stream, &link.budget, link.n.budget_owner.clone(), &bound).await?;
    link.stream.pair(stream, true)?;
    Ok(())
}
