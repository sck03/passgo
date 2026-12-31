//! Deployment resource limits; identity quotas are optional, never protocol constants.
use super::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientResources {
    pub congestion: passgo_transport::Congestion,
    /// Optional administrative ceiling; zero relies on the buffer reservation budget.
    pub flows: usize,
    pub buffer_bytes: usize,
    /// Zero chooses a per-flow ceiling from the effective shared budget.
    pub window_bytes: usize,
    /// Missing adapts to the live budget. An explicit zero disables queuing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<usize>,
    pub queue_ms: u64,
    /// Zero uses only negotiated HTTP/QUIC stream credit.
    pub streams: usize,
}
impl Default for ClientResources {
    fn default() -> Self {
        Self {
            congestion: Default::default(),
            flows: 0,
            buffer_bytes: 0,
            window_bytes: 0,
            pending: None,
            queue_ms: 2000,
            streams: 0,
        }
    }
}
impl ClientResources {
    pub fn validate(&self) -> Result<()> {
        if self.flows > usize::MAX / 16
            || !valid_buffer(self.buffer_bytes)
            || !valid_window(self.window_bytes)
            || self.streams > usize::MAX / 16
            || self.pending.is_some_and(|n| n > usize::MAX / 16)
            || self.queue_ms > 2000
        {
            return Err(Error::Config(
                "client resources exceed bounded flow/queue limits",
            ));
        }
        Ok(())
    }
    pub fn buffer_limit(&self) -> usize {
        if self.buffer_bytes == 0 {
            passgo_socket::memory::budget(false)
        } else {
            self.buffer_bytes
        }
    }
    pub fn window_limit(&self, budget: usize) -> usize {
        window_limit(self.window_bytes, budget)
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerResources {
    pub congestion: passgo_transport::Congestion,
    pub flows: usize,
    pub buffer_bytes: usize,
    pub window_bytes: usize,
    /// None shares the global pool without an additional identity ceiling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_flows: Option<usize>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub device_overrides: BTreeMap<String, usize>,
    /// Missing adapts to the live budget. An explicit zero disables queuing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<usize>,
    /// Zero shares the global wait queue. This does not count active requests.
    pub device_pending: usize,
    pub queue_ms: u64,
}
impl Default for ServerResources {
    fn default() -> Self {
        Self {
            congestion: Default::default(),
            flows: 0,
            buffer_bytes: 0,
            window_bytes: 0,
            device_flows: None,
            device_overrides: BTreeMap::new(),
            pending: None,
            device_pending: 0,
            queue_ms: 2000,
        }
    }
}
impl ServerResources {
    pub fn validate(&self, devices: &[impl DeviceIdentity]) -> Result<()> {
        let ceiling = if self.flows == 0 {
            usize::MAX / 16
        } else {
            self.flows
        };
        if self.flows > usize::MAX / 16
            || !valid_buffer(self.buffer_bytes)
            || !valid_window(self.window_bytes)
            || self
                .pending
                .is_some_and(|n| n > usize::MAX / 16 || self.device_pending > n)
            || self.device_pending > usize::MAX / 16
            || self.queue_ms > 2000
            || self.device_flows.is_some_and(|n| n == 0 || n > ceiling)
            || self.device_overrides.len() > 16
            || self.device_overrides.iter().any(|(id, n)| {
                *n == 0 || *n > ceiling || !devices.iter().any(|d| d.device_id() == id.as_str())
            })
        {
            return Err(Error::Config("invalid bounded server resource limits"));
        }
        Ok(())
    }
    pub fn buffer_limit(&self) -> usize {
        if self.buffer_bytes == 0 {
            passgo_socket::memory::budget(true)
        } else {
            self.buffer_bytes
        }
    }
    pub fn window_limit(&self, budget: usize) -> usize {
        window_limit(self.window_bytes, budget)
    }
}

fn valid_buffer(bytes: usize) -> bool {
    bytes == 0 || (4 * 1024 * 1024..=usize::MAX / 16).contains(&bytes)
}
fn valid_window(bytes: usize) -> bool {
    bytes == 0 || (4096..=usize::MAX / 16).contains(&bytes)
}
fn window_limit(configured: usize, budget: usize) -> usize {
    let automatic = (budget / 8).max(passgo_protocol::WINDOW);
    if configured == 0 {
        automatic
    } else {
        configured.min(automatic)
    }
}

pub trait DeviceIdentity {
    fn device_id(&self) -> &str;
}
