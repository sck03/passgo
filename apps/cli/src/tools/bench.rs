use super::create;
use crate::Result;
use passgo_core::{
    client::{Client, FlowOptions},
    config::{ClientConfig, Strategy},
};
use passgo_protocol::{Kind, Mode, Protocol, Target};
use passgo_transport::Carrier;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod series;
const UDP_ECHO_TIMEOUT: Duration = Duration::from_secs(5);
const BENCH_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum UdpMode {
    StreamDgram,
    NativeDgram,
}

pub(crate) fn default_udp_mode(carrier: Carrier) -> Mode {
    match carrier {
        Carrier::H2 => Mode::StreamDgram,
        Carrier::H3 => Mode::NativeDgram,
    }
}

fn udp_options(mode: Mode) -> FlowOptions {
    let mut options = FlowOptions::udp(false).require_proxy();
    options.modes.retain(|candidate| *candidate == mode);
    options
}

pub struct Bench {
    pub config: PathBuf,
    pub target: String,
    pub protocol: String,
    pub carrier: String,
    pub bytes: usize,
    pub parallel: usize,
    pub udp: bool,
    pub udp_mode: Option<UdpMode>,
    pub udp_interval_ms: Option<u64>,
    pub output: Option<PathBuf>,
}
pub(crate) fn require_proxy(config: &ClientConfig, target: &Target, kind: Kind) -> Result<()> {
    if config
        .routing
        .decide_flow(&config.rules, target, kind)
        .map(|r| r.action)
        .unwrap_or_default()
        != passgo_core::route::Action::Proxy
    {
        return Err("benchmark target must match a proxy rule; direct/rejected routes are not protocol measurements".into());
    }
    Ok(())
}
pub async fn bench(b: Bench) -> Result<()> {
    if !(1..=8).contains(&b.parallel) || !(1..=536_870_912).contains(&b.bytes) {
        return Err("parallel must be 1..8 and bytes 1..536870912".into());
    }
    let protocol = Protocol::parse(&b.protocol).ok_or("unknown protocol")?;
    let carrier = match b.carrier.as_str() {
        "h2" => Carrier::H2,
        "h3" => Carrier::H3,
        _ => return Err("unknown carrier".into()),
    };
    let mode = match (b.udp, b.udp_mode) {
        (false, None) => Mode::Stream,
        (false, Some(_)) => return Err("--udp-mode requires --udp".into()),
        (true, None) => default_udp_mode(carrier),
        (true, Some(UdpMode::StreamDgram)) => Mode::StreamDgram,
        (true, Some(UdpMode::NativeDgram)) if carrier == Carrier::H3 => Mode::NativeDgram,
        (true, Some(UdpMode::NativeDgram)) => {
            return Err("native-dgram requires --carrier h3".into());
        }
    };
    let (host, port) = b
        .target
        .rsplit_once(':')
        .ok_or("target requires host:port")?;
    let target = Target::new(
        host.trim_start_matches('[').trim_end_matches(']'),
        port.parse()?,
    )?;
    let mut config = ClientConfig::load(&b.config)?;
    require_proxy(&config, &target, if b.udp { Kind::Udp } else { Kind::Tcp })?;
    config.protocols = vec![protocol];
    config.carriers = vec![carrier];
    config.protocol_strategy = Strategy::Manual;
    // A fresh client uses this setting for its own H3 sends. Peer congestion
    // control is independent and cannot be inferred from a negotiated path.
    let client_congestion = config.resources.congestion;
    let client = Client::new(config)?;
    let mut tasks = tokio::task::JoinSet::new();
    let series = b
        .udp_interval_ms
        .map(|ms| series::Plan::new(b.bytes, ms))
        .transpose()?;
    let started = Instant::now();
    for _ in 0..b.parallel {
        let c = client.clone();
        let t = target.clone();
        tasks.spawn(async move {
            if let Some(plan) = series {
                // Preserve independent sibling observations on setup failure.
                Ok(plan.measure(c, t, protocol, carrier, mode).await.unwrap_or_else(|error| {
                    serde_json::json!({"exchange_completed":false, "path_confirmed_at_end":false,
                        "failure":crate::tools::failure_code(error.as_ref()), "echoes":null})
                }))
            } else {
                tokio::time::timeout(BENCH_TIMEOUT, echo(c, t, b.bytes, mode, protocol, carrier))
                    .await?
            }
        });
    }
    let mut samples = Vec::new();
    while let Some(done) = tasks.join_next().await {
        samples.push(done??);
    }
    let seconds = started.elapsed().as_secs_f64();
    let mut report = if let Some(plan) = series {
        plan.report(&b, samples, seconds, &client)
    } else {
        serde_json::json!({"schema":1,"kind":if b.udp{"udp-echo"}else{"tcp-echo"},"protocol":b.protocol,"carrier":b.carrier,
        "parallel":b.parallel,"application_bytes_each_direction":b.bytes*b.parallel,"elapsed_seconds":seconds,
        "application_mbps_each_direction":(b.bytes*b.parallel) as f64*8.0/seconds/1e6,
        "encoded_upload_bytes":client.budget.submitted_bytes(),
        "wan_bytes_measured":false,"samples":samples,"local_backpressure":client.budget.backpressure(),
        "backpressure_scope":"client-local cumulative overlapping waits; transport wait is H2/H3 submission, not isolated flow-control time; peer target writes and TUN queues not measured"})
    };
    if b.udp {
        report["requested_udp_mode"] = mode.text().into();
    }
    if carrier == Carrier::H3 {
        report["configured_client_h3_congestion"] = serde_json::to_value(client_congestion)?;
    }
    let text = serde_json::to_string_pretty(&report)?;
    if let Some(path) = b.output {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        create(&path, text.as_bytes())?;
    }
    println!("{text}");
    if series.is_some() && report["passed"] != true {
        return Err(
            "UDP series incomplete or invalid; unknown deliveries were not replayed".into(),
        );
    }
    Ok(())
}
pub(crate) fn verified_path(
    client: &Client,
    id: u64,
    protocol: Protocol,
    carrier: Carrier,
    mode: Mode,
) -> Result<serde_json::Value> {
    let actual = client
        .flow_view(id)
        .ok_or("measurement flow closed before confirmation")?;
    if actual.protocol != format!("{protocol:?}")
        || actual.carrier != format!("{carrier:?}")
        || actual.mode != mode.text()
    {
        return Err("negotiated path differs from requested measurement".into());
    }
    Ok(
        serde_json::json!({"protocol":actual.protocol,"carrier":actual.carrier,"mode":actual.mode,"node_family":actual.node_family,"negotiated_payload":actual.negotiated_payload}),
    )
}
pub(crate) async fn echo(
    client: std::sync::Arc<Client>,
    target: Target,
    bytes: usize,
    mode: Mode,
    protocol: Protocol,
    carrier: Carrier,
) -> Result<serde_json::Value> {
    let started = Instant::now();
    if mode != Mode::Stream {
        let mut flow = client.open_udp(target, udp_options(mode)).await?;
        let setup = started.elapsed().as_secs_f64();
        let path = verified_path(&client, flow.flow_id(), protocol, carrier, mode)?;
        let id = flow.flow_id();
        let counters = || {
            client
                .flow_view(id)
                .and_then(|v| v.datagrams)
                .map(|d| serde_json::json!(d))
                .into_iter()
                .collect::<Vec<_>>()
        };
        let observation = || {
            client.flow_view(id).map(|v| {
                serde_json::json!({"business_packets":v.udp,"quic_path":v.download_quality,
                                  "h3_connection_records":client.native_datagram_observation(id),
                                  "negotiated_payload":v.negotiated_payload})
            })
        };
        let mut completed = 0;
        let mut latencies = Vec::new();
        while completed < bytes {
            let data: bytes::Bytes = (completed..(completed + 512).min(bytes))
                .map(|i| (i % 251) as u8)
                .collect();
            let at = Instant::now();
            flow.send(data.clone()).await?;
            let reply = tokio::time::timeout(UDP_ECHO_TIMEOUT, flow.recv())
                .await
                .map_err(|_| {
                    let stats = counters();
                    let udp = observation();
                    format!("UDP echo timed out after {completed} verified payload bytes; delivery is unknown and was not replayed; local_udp={}; local_datagrams={}", serde_json::to_string(&udp).unwrap_or_default(), serde_json::to_string(&stats).unwrap_or_default())
                })??;
            if reply != data {
                return Err("UDP echo payload mismatch".into());
            }
            if latencies.len() < 4096 {
                latencies.push(at.elapsed().as_secs_f64() * 1000.0);
            }
            completed += data.len();
        }
        let datagrams = counters();
        let udp = observation();
        verified_path(&client, flow.flow_id(), protocol, carrier, mode)?;
        flow.close().await;
        latencies.sort_by(f64::total_cmp);
        Ok(
            serde_json::json!({"path":path,"setup_seconds":setup,"elapsed_seconds":started.elapsed().as_secs_f64(),"rtt_p95_ms_first_4096":latencies[latencies.len()*95/100],"local_udp":udp,"local_datagrams":datagrams}),
        )
    } else {
        let tunnel = client
            .open_tcp(target, FlowOptions::tcp().require_proxy())
            .await?;
        let setup = started.elapsed().as_secs_f64();
        let path = verified_path(&client, tunnel.flow_id(), protocol, carrier, mode)?;
        let (a, b) = tokio::io::duplex(65536);
        let mut tasks = tokio::task::JoinSet::<Result<()>>::new();
        tasks.spawn(async move {
            tunnel.forward_io(Box::new(b)).await?;
            Ok(())
        });
        let (mut r, mut w) = tokio::io::split(a);
        tasks.spawn(async move {
            let mut offset = 0;
            while offset < bytes {
                let end = (offset + 16384).min(bytes);
                let data: Vec<u8> = (offset..end).map(|i| (i % 251) as u8).collect();
                w.write_all(&data).await?;
                offset = end;
            }
            w.shutdown().await?;
            Ok(())
        });
        let mut buffer = [0; 16384];
        let mut count = 0;
        let mut first = None;
        loop {
            let n = r.read(&mut buffer).await?;
            if n == 0 {
                break;
            }
            first.get_or_insert_with(|| started.elapsed().as_secs_f64());
            if count + n > bytes
                || buffer[..n]
                    .iter()
                    .enumerate()
                    .any(|(i, v)| *v != ((count + i) % 251) as u8)
            {
                return Err("TCP echo payload mismatch".into());
            }
            count += n;
        }
        if count != bytes {
            return Err("TCP echo truncated".into());
        }
        while let Some(done) = tasks.join_next().await {
            done??;
        }
        Ok(
            serde_json::json!({"path":path,"setup_seconds":setup,"first_byte_seconds":first,"elapsed_seconds":started.elapsed().as_secs_f64()}),
        )
    }
}
