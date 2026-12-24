//! Deployment resource limits; identity quotas are optional, never protocol constants.
use super::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientResources {
    /// Optional administrative ceiling; zero relies on the buffer reservation budget.
    pub flows: usize,
    pub buffer_bytes: usize,
    pub pending: usize,
    pub queue_ms: u64,
    /// Zero uses only negotiated HTTP/QUIC stream credit.
    pub streams: usize,
}
impl Default for ClientResources {
    fn default() -> Self {
        Self {
            flows: 0,
            buffer_bytes: 32 * 1024 * 1024,
            pending: 16,
            queue_ms: 2000,
            streams: 0,
        }
    }
}
impl ClientResources {
    pub(super) fn validate(&self) -> Result<()> {
        if self.flows > 1024
            || !(4 * 1024 * 1024..=128 * 1024 * 1024).contains(&self.buffer_bytes)
            || self.streams > 128
            || self.pending > 16
            || self.queue_ms > 2000
        {
            return Err(Error::Config(
                "client resources exceed bounded flow/queue limits",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerResources {
    pub flows: usize,
    pub buffer_bytes: usize,
    /// None shares the global pool without an additional identity ceiling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_flows: Option<usize>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub device_overrides: BTreeMap<String, usize>,
    pub pending: usize,
    /// Zero shares the global wait queue. This does not count active requests.
    pub device_pending: usize,
    pub queue_ms: u64,
}
impl Default for ServerResources {
    fn default() -> Self {
        Self {
            flows: 0,
            buffer_bytes: 64 * 1024 * 1024,
            device_flows: None,
            device_overrides: BTreeMap::new(),
            pending: 16,
            device_pending: 0,
            queue_ms: 2000,
        }
    }
}
impl ServerResources {
    pub(super) fn validate(&self, devices: &[super::Device]) -> Result<()> {
        let ceiling = if self.flows == 0 { 1024 } else { self.flows };
        if self.flows > 1024
            || !(4 * 1024 * 1024..=128 * 1024 * 1024).contains(&self.buffer_bytes)
            || self.pending > 64
            || self.device_pending > self.pending
            || self.queue_ms > 2000
            || self.device_flows.is_some_and(|n| n == 0 || n > ceiling)
            || self.device_overrides.len() > 16
            || self
                .device_overrides
                .iter()
                .any(|(id, n)| *n == 0 || *n > ceiling || !devices.iter().any(|d| &d.id == id))
        {
            return Err(Error::Config("invalid bounded server resource limits"));
        }
        Ok(())
    }
}
