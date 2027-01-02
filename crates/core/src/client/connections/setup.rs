//! One absolute setup budget per pool acquisition, shared by both IP families.
use super::{
    Carrier, Client, ConnectionMode, Duration, Error, Node, Ordering, Reject, authority_at,
};
use passgo_transport::{ClientConnection, ClientTls};
use std::{
    net::SocketAddr,
    sync::{Arc, atomic::AtomicBool},
};
use tokio::time::{Instant, timeout_at};

const CARRIER_TRIAL: Duration = Duration::from_secs(2);
struct ConnectionCount(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for ConnectionCount {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) struct Setup<'a> {
    client: &'a Client,
    carrier: Carrier,
    started: Instant,
    pub dial_by: Instant,
    finish_by: Instant,
    secure: AtomicBool,
    http_ready: AtomicBool,
    log: Option<super::SetupLog<'a>>,
}

impl<'a> Setup<'a> {
    pub fn new(client: &'a Client, carrier: Carrier, mode: ConnectionMode<'_>) -> Self {
        let started = Instant::now();
        let finish_by = started + crate::dial::OPEN_TIMEOUT;
        // Leave time for a proven carrier, without shortening the authenticated
        // capabilities request or the sole target OPEN.
        let dial_by = if matches!(mode, ConnectionMode::CarrierTrial) {
            finish_by.min(started + CARRIER_TRIAL)
        } else {
            finish_by
        };
        Self {
            client,
            carrier,
            started,
            dial_by,
            finish_by,
            secure: AtomicBool::new(false),
            http_ready: AtomicBool::new(false),
            log: None,
        }
    }

    pub fn context(mut self, log: Option<super::SetupLog<'a>>) -> Self {
        self.log = log;
        self
    }

    fn report(&self, reason: &'static str, stage: &'static str, source: &'static str) {
        let carrier = self.carrier;
        let short = format!("{reason} carrier={carrier:?} stage={stage}");
        if let Some(attempt) = self.log {
            let mut log = attempt.context;
            log.setup_failures = attempt.failures.fetch_add(1, Ordering::Relaxed) + 1;
            log.carrier = Some(carrier);
            let origin = log.stage;
            log.stage = stage;
            let trial = self.dial_by != self.finish_by;
            let deadline = if matches!(stage, "capabilities" | "capabilities-refresh") || !trial {
                crate::dial::OPEN_TIMEOUT
            } else {
                CARRIER_TRIAL
            };
            let detail = format!(
                "setup_origin={origin} setup_budget_ms={} setup_trial={trial} setup_elapsed_ms={} setup_source={source} outcome=unknown",
                deadline.as_millis(),
                self.started.elapsed().as_millis()
            );
            self.client
                .event_detail(None, &short, Some(log), reason, &detail);
        } else {
            self.client.event(None, &short);
        }
    }

    pub async fn wait<F: Future>(&self, stage: &'static str, work: F) -> Result<F::Output, Reject> {
        self.until(self.dial_by, stage, work).await
    }

    pub async fn capabilities<F: Future>(&self, work: F) -> Result<F::Output, Reject> {
        self.until(self.finish_by, "capabilities", work).await
    }

    pub async fn refresh_capabilities<F: Future>(&self, work: F) -> Result<F::Output, Reject> {
        self.until(self.finish_by, "capabilities-refresh", work)
            .await
    }

    async fn until<F: Future>(
        &self,
        by: Instant,
        stage: &'static str,
        work: F,
    ) -> Result<F::Output, Reject> {
        timeout_at(by, work).await.map_err(|_| {
            self.report("SETUP_TIMEOUT", stage, "budget");
            Reject::Timeout
        })
    }

    pub fn verified(&self) {
        self.secure.store(true, Ordering::Relaxed);
    }

    // Never send credentials to a losing address. Trials have a shorter
    // transport deadline which must not also shorten capability exchange.
    pub fn overlap_capabilities(&self, addresses: usize) -> bool {
        addresses == 1 && self.carrier == Carrier::H3 && self.dial_by == self.finish_by
    }

    pub async fn connect_candidate(
        &self,
        addr: SocketAddr,
        node: &Node,
        tls: ClientTls,
        capability_token: Option<&str>,
    ) -> passgo_transport::Result<(Arc<ClientConnection>, Option<bytes::Bytes>)> {
        let storage = self
            .client
            .slots
            .try_connection(self.carrier, tls.parameters())
            .ok_or(passgo_transport::Error::Busy)?;
        let count = self.client.connection_count.clone();
        count.fetch_add(1, Ordering::Relaxed);
        let permit = (ConnectionCount(count), storage);
        let name = &node.server_name;
        let verified = || self.verified();
        if let Some(token) = capability_token {
            let (conn, body) = ClientConnection::connect_h3_with_capabilities(
                addr,
                name,
                tls,
                &authority_at(node, addr.port()),
                token,
                verified,
                || self.settings_received(),
            )
            .await?;
            conn.hold_capacity(permit)?;
            Ok((conn, Some(body)))
        } else {
            let conn = ClientConnection::connect_observed(addr, name, tls, verified).await?;
            conn.hold_capacity(permit)?;
            Ok((conn, None))
        }
    }

    pub fn settings_received(&self) {
        self.http_ready.store(true, Ordering::Relaxed);
    }

    pub fn waiting_for_capabilities(&self) -> bool {
        self.http_ready.load(Ordering::Relaxed)
    }

    // Only report a failed dial, not a losing address in a successful race.
    // This is the furthest verified milestone, not a per-address diagnosis.
    pub fn dial_failed(&self, error: &Error) {
        let stage = if self.waiting_for_capabilities() {
            "capabilities"
        } else if self.secure.load(Ordering::Relaxed) {
            "http-setup"
        } else {
            "handshake"
        };
        match error {
            Error::Protocol(Reject::Timeout) => self.report("SETUP_TIMEOUT", stage, "budget"),
            Error::Transport(passgo_transport::Error::Timeout) => {
                self.report("SETUP_TIMEOUT", stage, "transport");
            }
            // A peer that never enables extended CONNECT can be silent or
            // explicitly lack support. Neither proves a network timeout.
            Error::Transport(passgo_transport::Error::Capability) => {
                self.report("SETUP_UNAVAILABLE", stage, "transport");
            }
            _ => {}
        }
    }
}
