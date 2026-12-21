//! OS datagram truncation is packet loss, never permission to replay or reopen.
pub(crate) fn message_too_large(error: &std::io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(10040)
}
