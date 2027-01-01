//! One bounded application stream per registered protocol on the same client and budget.
use super::*;
use passgo_core::client::FlowOptions;
use std::sync::{Arc, atomic::AtomicU64};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub(super) struct Persistent {
    tasks: JoinSet<Result<()>>,
    stop: CancellationToken,
    cycles: Arc<[AtomicU64; PROTOCOL_COUNT]>,
}
impl Persistent {
    pub async fn start(
        client: &Arc<Client>,
        config: &mut ClientConfig,
        target: &Target,
    ) -> Result<Self> {
        let mut this = Self {
            tasks: JoinSet::new(),
            stop: CancellationToken::new(),
            cycles: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
        };
        for (index, protocol) in Protocol::ALL.into_iter().enumerate() {
            config.protocols = vec![protocol];
            config.carriers = vec![Carrier::H2];
            config.protocol_strategy = Strategy::Manual;
            apply(client, config).await?;
            let tunnel = client
                .open_tcp(target.clone(), FlowOptions::tcp().require_proxy())
                .await?;
            crate::tools::verified_path(
                client,
                tunnel.flow_id(),
                protocol,
                Carrier::H2,
                Mode::Stream,
            )?;
            let (app, core) = tokio::io::duplex(8192);
            let stop = this.stop.clone();
            let cycles = this.cycles.clone();
            this.tasks.spawn(async move {
                let business = async {
                    let (mut read, mut write) = tokio::io::split(app);
                    while !stop.is_cancelled() {
                        let value = (cycles[index].load(Ordering::Relaxed) % 251) as u8;
                        let cycle = async {
                            tokio::try_join!(async {
                                for _ in 0..8 { write.write_all(&[value; 16384]).await?; }
                                Ok::<_, std::io::Error>(())
                            }, async {
                                let mut chunk = [0; 1024];
                                for _ in 0..128 {
                                    read.read_exact(&mut chunk).await?;
                                    if chunk.iter().any(|byte| *byte != value) {
                                        return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
                                    }
                                    // One deliberately slow consumer exercises pending writes.
                                    if index == 1 { tokio::time::sleep(Duration::from_millis(2)).await; }
                                }
                                Ok(())
                            })?;
                            Ok::<_, std::io::Error>(())
                        };
                        tokio::time::timeout(Duration::from_secs(30), cycle).await??;
                        cycles[index].fetch_add(1, Ordering::Relaxed);
                        tokio::select! { _=stop.cancelled()=>{}, _=tokio::time::sleep(Duration::from_millis(25))=>{} }
                    }
                    write.shutdown().await?;
                    if read.read(&mut [0]).await? != 0 { return Err("persistent stream trailing bytes".into()); }
                    Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
                };
                tokio::try_join!(business, async { tunnel.forward_io(Box::new(core)).await?; Ok(()) })?;
                Ok(())
            });
        }
        Ok(this)
    }
    pub fn check(&mut self) -> Result<()> {
        if let Some(done) = self.tasks.try_join_next() {
            done??;
            return Err("persistent stream stopped before drain".into());
        }
        Ok(())
    }
    pub async fn finish(mut self) -> Result<[u64; PROTOCOL_COUNT]> {
        self.stop.cancel();
        while let Some(done) =
            tokio::time::timeout(Duration::from_secs(35), self.tasks.join_next()).await?
        {
            done??;
        }
        let counts = std::array::from_fn(|index| self.cycles[index].load(Ordering::Relaxed));
        if counts.contains(&0) {
            return Err("persistent protocol workload incomplete".into());
        }
        Ok(counts)
    }
}
pub(super) async fn apply(client: &Arc<Client>, config: &ClientConfig) -> Result<()> {
    let state = client.snapshot();
    let response = client
        .command(Command::Apply {
            expected_instance: state.instance,
            expected_generation: state.generation,
            configuration: toml::to_string(config)?,
        })
        .await;
    if let Some(error) = response.error {
        return Err(error.into());
    }
    Ok(())
}
/// An explicit abandoned flow is never retried; the next test opens a new flow.
pub(super) async fn cancel_flow(
    client: &Arc<Client>,
    target: &Target,
    protocol: Protocol,
) -> Result<()> {
    let tunnel = client
        .open_tcp(target.clone(), FlowOptions::tcp().require_proxy())
        .await?;
    crate::tools::verified_path(
        client,
        tunnel.flow_id(),
        protocol,
        Carrier::H2,
        Mode::Stream,
    )?;
    let (mut app, core) = tokio::io::duplex(1024);
    let mut tasks = JoinSet::new();
    tasks.spawn(tunnel.forward_io(Box::new(core)));
    app.write_all(&[0; 1024]).await?;
    let mut reply = [0; 1024];
    tokio::time::timeout(Duration::from_secs(5), app.read_exact(&mut reply)).await??;
    if reply != [0; 1024] {
        return Err("cancel fixture echo mismatch".into());
    }
    tasks.abort_all();
    while let Some(done) = tasks.join_next().await {
        match done {
            Err(error) if error.is_cancelled() => {}
            result => {
                result??;
                return Err("cancelled fixture ended before cancellation".into());
            }
        }
    }
    Ok(())
}
