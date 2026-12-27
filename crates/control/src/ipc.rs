use crate::{Request, Response, VERSION};
use std::{future::Future, io, pin::Pin, sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
pub type Handler =
    Arc<dyn Fn(Request) -> Pin<Box<dyn Future<Output = Response> + Send>> + Send + Sync>;
const MAX_MESSAGE: usize = 65536;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const HANDLER_TIMEOUT: Duration = Duration::from_secs(35);
#[cfg(unix)]
mod unix;
async fn read<S: AsyncRead + Unpin>(io: &mut S) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut reader = BufReader::new(io);
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let newline = chunk.iter().position(|b| *b == b'\n');
        let count = newline.unwrap_or(chunk.len());
        if count > MAX_MESSAGE.saturating_sub(bytes.len()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        bytes.extend_from_slice(&chunk[..count]);
        reader.consume(count + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(bytes);
        }
    }
}
async fn write<S: AsyncWrite + Unpin>(io: &mut S, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_MESSAGE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    io.write_all(bytes).await?;
    io.write_all(b"\n").await?;
    io.flush().await
}
async fn serve_io<S: AsyncRead + AsyncWrite + Unpin>(
    mut io: S,
    handler: Handler,
) -> io::Result<()> {
    let bytes = tokio::time::timeout(IO_TIMEOUT, read(&mut io)).await??;
    let response = match serde_json::from_slice::<Request>(&bytes) {
        Ok(req) if req.version == VERSION => tokio::time::timeout(HANDLER_TIMEOUT, handler(req))
            .await
            .unwrap_or_else(|_| Response::error("TIMEOUT")),
        _ => Response::error("VERSION_OR_REQUEST"),
    };
    tokio::time::timeout(IO_TIMEOUT, write(&mut io, &serde_json::to_vec(&response)?)).await?
}
async fn request_io<S: AsyncRead + AsyncWrite + Unpin>(
    mut io: S,
    request: Request,
) -> io::Result<Response> {
    tokio::time::timeout(IO_TIMEOUT, write(&mut io, &serde_json::to_vec(&request)?)).await??;
    // Allow the server to finish its handler and send the framed response. A
    // shorter caller deadline can abandon a configuration that still commits.
    let bytes = tokio::time::timeout(HANDLER_TIMEOUT + IO_TIMEOUT, read(&mut io)).await??;
    let response: Response = serde_json::from_slice(&bytes)?;
    if response.version != VERSION {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(response)
}
/// One bounded exchange. A timeout leaves a mutation's outcome unknown; callers
/// must obtain a fresh snapshot, never automatically replay the command.
pub async fn request(path: &str, request: Request) -> io::Result<Response> {
    let io = tokio::time::timeout(CONNECT_TIMEOUT, connect(path)).await??;
    request_io(io, request).await
}
/// Bind a privileged host monitor's response to its independently owned daemon PID.
#[cfg(target_os = "linux")]
pub async fn request_peer(
    path: &str,
    request: Request,
    uid: u32,
    pid: u32,
) -> io::Result<Response> {
    let stream =
        tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::UnixStream::connect(path)).await??;
    let credentials = stream.peer_cred()?;
    if credentials.uid() != uid
        || credentials
            .pid()
            .is_none_or(|actual| actual <= 0 || actual as u32 != pid)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    request_io(stream, request).await
}
#[cfg(unix)]
pub async fn serve(path: &str, handler: Handler) -> io::Result<()> {
    serve_bound(path, handler, None).await
}
/// Report listener preparation without issuing a dummy control operation.
#[cfg(any(unix, windows))]
pub async fn serve_with_ready(
    path: &str,
    handler: Handler,
    ready: tokio::sync::oneshot::Sender<()>,
) -> io::Result<()> {
    serve_bound(path, handler, Some(ready)).await
}
#[cfg(unix)]
async fn serve_bound(
    path: &str,
    handler: Handler,
    ready: Option<tokio::sync::oneshot::Sender<()>>,
) -> io::Result<()> {
    let path = std::path::Path::new(path);
    let (listener, _owner) = unix::bind(path).await?;
    if let Some(ready) = ready {
        let _ = ready.send(());
    }
    let slots = Arc::new(tokio::sync::Semaphore::new(16));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},accepted=listener.accept()=>{let(io,_)=accepted?;let Ok(permit)=slots.clone().try_acquire_owned()else{continue};let h=handler.clone();tasks.spawn(async move{let _permit=permit;let _=serve_io(io,h).await;});}}
    }
}
#[cfg(unix)]
async fn connect(path: &str) -> io::Result<tokio::net::UnixStream> {
    tokio::net::UnixStream::connect(path).await
}

#[cfg(windows)]
pub async fn serve(path: &str, handler: Handler) -> io::Result<()> {
    serve_bound(path, handler, None).await
}
#[cfg(windows)]
async fn serve_bound(
    path: &str,
    handler: Handler,
    ready: Option<tokio::sync::oneshot::Sender<()>>,
) -> io::Result<()> {
    let slots = Arc::new(tokio::sync::Semaphore::new(16));
    let mut pipe = secure_pipe(path, true)?;
    if let Some(ready) = ready {
        let _ = ready.send(());
    }
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},connected=pipe.connect()=>{connected?;let next=secure_pipe(path,false)?;let io=std::mem::replace(&mut pipe,next);let Ok(permit)=slots.clone().try_acquire_owned()else{continue};let h=handler.clone();tasks.spawn(async move{let _permit=permit;let _=serve_io(io,h).await;});}}
    }
}
#[cfg(windows)]
fn secure_pipe(
    path: &str,
    first: bool,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SECURITY_ATTRIBUTES,
        },
    };
    // Protected DACL: only the object owner and LocalSystem. No remote clients.
    let sddl: Vec<u16> = "D:P(A;;GA;;;SY)(A;;GA;;;OW)\0".encode_utf16().collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: SDDL is NUL terminated; Windows allocates descriptor, freed after synchronous CreateNamedPipe.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .in_buffer_size(MAX_MESSAGE as u32)
            .out_buffer_size(MAX_MESSAGE as u32)
            .create_with_security_attributes_raw(
                path,
                (&mut attributes as *mut SECURITY_ATTRIBUTES).cast(),
            );
        LocalFree(descriptor);
        result
    }
}
#[cfg(windows)]
async fn connect(path: &str) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
            Ok(pipe) => return Ok(pipe),
            Err(e) if e.raw_os_error() == Some(231) => {
                tokio::time::sleep(Duration::from_millis(25)).await
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn snapshot_request() -> Request {
        Request {
            version: VERSION,
            command: crate::Command::Snapshot,
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn actual_unix_peer_must_match_uid_and_pid_before_request_write() {
        use std::os::unix::fs::MetadataExt;
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.local/tests");
        std::fs::create_dir_all(&base).expect("test directory");
        let base = base.canonicalize().expect("absolute directory");
        let name = format!(
            "ipc-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        );
        let path = base.join(name);
        let listener = tokio::net::UnixListener::bind(&path).expect("private peer");
        let uid = std::fs::metadata(&path).expect("socket owner").uid();
        let pid = std::process::id();
        let server = tokio::spawn(async move {
            for expected_request in [true, false, false] {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let request = read(&mut stream).await;
                assert_eq!(request.is_ok(), expected_request);
                if expected_request {
                    write(
                        &mut stream,
                        &serde_json::to_vec(&Response::error("fixture")).expect("response"),
                    )
                    .await
                    .expect("reply");
                }
            }
        });
        let path_text = path.to_str().expect("socket path");
        assert!(
            request_peer(path_text, snapshot_request(), uid, pid)
                .await
                .is_ok()
        );
        for (wrong_uid, wrong_pid) in [(uid + 1, pid), (uid, pid + 1)] {
            assert_eq!(
                request_peer(path_text, snapshot_request(), wrong_uid, wrong_pid)
                    .await
                    .err()
                    .expect("wrong peer")
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        server.await.expect("server");
        std::fs::remove_file(path).expect("remove private socket");
    }

    #[tokio::test(start_paused = true)]
    async fn slow_control_reply_finishes_within_server_deadline() {
        let (client, server) = tokio::io::duplex(4096);
        let handler: Handler = Arc::new(|_| {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(6)).await;
                Response::ok(crate::Snapshot::default())
            })
        });
        let (reply, served) = tokio::join!(
            request_io(client, snapshot_request()),
            serve_io(server, handler)
        );
        served.expect("response written");
        assert!(reply.expect("late but valid response").snapshot.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_request_and_response_have_separate_absolute_deadlines() {
        for (capacity, deadline) in [(1, IO_TIMEOUT), (4096, HANDLER_TIMEOUT + IO_TIMEOUT)] {
            let (client, _stalled_peer) = tokio::io::duplex(capacity);
            let started = tokio::time::Instant::now();
            let error = request_io(client, snapshot_request())
                .await
                .err()
                .expect("timeout");
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert_eq!(started.elapsed(), deadline);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn handler_timeout_response_arrives_before_client_deadline() {
        let (client, server) = tokio::io::duplex(4096);
        let handler: Handler = Arc::new(|_| Box::pin(std::future::pending()));
        let (reply, served) = tokio::join!(
            request_io(client, snapshot_request()),
            serve_io(server, handler)
        );
        served.expect("timeout response written");
        assert_eq!(
            reply.expect("server response").error.as_deref(),
            Some("TIMEOUT")
        );
    }

    #[tokio::test]
    async fn framed_ipc_handles_fragmentation_limits_and_truncation() {
        for (payload, valid) in [
            (b"fragmented request\n".to_vec(), true),
            ([vec![b'x'; MAX_MESSAGE], vec![b'\n']].concat(), true),
            ([vec![b'x'; MAX_MESSAGE + 1], vec![b'\n']].concat(), false),
            (b"truncated".to_vec(), false),
        ] {
            let (mut writer, mut reader) = tokio::io::duplex(127);
            let task = tokio::spawn(async move {
                for chunk in payload.chunks(53) {
                    if writer.write_all(chunk).await.is_err() {
                        break;
                    }
                }
            });
            let result = read(&mut reader).await;
            assert_eq!(result.is_ok(), valid);
            drop(reader);
            task.await.expect("writer task");
        }
    }
}
