//! Safe error facts: never raw error strings, addresses, headers or credentials.
use crate::Error;
pub(crate) fn facts(error: &Error) -> String {
    let io = match error {
        Error::Io(io) | Error::Dial(io) | Error::Transport(passgo_transport::Error::Io(io)) => {
            Some(io)
        }
        _ => None,
    };
    if let Some(io) = io {
        let cause = match io.kind() {
            std::io::ErrorKind::ConnectionRefused => "connection-refused",
            std::io::ErrorKind::ConnectionReset => "connection-reset",
            std::io::ErrorKind::ConnectionAborted => "connection-aborted",
            std::io::ErrorKind::NetworkUnreachable => "network-unreachable",
            std::io::ErrorKind::HostUnreachable => "host-unreachable",
            std::io::ErrorKind::TimedOut => "timeout",
            std::io::ErrorKind::PermissionDenied => "permission-denied",
            std::io::ErrorKind::BrokenPipe => "broken-pipe",
            std::io::ErrorKind::UnexpectedEof => "truncated",
            _ => "io",
        };
        return format!(
            "cause={cause} os_error={}",
            io.raw_os_error()
                .map_or_else(|| "unknown".into(), |n| n.to_string())
        );
    }
    let cause = match error {
        Error::Protocol(e) | Error::Transport(passgo_transport::Error::Wire(e)) => e.to_string(),
        Error::Transport(passgo_transport::Error::Tls) => "TLS".into(),
        Error::Transport(passgo_transport::Error::Auth) => "AUTH".into(),
        Error::Transport(passgo_transport::Error::Http) => "HTTP".into(),
        Error::Transport(passgo_transport::Error::Capability) => "CAPABILITY".into(),
        Error::Transport(passgo_transport::Error::Timeout) => "TIMEOUT".into(),
        Error::Transport(passgo_transport::Error::Closed | passgo_transport::Error::Eof) => {
            "TRANSPORT_CLOSED".into()
        }
        Error::Cancelled => "CANCELLED".into(),
        _ => "LOCAL_PREPARATION".into(),
    };
    format!("cause={cause}")
}
