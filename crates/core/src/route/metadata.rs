//! Optional facts supplied by the local ingress. Never sent to a proxy peer or inferred from ports.
#[cfg(any(feature = "client", test))]
use crate::{Error, Result};
use std::net::SocketAddr;
#[derive(Clone, Default)]
pub struct FlowMetadata {
    pub source: Option<SocketAddr>,
    pub ingress: Option<String>,
    pub application: Option<String>,
    pub process: Option<String>,
}
impl FlowMetadata {
    pub fn ingress(name: &str, source: SocketAddr) -> Self {
        Self {
            source: Some(source),
            ingress: Some(name.into()),
            ..Self::default()
        }
    }
    #[cfg(any(feature = "client", test))]
    pub(crate) fn validate(&self) -> Result<()> {
        if [&self.ingress, &self.application, &self.process]
            .into_iter()
            .flatten()
            .any(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return Err(Error::Config("invalid local flow metadata"));
        }
        Ok(())
    }
}
