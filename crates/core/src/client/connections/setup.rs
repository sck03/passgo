//! One absolute setup budget per pool acquisition, shared by both IP families.
use super::{Carrier, Client, ConnectionMode, Duration, Error, Ordering, Reject};
use std::sync::atomic::AtomicBool;
use tokio::time::{Instant, timeout_at};

const CARRIER_TRIAL: Duration = Duration::from_secs(2);

pub(super) struct Setup<'a> {
    client: &'a Client,
    carrier: Carrier,
    pub dial_by: Instant,
    finish_by: Instant,
    secure: AtomicBool,
}

impl<'a> Setup<'a> {
    pub fn new(client: &'a Client, carrier: Carrier, mode: ConnectionMode) -> Self {
        let started = Instant::now();
        let finish_by = started + crate::dial::OPEN_TIMEOUT;
        // Leave time for a proven carrier, without shortening the authenticated
        // capabilities request or the sole target OPEN.
        let dial_by = if mode == ConnectionMode::CarrierTrial {
            finish_by.min(started + CARRIER_TRIAL)
        } else {
            finish_by
        };
        Self {
            client,
            carrier,
            dial_by,
            finish_by,
            secure: AtomicBool::new(false),
        }
    }

    fn report(&self, reason: &'static str, stage: &'static str) {
        let carrier = self.carrier;
        self.client
            .event(None, &format!("{reason} carrier={carrier:?} stage={stage}"));
    }

    pub async fn wait<F: Future>(&self, stage: &'static str, work: F) -> Result<F::Output, Reject> {
        self.until(self.dial_by, stage, work).await
    }

    pub async fn capabilities<F: Future>(&self, work: F) -> Result<F::Output, Reject> {
        self.until(self.finish_by, "capabilities", work).await
    }

    async fn until<F: Future>(
        &self,
        by: Instant,
        stage: &'static str,
        work: F,
    ) -> Result<F::Output, Reject> {
        timeout_at(by, work).await.map_err(|_| {
            self.report("SETUP_TIMEOUT", stage);
            Reject::Timeout
        })
    }

    pub fn verified(&self) {
        self.secure.store(true, Ordering::Relaxed);
    }

    // Only report a failed dial, not a losing address in a successful race.
    // This is the furthest verified milestone, not a per-address diagnosis.
    pub fn dial_failed(&self, error: &Error) {
        let stage = if self.secure.load(Ordering::Relaxed) {
            "http-setup"
        } else {
            "handshake"
        };
        match error {
            Error::Protocol(Reject::Timeout)
            | Error::Transport(passgo_transport::Error::Timeout) => {
                self.report("SETUP_TIMEOUT", stage);
            }
            // A peer that never enables extended CONNECT can be silent or
            // explicitly lack support. Neither proves a network timeout.
            Error::Transport(passgo_transport::Error::Capability) => {
                self.report("SETUP_UNAVAILABLE", stage);
            }
            _ => {}
        }
    }
}
