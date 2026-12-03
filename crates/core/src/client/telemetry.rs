//! Bounded diagnostics; never stores a destination, credential or payload.
use super::*;
use std::{
    collections::VecDeque,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Default)]
pub(super) struct Counters {
    pub upload: AtomicU64,
    pub download: AtomicU64,
}
#[derive(Default)]
pub(super) struct Diagnostics {
    next: u64,
    pub events: VecDeque<passgo_control::EventView>,
}
pub(super) struct FlowRecord {
    pub view: FlowView,
    pub counters: Arc<Counters>,
    pub cancel: CancellationToken,
}
impl FlowRecord {
    pub fn snapshot(&self) -> FlowView {
        let mut view = self.view.clone();
        view.application_upload_bytes = self.counters.upload.load(Ordering::Relaxed);
        view.application_download_bytes = self.counters.download.load(Ordering::Relaxed);
        view
    }
}
impl Client {
    pub(super) fn event(&self, flow_id: Option<u64>, reason: &str) {
        let mut diagnostics = self.diagnostics.write().expect("diagnostics");
        diagnostics.next = diagnostics.next.saturating_add(1);
        let id = diagnostics.next;
        if diagnostics.events.len() == 64 {
            diagnostics.events.pop_front();
        }
        diagnostics.events.push_back(passgo_control::EventView {
            id,
            flow_id,
            reason: reason.into(),
        });
        drop(diagnostics);
        self.changed();
    }
    pub(super) fn opening_result<T>(&self, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            self.event(None, &format!("OPEN_{}", code(error)));
        }
        result
    }
}
pub(super) fn code(error: &Error) -> String {
    match error {
        Error::Cancelled => "CANCELLED".into(),
        Error::Transport(passgo_transport::Error::Tls) => "TLS".into(),
        Error::Transport(passgo_transport::Error::Auth) => "AUTH".into(),
        Error::Transport(passgo_transport::Error::Timeout) => "TIMEOUT".into(),
        Error::Transport(passgo_transport::Error::Closed | passgo_transport::Error::Eof) => {
            "TRANSPORT_CLOSED".into()
        }
        _ => session::reason(error).to_string(),
    }
}
impl FlowGuard {
    pub fn finish(&mut self, result: &Result<()>) {
        self.reason = Some(result.as_ref().map_or_else(code, |_| "COMPLETED".into()));
    }
    pub fn meter(&self, io: BoxIo) -> BoxIo {
        Box::new(Metered {
            io,
            flow: self.counters.clone(),
            total: self.client.traffic.clone(),
        })
    }
    pub fn reattached(&self, link: &Link) {
        let generation = self.client.state().network_generation;
        if let Some(record) = self
            .client
            .flows
            .write()
            .expect("flows lock")
            .get_mut(&self.id)
        {
            record.view.carrier = format!("{:?}", link.stream.carrier);
            record.view.mode = link.n.mode.text().into();
            record.view.node_family = if link.stream.peer.is_ipv6() {
                "IPv6"
            } else {
                "IPv4"
            }
            .into();
            record.view.network_generation = generation;
        }
        self.client.event(Some(self.id), "ANCHOR_REATTACHED");
    }
    pub fn target_family(&self, address: std::net::SocketAddr) {
        if let Some(record) = self
            .client
            .flows
            .write()
            .expect("flows lock")
            .get_mut(&self.id)
        {
            record.view.target_family = if address.is_ipv6() { "IPv6" } else { "IPv4" }.into();
        }
        self.client.changed();
    }
}
struct Metered {
    io: BoxIo,
    flow: Arc<Counters>,
    total: Arc<Counters>,
}
impl AsyncRead for Metered {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.io).poll_read(cx, buffer);
        if matches!(result, Poll::Ready(Ok(()))) {
            let n = (buffer.filled().len() - before) as u64;
            self.flow.upload.fetch_add(n, Ordering::Relaxed);
            self.total.upload.fetch_add(n, Ordering::Relaxed);
        }
        result
    }
}
impl AsyncWrite for Metered {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let result = Pin::new(&mut self.io).poll_write(cx, bytes);
        if let Poll::Ready(Ok(n)) = &result {
            self.flow.download.fetch_add(*n as u64, Ordering::Relaxed);
            self.total.download.fetch_add(*n as u64, Ordering::Relaxed);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
