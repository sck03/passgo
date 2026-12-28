use crate::Result;
mod persistent;
use passgo_control::Command;
use passgo_core::{
    client::Client,
    config::{ClientConfig, Strategy},
};
use passgo_protocol::{Protocol, Target};
use passgo_transport::Carrier;
use serde_json::json;
use std::{
    io::Write,
    path::PathBuf,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const PROTOCOL_COUNT: usize = Protocol::ALL.len();
const CARRIERS: [Carrier; 2] = [Carrier::H2, Carrier::H3];

fn target(value: &str) -> Result<Target> {
    let (host, port) = value.rsplit_once(':').ok_or("target requires host:port")?;
    Ok(Target::new(host.trim_matches(['[', ']']), port.parse()?)?)
}
fn resource() -> serde_json::Value {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
        return serde_json::Value::Null;
    };
    let mut data = serde_json::Map::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(':')
            && ["VmRSS", "VmHWM", "Threads"].contains(&key)
        {
            data.insert(key.to_owned(), json!(value.trim()));
        }
    }
    json!(data)
}
fn failure_code(error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(error) = error.downcast_ref::<passgo_core::Error>() {
        return match error {
            passgo_core::Error::Protocol(reason) => format!("PROTOCOL_{reason}"),
            passgo_core::Error::Transport(passgo_transport::Error::Io(io))
            | passgo_core::Error::Io(io)
            | passgo_core::Error::Dial(io) => format!("IO_{:?}", io.kind()),
            passgo_core::Error::Transport(reason) => format!("TRANSPORT_{reason}"),
            passgo_core::Error::Config(_) | passgo_core::Error::ConfigField { .. } => {
                "CONFIGURATION".into()
            }
            passgo_core::Error::Rules(_) => "RULES".into(),
            passgo_core::Error::Cancelled => "CANCELLED".into(),
        };
    }
    if let Some(io) = error.downcast_ref::<std::io::Error>() {
        return format!("IO_{:?}", io.kind());
    }
    let text = error.to_string();
    for (prefix, code) in [
        ("UDP echo timed out after ", "UDP_ECHO_TIMEOUT"),
        ("UDP echo payload mismatch", "UDP_ECHO_MISMATCH"),
        ("TCP echo payload mismatch", "TCP_ECHO_MISMATCH"),
        ("TCP echo truncated", "TCP_ECHO_TRUNCATED"),
    ] {
        if text.starts_with(prefix) {
            return code.into();
        }
    }
    "ECHO_FAILED".into()
}
pub async fn run(
    config: PathBuf,
    tcp: String,
    udp: String,
    seconds: u64,
    bytes: usize,
    output: PathBuf,
) -> Result<()> {
    if !(1..=604800).contains(&seconds) || !(1..=1048576).contains(&bytes) {
        return Err("soak bounds: seconds 1..604800, bytes 1..1048576".into());
    }
    let (tcp, udp) = (target(&tcp)?, target(&udp)?);
    let mut cfg = ClientConfig::load(&config)?;
    crate::tools::require_proxy(&cfg, &tcp, passgo_protocol::Kind::Tcp)?;
    crate::tools::require_proxy(&cfg, &udp, passgo_protocol::Kind::Udp)?;
    let client = Client::new(cfg.clone())?;
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut log = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output)?;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let (mut iterations, mut failed) = (0u64, 0u64);
    let mut case_counts = [[0u64; PROTOCOL_COUNT]; CARRIERS.len()];
    let mut last_report = start;
    let mut cancelled = false;
    let mut persistent = persistent::Persistent::start(&client, &mut cfg, &tcp).await?;
    let mut cancelled_flows = 0u64;
    let mut last_cancellation = Instant::now();
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    writeln!(
        log,
        "{}",
        json!({"schema":3,"kind":"start","requested_seconds":seconds,"shared_budget_bps":cfg.upload_bytes_per_second,"bytes":bytes,"wan_bytes_measured":false,"persistent_protocols":PROTOCOL_COUNT,"slow_reader":true,"injected_failures":"local flow cancellation only; physical WAN failure remains unverified"})
    )?;
    'run: while Instant::now() < deadline {
        for (carrier_index, carrier) in CARRIERS.into_iter().enumerate() {
            for (protocol_index, protocol) in Protocol::ALL.into_iter().enumerate() {
                persistent.check()?;
                cfg.protocols = vec![protocol];
                cfg.carriers = vec![carrier];
                cfg.protocol_strategy = Strategy::Manual;
                persistent::apply(&client, &cfg).await?;
                // Rotate cancellation across all protocols while leaving at
                // most one 15-second Anchor lease beside the mixed workload.
                if protocol_index == (cancelled_flows % PROTOCOL_COUNT as u64) as usize
                    && carrier == Carrier::H2
                    && (cancelled_flows == 0
                        || last_cancellation.elapsed() >= Duration::from_secs(20))
                    && deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(20)
                {
                    tokio::time::timeout(
                        Duration::from_secs(15),
                        persistent::cancel_flow(&client, &tcp, protocol),
                    )
                    .await??;
                    cancelled_flows += 1;
                    last_cancellation = Instant::now();
                }
                let case = async {
                    tokio::try_join!(
                        async {
                            crate::tools::echo(
                                client.clone(),
                                tcp.clone(),
                                bytes,
                                false,
                                protocol,
                                carrier,
                            )
                            .await
                            .map_err(|e| ("tcp", e))
                        },
                        async {
                            crate::tools::echo(
                                client.clone(),
                                udp.clone(),
                                2048,
                                true,
                                protocol,
                                carrier,
                            )
                            .await
                            .map_err(|e| ("udp", e))
                        }
                    )
                };
                let result = tokio::select! {
                    _ = &mut stop => {cancelled=true; break 'run;},
                    r=tokio::time::timeout(Duration::from_secs(130),case)=>r,
                };
                let (passed, samples, error, network) = match result {
                    Ok(Ok((tcp, udp))) => (true, json!({"tcp":tcp,"udp":udp}), None, None),
                    Ok(Err((network, error))) => (
                        false,
                        json!(null),
                        Some(failure_code(error.as_ref())),
                        Some(network),
                    ),
                    Err(_) => (false, json!(null), Some("TIMEOUT".into()), None),
                };
                iterations += 1;
                case_counts[carrier_index][protocol_index] += 1;
                if !passed {
                    failed += 1;
                }
                // Keep long acceptance runs bounded: retain every failure and a
                // periodic successful sample, while counting every business case.
                if !passed
                    || iterations <= (PROTOCOL_COUNT * CARRIERS.len()) as u64
                    || last_report.elapsed() >= Duration::from_secs(10)
                {
                    last_report = Instant::now();
                    writeln!(
                        log,
                        "{}",
                        json!({"kind":"sample","iteration":iterations,"elapsed_seconds":start.elapsed().as_secs_f64(),"protocol":format!("{protocol:?}"),"carrier":format!("{carrier:?}"),"passed":passed,"error":error,"network":network,"samples":samples,"encoded_upload_bytes":client.budget.charged.load(Ordering::Relaxed),"resource":resource(),"local_flow_slots":client.snapshot().resources.flows_used})
                    )?;
                    log.flush()?;
                }
                if Instant::now() >= deadline {
                    break;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        tokio::select! { _=&mut stop=>{cancelled=true;break;}, _=tokio::time::sleep(Duration::from_secs(1))=>{} }
    }
    let persistent_cycles = persistent.finish().await?;
    // Allow close records to drain, then verify the shared encoded budget remains idle.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let before = client.budget.charged.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let final_state = client.snapshot();
    let idle = client.budget.charged.load(Ordering::Relaxed) == before
        && final_state.flows.is_empty()
        && final_state.resources.flows_used == 0
        && final_state.budget.pending_jobs == 0;
    let coverage = case_counts.iter().flatten().all(|count| *count > 0) && cancelled_flows > 0;
    let completed = !cancelled && Instant::now() >= deadline && failed == 0 && idle && coverage;
    let by_protocol = |counts: [u64; PROTOCOL_COUNT]| {
        Protocol::ALL
            .into_iter()
            .zip(counts)
            .map(|(p, n)| (p.descriptor().key, n))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let cases = CARRIERS
        .into_iter()
        .zip(case_counts)
        .map(|(carrier, counts)| (format!("{carrier:?}"), by_protocol(counts)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let summary = json!({"kind":"summary","completed":completed,"cancelled":cancelled,"requested_seconds":seconds,"elapsed_seconds":start.elapsed().as_secs_f64(),"iterations":iterations,"failed":failed,"case_counts":cases,"persistent_cycles":by_protocol(persistent_cycles),"cancelled_flows":cancelled_flows,"idle_after_drain":idle,"resource":resource(),"backpressure":client.budget.backpressure()});
    writeln!(log, "{summary}")?;
    log.sync_all()?;
    println!("{summary}");
    client.cancellation().cancel();
    if completed {
        Ok(())
    } else {
        Err("soak acceptance failed or incomplete; inspect bounded JSONL report".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failure_diagnostics_keep_reasons_without_private_error_text() {
        let error = passgo_core::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "private target and token",
        ));
        assert_eq!(failure_code(&error), "IO_ConnectionReset");
        assert_eq!(
            failure_code(&passgo_core::Error::Transport(
                passgo_transport::Error::Closed
            )),
            "TRANSPORT_transport closed"
        );
        let unknown: Box<dyn std::error::Error + Send + Sync> = "private target and token".into();
        assert_eq!(failure_code(unknown.as_ref()), "ECHO_FAILED");
    }
}
