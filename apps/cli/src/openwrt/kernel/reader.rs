use super::{Result, invalid};
use std::{io, path::Path, process::Stdio};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin},
    sync::mpsc,
    task::JoinHandle,
};
const LIMIT: usize = 65536;
struct Frame {
    kind: u8,
    query: u16,
    sequence: u32,
    epoch: u64,
    data: Vec<u8>,
}
async fn read_frame(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Frame> {
    let mut header = [0; 24];
    input.read_exact(&mut header).await?;
    if &header[..4] != b"PGNF" || header[4] != 1 || header[5] > 5 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let length = u32::from_be_bytes(
        header[12..16]
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidData)?,
    ) as usize;
    if length > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; length];
    input.read_exact(&mut data).await?;
    Ok(Frame {
        kind: header[5],
        query: u16::from_be_bytes(
            header[6..8]
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidData)?,
        ),
        sequence: u32::from_be_bytes(
            header[8..12]
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidData)?,
        ),
        epoch: u64::from_be_bytes(
            header[16..24]
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidData)?,
        ),
        data,
    })
}
pub(in crate::openwrt) struct Reader {
    child: Child,
    input: ChildStdin,
    frames: mpsc::Receiver<io::Result<Frame>>,
    task: JoinHandle<()>,
    sequence: u32,
    pub epoch: u64,
    pub changed: bool,
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.task.abort();
        let _ = self.child.start_kill();
    }
}
impl Reader {
    pub(in crate::openwrt) async fn spawn(path: &Path) -> Result<Self> {
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_file() {
            return invalid();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.mode() & 0o022 != 0 {
                return invalid();
            }
        }
        let mut child = tokio::process::Command::new(path)
            .arg("--serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().ok_or("missing kernel input")?;
        let mut output = child.stdout.take().ok_or("missing kernel output")?;
        let (tx, frames) = mpsc::channel(8);
        let task = tokio::spawn(async move {
            loop {
                let frame = read_frame(&mut output).await;
                let failed = frame.is_err();
                if tx.send(frame).await.is_err() || failed {
                    break;
                }
            }
        });
        let mut out = Self {
            child,
            input,
            frames,
            task,
            sequence: 0,
            epoch: 0,
            changed: false,
        };
        let ready = out.frames.recv().await.ok_or("kernel collector exited")??;
        if ready.kind != 0 || ready.query != 0 || ready.sequence != 0 || !ready.data.is_empty() {
            return invalid();
        }
        out.epoch = ready.epoch;
        Ok(out)
    }
    fn event(&mut self, frame: Frame) -> Result<()> {
        if frame.kind != 4
            || frame.query != 0
            || frame.sequence != 0
            || frame.data.len() != 1
            || frame.data[0] == 0
            || frame.data[0] & !3 != 0
            || frame.epoch < self.epoch
        {
            return invalid();
        }
        self.epoch = frame.epoch;
        self.changed = true;
        Ok(())
    }
    pub(in crate::openwrt) async fn wait_change(&mut self) -> Result<()> {
        if self.changed {
            self.changed = false;
            return Ok(());
        }
        let frame = self
            .frames
            .recv()
            .await
            .ok_or("kernel collector exited")??;
        self.event(frame)?;
        self.changed = false;
        Ok(())
    }
    pub(in crate::openwrt) fn drain_events(&mut self) -> Result<()> {
        loop {
            match self.frames.try_recv() {
                Ok(frame) => self.event(frame?)?,
                Err(mpsc::error::TryRecvError::Empty) => return Ok(()),
                Err(_) => return Err("kernel collector exited".into()),
            }
        }
    }
    pub(in crate::openwrt) async fn query(
        &mut self,
        query: u16,
        payload: &[u8],
    ) -> Result<Vec<Vec<u8>>> {
        if payload.len() > 4096 {
            return invalid();
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or("kernel query sequence exhausted")?;
        let mut header = [0; 24];
        header[..4].copy_from_slice(b"PGNF");
        header[4] = 1;
        header[5] = 1;
        header[6..8].copy_from_slice(&query.to_be_bytes());
        header[8..12].copy_from_slice(&self.sequence.to_be_bytes());
        header[12..16].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        self.input.write_all(&header).await?;
        self.input.write_all(payload).await?;
        let mut result = Vec::new();
        let mut total = 0;
        loop {
            let frame = self
                .frames
                .recv()
                .await
                .ok_or("kernel collector exited")??;
            if frame.kind == 4 {
                self.event(frame)?;
                continue;
            }
            if frame.query != query || frame.sequence != self.sequence || frame.epoch < self.epoch {
                return invalid();
            }
            self.epoch = frame.epoch;
            match frame.kind {
                2 => {
                    if frame.data.is_empty() {
                        return invalid();
                    }
                    total += frame.data.len() + 24;
                    if total > 1024 * 1024 {
                        return invalid();
                    }
                    result.push(frame.data);
                }
                3 if frame.data.is_empty() => return Ok(result),
                5 if frame.data.len() == 4 => {
                    let code = u32::from_be_bytes(frame.data[..].try_into()?);
                    return Err(io::Error::from_raw_os_error(code as i32).into());
                }
                _ => return invalid(),
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn actual_short_reads_preserve_frames_and_truncation_is_rejected() {
        let (mut output, mut input) = tokio::io::duplex(7);
        let mut header = [0; 24];
        header[..4].copy_from_slice(b"PGNF");
        header[4] = 1;
        header[5] = 2;
        header[12..16].copy_from_slice(&3u32.to_be_bytes());
        let sender = tokio::spawn(async move {
            for b in header.into_iter().chain([1, 2, 3]) {
                output.write_all(&[b]).await.expect("one byte");
            }
        });
        let frame = read_frame(&mut input).await.expect("complete frame");
        assert_eq!(frame.data, [1, 2, 3]);
        sender.await.expect("sender");
        assert!(read_frame(&mut input).await.is_err());
        let (mut output, mut input) = tokio::io::duplex(64);
        header[12..16].copy_from_slice(&65537u32.to_be_bytes());
        output.write_all(&header).await.expect("header");
        assert!(read_frame(&mut input).await.is_err());
        header[4] = 2;
        header[12..16].copy_from_slice(&0u32.to_be_bytes());
        output.write_all(&header).await.expect("version");
        assert!(read_frame(&mut input).await.is_err());
    }
}
