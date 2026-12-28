use super::{BoxIo, Context, FlowGuard};
use crate::{
    Error, Result,
    session::{Link, tcp::TcpState},
};
use std::time::Duration;
use tokio::net::TcpStream;

#[allow(clippy::large_enum_variant)]
enum TcpInner {
    Proxy { link: Link, context: Context },
    Direct(TcpStream, passgo_protocol::quota::Class),
}
/// Per-flow payload credit, independent of HTTP and socket buffering.
#[derive(Debug)]
pub struct TcpWindows {
    pub initial: usize,
    pub negotiated: usize,
    pub send_peak: usize,
    pub receive_peak: usize,
}

pub struct TcpTunnel {
    inner: TcpInner,
    guard: FlowGuard,
}
pub(super) fn lost(e: &Error) -> bool {
    matches!(
        e,
        Error::Transport(
            passgo_transport::Error::Closed
                | passgo_transport::Error::Eof
                | passgo_transport::Error::Io(_)
                | passgo_transport::Error::Connect
                | passgo_transport::Error::Timeout
        )
    )
}

async fn forward_proxy(
    io: BoxIo,
    mut link: Link,
    context: Context,
    guard: &FlowGuard,
) -> Result<TcpWindows> {
    let mut state = TcpState::new(io, &link)?;
    let (initial, _) = state.window_sizes();
    let negotiated = link.n.window;
    let mut quality = Some(super::quality::TcpQuality::default());
    loop {
        let quiescent = state.quiescent(&link);
        let result = match state.next(&mut link).await {
            Ok(input) => {
                let now = std::time::Instant::now();
                if let Some(q) = &mut quality {
                    q.begin(&input, quiescent, now);
                }
                if let Some(sample) = quality.as_mut().and_then(|q| q.input(&input, now)) {
                    context.observe(link.stream.carrier, sample).await;
                }
                let result = state.process(input, &mut link).await;
                if let Some(q) = &mut quality
                    && let Some(sample) = q.progress(
                        state.committed_upload(&link.n),
                        state.rx.written,
                        std::time::Instant::now(),
                        link.local_budget_wait(),
                    )
                {
                    context.observe(link.stream.carrier, sample).await;
                }
                result
            }
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            if !link.n.p.descriptor().resume || !lost(&e) {
                let _ = crate::session::close::reject(&mut link, crate::session::reason(&e)).await;
                return Err(e);
            }
            // Keep the same socket and absolute deadline through STATUS, ATTACH and replay.
            guard.recovering(&link, &e);
            quality = None;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                let (next, cursor, fin) = context
                    .recover_before(&link.n, state.rx.written, state.rx.fin, deadline)
                    .await?;
                link = next;
                match tokio::time::timeout_at(deadline, state.resume(cursor, fin, &link))
                    .await
                    .map_err(|_| passgo_protocol::Error::Expired)?
                {
                    Ok(()) => {
                        guard.reattached(&link);
                        break;
                    }
                    Err(e) if lost(&e) => tokio::time::sleep(Duration::from_millis(100)).await,
                    Err(e) => return Err(e),
                }
            }
        }
        if state.finished() {
            state.finish_confirmed(&mut link).await?;
            if let Some(sample) = quality.and_then(|q| q.goodput()) {
                context.observe(link.stream.carrier, sample).await;
            }
            let (send_peak, receive_peak) = state.window_sizes();
            return Ok(TcpWindows {
                initial,
                negotiated,
                send_peak,
                receive_peak,
            });
        }
    }
}
impl TcpTunnel {
    pub fn flow_id(&self) -> u64 {
        self.guard.id
    }
    pub(super) fn proxy(link: Link, context: Context, guard: FlowGuard) -> Self {
        Self {
            inner: TcpInner::Proxy { link, context },
            guard,
        }
    }
    pub(super) fn direct(
        socket: TcpStream,
        guard: FlowGuard,
        class: passgo_protocol::quota::Class,
    ) -> Self {
        Self {
            inner: TcpInner::Direct(socket, class),
            guard,
        }
    }
    pub async fn forward(self, socket: TcpStream) -> Result<()> {
        self.forward_io(Box::new(socket)).await
    }
    pub async fn forward_io(self, io: BoxIo) -> Result<()> {
        self.forward_io_with_windows(io).await.map(|_| ())
    }
    /// Read the final high-water marks without sampling the forwarding loop.
    /// Direct TCP has no protocol credit, so it returns None.
    pub async fn forward_io_with_windows(self, io: BoxIo) -> Result<Option<TcpWindows>> {
        let Self { inner, mut guard } = self;
        let mut io = guard.meter(io);
        let result = tokio::select! { biased;
            _ = guard.cancel.cancelled() => Err(Error::Cancelled),
            result = async {
                match inner {
                    TcpInner::Direct(mut socket, class) => {
                        let budget = &guard.client.budget;
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let (mut read, mut write) = tokio::io::split(&mut io);
                        let (mut remote_read, mut remote_write) = socket.split();
                        let up = async {
                            let mut buffer = budget.buffer();
                            loop {
                                let n = read.read(&mut buffer).await?;
                                if n == 0 { break; }
                                budget.acquire_for(n, crate::budget::local_owner(), class.into()).await;
                                remote_write.write_all(&buffer[..n]).await?;
                            }
                            remote_write.shutdown().await
                        };
                        let down = async { tokio::io::copy(&mut remote_read, &mut write).await?; write.shutdown().await };
                        tokio::try_join!(up, down)?;
                        Ok(None)
                    }
                    TcpInner::Proxy { link, context } => forward_proxy(io, link, context, &guard).await.map(Some),
                }
            } => result,
        };
        guard.finish(&result);
        result
    }
}
