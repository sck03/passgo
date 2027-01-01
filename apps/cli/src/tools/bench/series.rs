//! Opt-in measurement on one association. Every sequence is sent once, even
//! when earlier replies fail to arrive. The normal echo gate remains strict.
use super::{
    BENCH_TIMEOUT, Bench, Carrier, Client, FlowOptions, Protocol, Result, Target, UDP_ECHO_TIMEOUT,
    verified_path,
};
use bytes::Bytes;
use passgo_core::client::UdpTunnel;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

const PAYLOAD: usize = 512;

#[derive(Clone, Copy)]
pub(super) struct Plan {
    count: usize,
    interval: Duration,
}

impl Plan {
    pub(super) fn new(bytes: usize, interval_ms: u64) -> Result<Self> {
        if bytes == 0 || !bytes.is_multiple_of(PAYLOAD) {
            return Err("UDP series requires --bytes to be a positive multiple of 512".into());
        }
        let count = bytes / PAYLOAD;
        let interval = Duration::from_millis(interval_ms);
        let gaps = u32::try_from(count - 1)?;
        if interval
            .checked_mul(gaps)
            .is_none_or(|duration| duration >= BENCH_TIMEOUT - UDP_ECHO_TIMEOUT)
        {
            return Err("UDP series and its reply window must fit the benchmark timeout".into());
        }
        Ok(Self { count, interval })
    }

    pub(super) async fn measure(
        self,
        client: Arc<Client>,
        target: Target,
        protocol: Protocol,
        carrier: Carrier,
    ) -> Result<Value> {
        let started = Instant::now();
        let mut flow = client
            .open_udp(
                target,
                FlowOptions::udp(carrier == Carrier::H3).require_proxy(),
            )
            .await?;
        let setup = started.elapsed().as_secs_f64();
        let id = flow.flow_id();
        let path = verified_path(&client, id, protocol, carrier, true)?;
        let mut echoes = Echoes::default();
        let failure = match tokio::time::timeout_at(
            started + BENCH_TIMEOUT,
            self.exchange(&mut flow, &mut echoes),
        )
        .await
        {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(crate::tools::failure_code(error.as_ref())),
            Err(_) => Some("BENCH_TIMEOUT".to_owned()),
        };
        let confirmed = verified_path(&client, id, protocol, carrier, true).is_ok();
        let stats = client.flow_view(id);
        // The public echo tag and zero-based index also let an independent
        // echo peer correlate gaps without logging any endpoint or payload.
        // Bound report detail only. Aggregate counters cover the whole run.
        let rtt: Vec<_> = echoes
            .sent
            .iter()
            .take(4096)
            .map(|entry| entry.reply.map(|d| d.as_secs_f64() * 1000.0))
            .collect();
        let sample = json!({
            "path": path, "setup_seconds": setup,
            "series_id": hex::encode(echoes.cookie), "rtt_ms_by_index_first_4096": rtt,
            "observation_seconds": started.elapsed().as_secs_f64() - setup,
            "exchange_completed": failure.is_none(), "failure": failure, "path_confirmed_at_end": confirmed,
            "echoes": echoes.summary(),
            "business_packets": stats.as_ref().and_then(|s| s.udp.as_ref()),
            "native_records": stats.as_ref().and_then(|s| s.datagrams.as_ref()),
            "quic_path": stats.as_ref().and_then(|s| s.download_quality.as_ref()),
            "h3_connection_records": client.native_datagram_observation(id),
        });
        flow.close().await;
        Ok(sample)
    }

    async fn exchange(self, flow: &mut UdpTunnel, echoes: &mut Echoes) -> Result<()> {
        let mut next = Instant::now();
        loop {
            if Instant::now() >= next {
                if echoes.sent.len() == self.count {
                    break;
                }
                let packet = echoes.packet(echoes.sent.len());
                let at = Instant::now();
                flow.send(Bytes::copy_from_slice(&packet)).await?;
                echoes.sent.push(Entry { at, reply: None });
                // An unpaced burst can otherwise fill the reply queue before
                // polling it once. Let the forwarder and reader progress too.
                if self.interval.is_zero() {
                    tokio::select! { biased;
                        data = flow.recv() => echoes.receive(&data?, Instant::now()),
                        _ = tokio::task::yield_now() => {},
                    }
                }
                next = if echoes.sent.len() == self.count {
                    at + UDP_ECHO_TIMEOUT
                } else {
                    // Do not compensate for a stalled sender with a catch-up burst.
                    Instant::now() + self.interval
                };
                continue;
            }
            tokio::select! { biased;
                _ = tokio::time::sleep_until(next) => {},
                data = flow.recv() => echoes.receive(&data?, Instant::now()),
            }
        }
        Ok(())
    }

    pub(super) fn report(
        self,
        b: &Bench,
        samples: Vec<Value>,
        seconds: f64,
        client: &Client,
    ) -> Value {
        let passed = samples.len() == b.parallel
            && samples.iter().all(|s| {
                s["exchange_completed"] == true
                    && s["path_confirmed_at_end"] == true
                    && s["echoes"]["timely"] == self.count
                    && s["echoes"]["duplicates"] == 0
                    && s["echoes"]["invalid"] == 0
            });
        json!({
            "schema": 1, "kind": "udp-series", "protocol": b.protocol, "carrier": b.carrier,
            "passed": passed, "parallel": b.parallel, "packets_per_flow": self.count,
            "payload_bytes": PAYLOAD, "interval_ms": self.interval.as_millis(),
            "reply_deadline_ms": UDP_ECHO_TIMEOUT.as_millis(),
            "elapsed_seconds_including_drain": seconds, "samples": samples,
            "client_budget": client.budget.metrics(),
            "local_backpressure": client.budget.backpressure(),
            "wan_bytes_measured": false, "replayed": false,
        })
    }
}

struct Entry {
    at: Instant,
    reply: Option<Duration>,
}

struct Echoes {
    cookie: [u8; 8],
    sent: Vec<Entry>,
    highest: usize,
    duplicates: u64,
    invalid: u64,
    reordered: u64,
}

impl Default for Echoes {
    fn default() -> Self {
        Self {
            cookie: rand::random(),
            sent: Vec::new(),
            highest: 0,
            duplicates: 0,
            invalid: 0,
            reordered: 0,
        }
    }
}

impl Echoes {
    fn packet(&self, index: usize) -> [u8; PAYLOAD] {
        let mut data = [0; PAYLOAD];
        data[..8].copy_from_slice(&self.cookie);
        data[8..16].copy_from_slice(&(index as u64).to_be_bytes());
        for (i, byte) in data[16..].iter_mut().enumerate() {
            *byte = (i.wrapping_add(index) % 251) as u8;
        }
        data
    }

    fn receive(&mut self, data: &[u8], now: Instant) {
        let seq = data
            .get(8..16)
            .and_then(|s| s.try_into().ok())
            .map(u64::from_be_bytes)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n < self.sent.len() && data == self.packet(n));
        let Some(index) = seq else {
            self.invalid += 1;
            return;
        };
        let entry = &mut self.sent[index];
        if entry.reply.is_some() {
            self.duplicates += 1;
            return;
        }
        entry.reply = Some(now.saturating_duration_since(entry.at));
        self.reordered += u64::from(index < self.highest);
        self.highest = self.highest.max(index);
    }

    fn summary(&self) -> Value {
        let mut timely = 0;
        let mut late = 0;
        let mut first_gap = None;
        let mut after_gap = 0;
        let mut longest_gap = 0;
        let mut gap = 0;
        for (i, entry) in self.sent.iter().enumerate() {
            if entry.reply.is_some_and(|rtt| rtt < UDP_ECHO_TIMEOUT) {
                timely += 1;
                after_gap += usize::from(first_gap.is_some());
                gap = 0;
            } else {
                first_gap.get_or_insert(i);
                late += usize::from(entry.reply.is_some());
                gap += 1;
                longest_gap = longest_gap.max(gap);
            }
        }
        json!({
            "accepted": self.sent.len(), "timely": timely, "late": late,
            "missing_at_end": self.sent.len() - timely - late,
            "duplicates": self.duplicates, "invalid": self.invalid, "reordered": self.reordered,
            "first_unanswered_or_late_index": first_gap, "timely_after_first_gap": after_gap,
            "longest_gap": longest_gap,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_late_reordered_duplicate_and_invalid_echoes_are_distinct() {
        let mut e = Echoes::default();
        let at = Instant::now();
        for _ in 0..6 {
            e.sent.push(Entry { at, reply: None });
        }
        for i in [0, 5, 2, 2, 4] {
            e.receive(&e.packet(i), at + Duration::from_millis(20));
        }
        e.receive(&e.packet(3), at + UDP_ECHO_TIMEOUT);
        e.receive(&[], at);
        e.receive(&e.packet(6), at);
        let mut corrupt = e.packet(1);
        corrupt[PAYLOAD - 1] ^= 1;
        e.receive(&corrupt, at);
        corrupt = e.packet(1);
        corrupt[0] ^= 1;
        e.receive(&corrupt, at);
        assert_eq!(
            e.summary(),
            json!({
                "accepted": 6, "timely": 4, "late": 1, "missing_at_end": 1,
                // Indices 2, 4 and the late 3 all arrived behind index 5.
                "duplicates": 1, "invalid": 4, "reordered": 3,
                "first_unanswered_or_late_index": 1, "timely_after_first_gap": 3,
                "longest_gap": 1,
            })
        );
    }

    #[test]
    fn reject_invalid_or_unfinishable_series_before_dialling() {
        assert!(Plan::new(0, 0).is_err());
        assert!(Plan::new(PAYLOAD - 1, 0).is_err());
        assert!(Plan::new(PAYLOAD * 3, u64::MAX).is_err());
        assert!(Plan::new(PAYLOAD * 64, 2000).is_err());
        assert!(Plan::new(PAYLOAD * 64, 180).is_ok());
        assert!(Plan::new(PAYLOAD * 64, 0).is_ok());
    }
}
