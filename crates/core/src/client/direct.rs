//! Reserve a small pair at admission. Each direction grows independently
//! only after a successful full-buffer write, and returns unused credit.
use super::{BoxIo, Client};
use crate::resources::{Pool, WindowReservation};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};

#[derive(Clone, Copy)]
pub(super) struct Capacity {
    pub initial: usize,
    pub limit: usize,
}

pub(super) fn initial(share: usize, limit: usize) -> usize {
    (share / 8)
        .clamp(1024, passgo_protocol::DATA_CHUNK)
        .min(limit)
}

struct Buffer {
    bytes: Vec<u8>,
    capacity: Capacity,
    extra: WindowReservation,
    sparse: u8,
}

impl Buffer {
    fn new(pool: &Arc<Pool>, capacity: Capacity) -> Self {
        Self {
            bytes: vec![0; capacity.initial],
            capacity,
            extra: pool.window(),
            sparse: 0,
        }
    }

    fn written(&mut self, n: usize, elapsed: Duration, pool: &Pool, pressure: bool) {
        let current = self.bytes.len();
        let slow = elapsed >= Duration::from_millis(50);
        let Capacity { initial, limit } = self.capacity;
        if n < current / 4 || slow || pressure {
            self.sparse = self.sparse.saturating_add(1);
            if current > initial && (pressure || slow || self.sparse >= 4) {
                let next = if pressure {
                    initial
                } else {
                    (current / 2).max(initial)
                };
                self.bytes.truncate(next);
                self.bytes.shrink_to_fit();
                self.extra.resize(self.bytes.capacity() - initial);
                self.sparse = 0;
            }
            return;
        }
        self.sparse = 0;
        if n != current || current == limit {
            return;
        }
        let next = (current * 2).min(limit).min(pool.direction_share(false));
        if next > current && self.extra.grow(next - initial) {
            if self.bytes.try_reserve_exact(next - current).is_ok() {
                self.bytes.resize(next, 0);
            } else {
                self.extra.resize(current - initial);
            }
        }
    }
}

async fn copy(
    mut reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    client: &Client,
    capacity: Capacity,
    upload: Option<crate::budget::Traffic>,
) -> std::io::Result<()> {
    let mut buffer = Buffer::new(&client.slots, capacity);
    loop {
        let n = reader.read(&mut buffer.bytes).await?;
        if n == 0 {
            return writer.shutdown().await;
        }
        let started = Instant::now();
        if let Some(class) = upload {
            client
                .budget
                .acquire_for(n, crate::budget::local_owner(), class)
                .await;
        }
        writer.write_all(&buffer.bytes[..n]).await?;
        buffer.written(
            n,
            started.elapsed(),
            &client.slots,
            client.budget.under_memory_pressure(),
        );
    }
}

pub(super) async fn forward(
    io: BoxIo,
    mut socket: TcpStream,
    client: &Client,
    class: passgo_protocol::quota::Class,
    capacity: Capacity,
) -> std::io::Result<()> {
    let (read, write) = tokio::io::split(io);
    let (remote_read, remote_write) = socket.split();
    tokio::try_join!(
        copy(read, remote_write, client, capacity, Some(class.into())),
        copy(remote_read, write, client, capacity, None)
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_progress_grows_and_returns_shared_storage() {
        let pool = Pool::client(&crate::config::ClientResources {
            buffer_bytes: 4 << 20,
            ..Default::default()
        });
        let initial = initial(32 * 1024, 8192);
        assert!(initial < 8192);
        let mut buf = Buffer::new(
            &pool,
            Capacity {
                initial,
                limit: 8192,
            },
        );
        let free = pool.direction_share(false);
        buf.written(initial - 1, Duration::ZERO, &pool, false);
        assert_eq!(buf.bytes.len(), initial);
        buf.written(initial, Duration::ZERO, &pool, false);
        assert_eq!(buf.bytes.len(), 8192);
        assert!(pool.direction_share(false) < free);
        buf.written(8192, Duration::from_secs(1), &pool, false);
        assert_eq!(buf.bytes.len(), initial);
        assert_eq!(pool.direction_share(false), free);
        buf.written(initial, Duration::ZERO, &pool, false);
        buf.written(initial, Duration::ZERO, &pool, true);
        assert_eq!(pool.direction_share(false), free);
        buf.written(initial, Duration::ZERO, &pool, false);
        drop(buf);
        assert_eq!(pool.direction_share(false), free);
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn slow_reader_and_upload_fin_release_the_direct_buffer_budget() {
        use crate::client::FlowOptions;
        let config = toml::from_str(
            r#"
            listen = ["127.0.0.1:0"]
            [routing]
            mode = "direct"
            [resources]
            buffer_bytes = 4194304
            [[nodes]]
            name = "unused"
            host = "127.0.0.1"
            port = 443
            server_name = "localhost"
            token_env = "TOKEN"
        "#,
        )
        .unwrap();
        let client = Client::with_credentials(config, Arc::new(|_| Some("ab".repeat(32)))).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let target =
            passgo_protocol::Target::new(address.ip().to_string(), address.port()).unwrap();
        let flow = client.open_tcp(target, FlowOptions::tcp()).await.unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        let (mut app, io) = tokio::io::duplex(4093);
        let payload: Vec<u8> = (0..=250).cycle().take((2 << 20) + 71).collect();
        let server = async {
            let mut bytes = Vec::new();
            peer.read_to_end(&mut bytes).await.unwrap();
            assert_eq!(bytes, payload);
            peer.write_all(&bytes).await.unwrap();
            peer.shutdown().await.unwrap();
        };
        let application = async {
            app.write_all(&payload).await.unwrap();
            app.shutdown().await.unwrap();
            tokio::time::sleep(Duration::from_millis(75)).await;
            let mut reply = Vec::new();
            app.read_to_end(&mut reply).await.unwrap();
            assert_eq!(reply, payload);
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            let (_, _, forwarded) =
                tokio::join!(server, application, flow.forward_io(Box::new(io)));
            forwarded.unwrap();
        })
        .await
        .unwrap();
        let state = client.snapshot();
        assert_eq!(state.resources.flow_buffer_used, 0);
        assert!(state.flows.is_empty());
    }
}
