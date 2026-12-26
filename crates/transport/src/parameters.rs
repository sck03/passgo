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
