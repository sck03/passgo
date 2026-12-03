//! A peer cannot retain a transport slot indefinitely without authenticating.
use crate::{Error, Gateway, Identity, Result};
use std::{future::Future, time::Duration};
use tokio::time::Instant;

pub(crate) struct Admission {
    deadline: Instant,
    authenticated: bool,
    rejected: u8,
}
impl Admission {
    pub fn new() -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(5),
            authenticated: false,
            rejected: 0,
        }
    }
    pub async fn wait<F: Future>(&self, work: F) -> Result<F::Output> {
        if self.authenticated {
            Ok(work.await)
        } else {
            tokio::time::timeout_at(self.deadline, work)
                .await
                .map_err(|_| Error::Timeout)
        }
    }
    pub fn authorize(&mut self, gateway: &Gateway, headers: &http::HeaderMap) -> Option<Identity> {
        let identity = gateway.authorize(headers);
        if identity.is_some() {
            self.authenticated = true;
        } else {
            self.rejected = self.rejected.saturating_add(1);
        }
        identity
    }
    pub fn exhausted(&self) -> bool {
        self.rejected >= 8
    }
}
