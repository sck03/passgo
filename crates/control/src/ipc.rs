use crate::{Request, Response, VERSION};
use std::{future::Future, io, pin::Pin, sync::Arc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
pub type Handler =
    Arc<dyn Fn(Request) -> Pin<Box<dyn Future<Output = Response> + Send>> + Send + Sync>;
const MAX_MESSAGE: usize = 65536;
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
    let bytes = tokio::time::timeout(Duration::from_secs(5), read(&mut io)).await??;
    let response = match serde_json::from_slice::<Request>(&bytes) {
        Ok(req) if req.version == VERSION => {
            tokio::time::timeout(Duration::from_secs(35), handler(req))
                .await
                .unwrap_or_else(|_| Response::error("TIMEOUT"))
        }
        _ => Response::error("VERSION_OR_REQUEST"),
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        write(&mut io, &serde_json::to_vec(&response)?),
    )
    .await?
}
async fn request_io<S: AsyncRead + AsyncWrite + Unpin>(
    mut io: S,
    request: Request,
) -> io::Result<Response> {
    write(&mut io, &serde_json::to_vec(&request)?).await?;
    let response: Response = serde_json::from_slice(&read(&mut io).await?)?;
    if response.version != VERSION {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(response)
}
#[cfg(unix)]
pub async fn serve(path: &str, handler: Handler) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::path::Path::new(path);
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    if !parent.exists() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    if std::fs::metadata(parent)?.permissions().mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let listener = tokio::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let _cleanup = Cleanup(path.to_owned());
    let slots = Arc::new(tokio::sync::Semaphore::new(16));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},accepted=listener.accept()=>{let(io,_)=accepted?;let Ok(permit)=slots.clone().try_acquire_owned()else{continue};let h=handler.clone();tasks.spawn(async move{let _permit=permit;let _=serve_io(io,h).await;});}}
    }
}
#[cfg(unix)]
struct Cleanup(std::path::PathBuf);
#[cfg(unix)]
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
#[cfg(unix)]
pub async fn request(path: &str, request: Request) -> io::Result<Response> {
    request_io(tokio::net::UnixStream::connect(path).await?, request).await
}

#[cfg(windows)]
pub async fn serve(path: &str, handler: Handler) -> io::Result<()> {
    let slots = Arc::new(tokio::sync::Semaphore::new(16));
    let mut pipe = secure_pipe(path, true)?;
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
pub async fn request(path: &str, request: Request) -> io::Result<Response> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
            Ok(pipe) => return request_io(pipe, request).await,
            Err(e) if e.raw_os_error() == Some(231) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
