//! A peer cannot retain a transport slot indefinitely without authenticating.
use crate::{
    Carrier, ConnectionReservation, Error, Gateway, Identity, Incoming, Parameters, Result,
};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tokio::time::Instant;

pub enum ConnectionPhase {
    Handshake,
    /// The immutable settings actually advertised in this connection's handshake.
    Authenticated(Carrier, Parameters),
}

pub(crate) type Slot = Box<dyn FnOnce(Incoming) + Send + Sync>;

/// Reserve before confirming CONNECT. The core supplies the credit and keeps
/// it through handoff, including while the request is waiting to be scheduled.
#[derive(Clone)]
pub struct RequestQueue(Arc<dyn Fn() -> Option<Slot> + Send + Sync>);
impl RequestQueue {
    pub fn charged<T: Send + Sync + 'static>(
        reserve: impl Fn() -> Option<T> + Send + Sync + 'static,
    ) -> (Self, mpsc::UnboundedReceiver<(Incoming, T)>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let queue = Self(Arc::new(move || {
            if tx.is_closed() {
                return None;
            }
            let permit = reserve()?;
            let tx = tx.clone();
            Some(Box::new(move |request| {
                let _ = tx.send((request, permit));
            }))
        }));
        (queue, rx)
    }
    pub(crate) fn try_reserve(&self) -> Option<Slot> {
        (self.0)()
    }
}
impl From<mpsc::Sender<Incoming>> for RequestQueue {
    fn from(tx: mpsc::Sender<Incoming>) -> Self {
        Self(Arc::new(move || {
            let slot = tx.clone().try_reserve_owned().ok()?;
            Some(Box::new(move |request| {
                slot.send(request);
            }))
        }))
    }
}

pub(crate) struct Admission {
    deadline: Instant,
    authenticated: bool,
    rejected: u8,
    pending: Option<ConnectionReservation>,
    parameters: Parameters,
    reservation: Option<ConnectionReservation>,
    revoked: Option<tokio_util::sync::CancellationToken>,
}
impl Admission {
    pub fn new(pending: ConnectionReservation, parameters: Parameters) -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(5),
            authenticated: false,
            rejected: 0,
            pending: Some(pending),
            parameters,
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
                let phase = ConnectionPhase::Authenticated(carrier, self.parameters);
                self.reservation = Some((gateway.reserve_connection)(phase).ok_or(Error::Busy)?);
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
