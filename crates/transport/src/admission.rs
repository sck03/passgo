//! A peer cannot retain a transport slot indefinitely without authenticating.
use crate::{Carrier, ConnectionReservation, Error, Gateway, Identity, Result};
use std::{future::Future, time::Duration};
use tokio::time::Instant;

pub(crate) struct Admission {
    deadline: Instant,
    authenticated: bool,
    rejected: u8,
    pending: Option<tokio::sync::OwnedSemaphorePermit>,
    reservation: Option<ConnectionReservation>,
    revoked: Option<tokio_util::sync::CancellationToken>,
}
impl Admission {
    pub fn new(pending: tokio::sync::OwnedSemaphorePermit) -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(5),
            authenticated: false,
            rejected: 0,
            pending: Some(pending),
            reservation: None,
            revoked: None,
        }
    }
    pub async fn wait<F: Future>(&self, work: F) -> Result<F::Output> {
        if self.authenticated {
            let revoked = self
                .revoked
                .as_ref()
                .expect("authenticated connection owner");
            tokio::select! { biased;
                _ = revoked.cancelled() => Err(Error::Closed),
                result = work => Ok(result),
            }
        } else {
            tokio::time::timeout_at(self.deadline, work)
                .await
                .map_err(|_| Error::Timeout)
        }
    }
    pub fn authorize(
        &mut self,
        gateway: &Gateway,
        headers: &http::HeaderMap,
        carrier: Carrier,
    ) -> Result<Option<Identity>> {
        let identity = gateway.authorize(headers);
        if identity.is_some() {
            if !self.authenticated {
                self.reservation = Some((gateway.reserve_connection)(carrier).ok_or(Error::Busy)?);
                self.revoked = identity.as_ref().map(|identity| identity.cancel.clone());
                self.pending.take();
            }
            self.authenticated = true;
        } else {
            self.rejected = self.rejected.saturating_add(1);
        }
        Ok(identity)
    }
    pub fn authenticated(&self) -> bool {
        self.authenticated
    }
    pub fn exhausted(&self) -> bool {
        self.rejected >= 8
    }
}
