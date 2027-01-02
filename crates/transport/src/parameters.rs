//! Transport policy captured with the configuration, independent of application credit.
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Sample once per new connection. Existing HTTP settings and QUIC credit
/// remain valid even if the available memory changes before authentication.
#[derive(Clone)]
pub struct ListenerSettings {
    pub(crate) sample: Arc<dyn Fn() -> Parameters + Send + Sync>,
    pub(crate) quic: Option<quinn::ServerConfig>,
}
impl ListenerSettings {
    pub fn live(
        tls: Arc<rustls::ServerConfig>,
        sample: impl Fn() -> Parameters + Send + Sync + 'static,
    ) -> crate::Result<Self> {
        Ok(Self {
            sample: Arc::new(sample),
            quic: Some(crate::h3_transport::server_config(tls)?),
        })
    }
    pub fn current(&self) -> Parameters {
        (self.sample)()
    }
}
impl From<Parameters> for ListenerSettings {
    fn from(parameters: Parameters) -> Self {
        Self {
            sample: Arc::new(move || parameters),
            quic: None,
        }
    }
}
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
    budget: usize,
}
impl Default for Parameters {
    fn default() -> Self {
        Self::new(passgo_protocol::WINDOW, Congestion::Cubic)
    }
}
impl Parameters {
    /// Quinn fixes the two datagram buffers at handshake. Grow more slowly
    /// than the whole shared pool so that multiplexing leaves room for flows.
    /// Four minimum QUIC packets cover a burst of original and repair data.
    pub fn datagram_bytes(self) -> usize {
        const BURST: usize = 4 * 1200;
        let window = self.window as usize;
        let share = ((self.budget as u128) * (BURST as u128)).isqrt() as usize;
        window.saturating_add(window / 2).min(share).max(BURST)
    }
    /// HTTP settings are negotiated only once. Each incoming request needs
    /// decoder, header and task storage before flow admission can run.
    pub fn request_credit(self) -> u32 {
        (self.budget / passgo_protocol::WINDOW).clamp(1, u32::MAX as usize) as u32
    }
    pub fn with_budget(mut self, bytes: usize) -> Self {
        self.budget = bytes;
        self
    }

    pub fn new(window: usize, congestion: Congestion) -> Self {
        // HTTP/2's 31-bit flow-control domain also bounds the shared setting.
        Self {
            window: window.clamp(4096, 0x7fff_ffff) as u32,
            congestion,
            budget: window.saturating_mul(8),
        }
    }
    pub(crate) fn connection_window(self) -> u32 {
        self.window
            .saturating_mul(2)
            .clamp(2 * 1024 * 1024, 0x7fff_ffff)
    }
}
