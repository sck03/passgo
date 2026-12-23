//! A payload window can exceed HTTP stream credit once framing is included.
//! Never require both peers to finish such a send before consuming the reverse
//! direction. Use the existing byte window, not another queue of decoded frames.
use super::*;
use crate::session::Negotiated;
use passgo_protocol::wire::Frame;

impl TcpState {
    pub(super) async fn send_reliable(&mut self, frame: Frame, link: &mut Link) -> Result<()> {
        // Repair mode has ordered effects involving both native and reliable
        // input. Its pages must still pass through the full event loop.
        if link.n.repair || self.finished() {
            return link.send(&frame).await;
        }
        let record = link.charge_record(&frame).await?;
        let started = std::time::Instant::now();
        {
            let _wait = link.budget.wait_for_transport();
            link.stream
                .send_encoded_duplex(record, |incoming| {
                    self.receive_reliable(&incoming, &link.n)?;
                    Ok::<_, crate::Error>(!self.finished())
                })
                .await?;
        }
        if frame.op == "BYTES" {
            link.budget.observe_transport(started.elapsed());
        }
        Ok(())
    }

    // No socket write, feedback or nested send here. FIN is applied only by
    // finish_receive after the write cursor actually reaches the final offset.
    pub(super) fn receive_reliable(&mut self, f: &Frame, n: &Negotiated) -> Result<()> {
        let fields = n.fields(f)?;
        match f.op.as_str() {
            "BYTES" => {
                let offset = fields[0].u()?;
                let data = fields[1].b()?.clone();
                if n.p != Protocol::Anchor && offset != self.accepted {
                    return Err(Error::Offset.into());
                }
                if n.p == Protocol::Quota && checked_add(offset, data.len())? > self.rx_limit {
                    return Err(Error::Limit.into());
                }
                if n.repair {
                    self.repairs.plain(checked_add(offset, data.len())?)?
                }
                self.queue_bytes(offset, data, n.window)?;
            }
            "COMMIT" => {
                let cursor = fields[0].u()?;
                let fin = n.p == Protocol::Anchor && fields[1].boolean()?;
                self.tx.acknowledge(cursor, fin)?;
                self.pages.retain(|_, page| page.end > cursor);
            }
            "GRANT" if n.p == Protocol::Quota => {
                let grant = fields[0].u()?;
                if grant > checked_add(self.credit.sent, n.window)? {
                    return Err(Error::Limit.into());
                }
                self.credit.grant(grant)?;
            }
            "FIN" => {
                let final_offset = fields[0].u()?;
                if final_offset < self.accepted
                    || self.pending_fin.is_some_and(|old| old != final_offset)
                    || (!n.repair && final_offset != self.accepted)
                    || (n.repair && final_offset != self.repairs.expected_end())
                {
                    return Err(Error::Offset.into());
                }
                self.pending_fin = Some(final_offset);
            }
            "FIN_ACK" => {
                let offset = fields[0].u()?;
                if self.tx.fin != Some(offset) {
                    return Err(Error::Offset.into());
                }
                self.tx.acknowledge(offset, true)?;
                self.pages.clear();
            }
            "RESET" => return Err(Error::parse(fields[0].t()?).into()),
            _ => return Err(Error::Protocol.into()),
        }
        Ok(())
    }
}
