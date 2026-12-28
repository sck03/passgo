//! Transport policy captured with the configuration, independent of application credit.
use serde::{Deserialize, Serialize};
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Congestion {
    #[default]
    Cubic,
    Bbr,
    NewReno,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Parameters {
    pub window: u32,
    pub congestion: Congestion,
}
impl Default for Parameters {
    fn default() -> Self {
        Self {
            window: passgo_protocol::WINDOW as u32,
            congestion: Congestion::Cubic,
        }
    }
}
impl Parameters {
    /// Safety reservation per H3 connection for both Quinn queues and the
    /// aggregate of request inboxes. No individual request reserves this amount.
    pub const DATAGRAM_RESERVATION: usize = 512 * 1024;

    pub(crate) fn datagram_bytes(self) -> usize {
        // Allow a window of originals plus repair / framing headroom even
        // when the consumer pauses. Stream credit reflects the resource pool.
        let window = self.window as usize;
        window
            .saturating_add(window / 2)
            .clamp(4 * 1200, Self::DATAGRAM_RESERVATION / 3)
    }

    pub fn new(window: usize, congestion: Congestion) -> Self {
        // HTTP/2's 31-bit flow-control domain also bounds the shared setting.
        Self {
            window: window.clamp(4096, 0x7fff_ffff) as u32,
            congestion,
        }
    }
    pub(crate) fn connection_window(self) -> u32 {
        self.window
            .saturating_mul(2)
            .clamp(2 * 1024 * 1024, 0x7fff_ffff)
    }
}
