use std::time::Duration;
use tokio::time::Instant;

/// Shared by direct and proxy UDP, regardless of the ingress adapter.
pub(super) struct Idle(Instant);
impl Idle {
    const TIMEOUT: Duration = Duration::from_secs(120);
    pub(super) fn new() -> Self {
        Self(Instant::now() + Self::TIMEOUT)
    }
    pub(super) fn touch(&mut self) {
        self.0 = Instant::now() + Self::TIMEOUT;
    }
    pub(super) fn deadline(&self) -> Instant {
        self.0
    }
}

// A single unicast time query is already complete after its matched reply.
// Close while the transport is still active instead of keeping this one-shot
// TUN mapping around for the full UDP idle period. Keep only the version
// and the eight-byte origin check in memory until the next packet.
pub(super) enum TimeQuery {
    Disabled,
    Initial,
    Pending { version: u8, transmit: [u8; 8] },
}

impl TimeQuery {
    pub(super) fn new(ingress: Option<&str>, port: u16) -> Self {
        if ingress == Some("tun") && port == 123 {
            Self::Initial
        } else {
            Self::Disabled
        }
    }

    pub(super) fn sent(&mut self, packet: &[u8]) {
        if matches!(self, Self::Disabled) {
            return;
        }
        *self = if matches!(self, Self::Initial)
            && packet.len() == 48
            && matches!(packet[0], 0x1b | 0x23)
            && packet[40..] != [0; 8]
        {
            let mut transmit = [0; 8];
            transmit.copy_from_slice(&packet[40..]);
            Self::Pending {
                version: packet[0] & 0x38,
                transmit,
            }
        } else {
            Self::Disabled
        };
    }

    pub(super) fn received(&mut self, packet: &[u8], idle: &mut Idle) {
        if let Self::Pending { version, transmit } = self
            && packet.len() == 48
            && (packet[0] & 0x3f) == (*version | 4)
            && packet[24..32] == *transmit
        {
            idle.0 = Instant::now() + Duration::from_secs(10);
        }
        *self = Self::Disabled;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_one_matching_tun_time_exchange_shortens_the_idle_deadline() {
        let mut query = [0; 48];
        query[0] = 0x23;
        query[47] = 1;
        let mut answer = [0; 48];
        answer[0] = 0x24;
        answer[31] = 1;
        let mut wrong = answer;
        wrong[31] = 2;
        let mut idle = Idle::new();
        for (ingress, port, requests, response, seconds) in [
            ("tun", 123, 1, &answer[..], 10),
            ("tun", 123, 1, &answer[..47], 120),
            ("tun", 123, 1, &wrong[..], 120),
            ("tun", 123, 2, &answer[..], 120),
            ("tun", 443, 1, &answer[..], 120),
            ("socks", 123, 1, &answer[..], 120),
        ] {
            let mut exchange = TimeQuery::new(Some(ingress), port);
            for _ in 0..requests {
                exchange.sent(&query);
                idle.touch();
                assert_eq!(idle.deadline(), Instant::now() + Idle::TIMEOUT);
            }
            idle.touch();
            exchange.received(response, &mut idle);
            assert_eq!(
                idle.deadline(),
                Instant::now() + Duration::from_secs(seconds)
            );
            idle.touch();
            exchange.received(&answer, &mut idle);
            assert_eq!(idle.deadline(), Instant::now() + Idle::TIMEOUT);
        }
    }
}
