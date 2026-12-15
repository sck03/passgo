use super::Result;
use passgo_core::{
    client::{Client, FlowOptions},
    config::{ClientConfig, Strategy},
};
use passgo_protocol::{Kind, Mode, Protocol, Target};
use passgo_transport::Carrier;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn create(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
pub fn keygen(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let raw = rand::random::<[u8; 32]>();
    create(&dir.join("device-token.hex"), hex::encode(raw).as_bytes())?;
    create(
        &dir.join("device.toml"),
        format!(
            "[[devices]]\nid = \"device-1\"\ntoken_sha256 = \"{}\"\n",
            hex::encode(Sha256::digest(raw))
        )
        .as_bytes(),
    )?;
    println!(
        "created device-token.hex and device.toml in {}",
        dir.display()
    );
    Ok(())
}
pub fn certificate(dir: &Path, names: Vec<String>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let cert = rcgen::generate_simple_self_signed(names)?;
    create(
        &dir.join("server-key.pem"),
        cert.signing_key.serialize_pem().as_bytes(),
    )?;
    create(&dir.join("server.pem"), cert.cert.pem().as_bytes())?;
    println!("created test certificate in {}", dir.display());
    Ok(())
}
pub struct Bench {
    pub config: PathBuf,
    pub target: String,
    pub protocol: String,
    pub carrier: String,
    pub bytes: usize,
    pub parallel: usize,
    pub udp: bool,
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
    let protocol = match b.protocol.as_str() {
        "anchor" => Protocol::Anchor,
        "quota" => Protocol::Quota,
        "folio" => Protocol::Folio,
        _ => return Err("unknown protocol".into()),
    };
    let carrier = match b.carrier.as_str() {
        "h2" => Carrier::H2,
        "h3" => Carrier::H3,
        _ => return Err("unknown carrier".into()),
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
    let client = Client::new(config)?;
    let mut tasks = tokio::task::JoinSet::new();
    let started = Instant::now();
    for _ in 0..b.parallel {
        let c = client.clone();
        let t = target.clone();
        tasks.spawn(async move {
            tokio::time::timeout(
                Duration::from_secs(120),
                echo(c, t, b.bytes, b.udp, protocol, carrier),
            )
            .await?
        });
    }
    let mut samples = Vec::new();
    while let Some(done) = tasks.join_next().await {
        samples.push(done??);
    }
    let seconds = started.elapsed().as_secs_f64();
    let report = serde_json::json!({"schema":1,"kind":if b.udp{"udp-echo"}else{"tcp-echo"},"protocol":b.protocol,"carrier":b.carrier,
        "parallel":b.parallel,"application_bytes_each_direction":b.bytes*b.parallel,"elapsed_seconds":seconds,
        "application_mbps_each_direction":(b.bytes*b.parallel) as f64*8.0/seconds/1e6,
        "encoded_upload_bytes":client.budget.charged.load(std::sync::atomic::Ordering::Relaxed),
        "wan_bytes_measured":false,"samples":samples,"local_backpressure":client.budget.backpressure(),
        "backpressure_scope":"client-local cumulative overlapping waits; transport wait is H2/H3 submission, not isolated flow-control time; peer target writes and TUN queues not measured"});
    let text = serde_json::to_string_pretty(&report)?;
    if let Some(path) = b.output {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        create(&path, text.as_bytes())?;
    }
    println!("{text}");
    Ok(())
}
pub(crate) fn verified_path(
    client: &Client,
    id: u64,
    protocol: Protocol,
    carrier: Carrier,
    udp: bool,
) -> Result<serde_json::Value> {
    let actual = client
        .flow_view(id)
        .ok_or("measurement flow closed before confirmation")?;
    let mode = match (udp, carrier) {
        (false, _) => Mode::Stream,
        (true, Carrier::H2) => Mode::StreamDgram,
        (true, Carrier::H3) => Mode::NativeDgram,
    };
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
    udp: bool,
    protocol: Protocol,
    carrier: Carrier,
) -> Result<serde_json::Value> {
    let started = Instant::now();
    if udp {
        let mut flow = client
            .open_udp(
                target,
                FlowOptions::udp(carrier == Carrier::H3).require_proxy(),
            )
            .await?;
        let setup = started.elapsed().as_secs_f64();
        let path = verified_path(&client, flow.flow_id(), protocol, carrier, true)?;
        let id = flow.flow_id();
        let counters = || {
            client
                .flow_view(id)
                .and_then(|v| v.datagrams)
                .map(|d| {
                    let mut detail = serde_json::json!(d);
                    detail["enqueued"] = serde_json::json!(client.datagrams_enqueued(id));
                    detail
                })
                .into_iter()
                .collect::<Vec<_>>()
        };
        let mut completed = 0;
        let mut latencies = Vec::new();
        while completed < bytes {
            let data: bytes::Bytes = (completed..(completed + 512).min(bytes))
                .map(|i| (i % 251) as u8)
                .collect();
            let at = Instant::now();
            flow.send(data.clone()).await?;
            let reply = tokio::time::timeout(Duration::from_secs(5), flow.recv())
                .await
                .map_err(|_| {
                    let stats = counters();
                    format!("UDP echo timed out after {completed} verified payload bytes; delivery is unknown and was not replayed; local_datagrams={}", serde_json::to_string(&stats).unwrap_or_default())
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
        verified_path(&client, flow.flow_id(), protocol, carrier, true)?;
        flow.close().await;
        latencies.sort_by(f64::total_cmp);
        Ok(
            serde_json::json!({"path":path,"setup_seconds":setup,"elapsed_seconds":started.elapsed().as_secs_f64(),"rtt_p95_ms_first_4096":latencies[latencies.len()*95/100],"local_datagrams":datagrams}),
        )
    } else {
        let tunnel = client
            .open_tcp(target, FlowOptions::tcp().require_proxy())
            .await?;
        let setup = started.elapsed().as_secs_f64();
        let path = verified_path(&client, tunnel.flow_id(), protocol, carrier, false)?;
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
