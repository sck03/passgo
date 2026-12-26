//! An offline editing lifetime; no proxy runtime, target sockets or UI policy.
use passgo_control::profile::{Action, Request, Response, framing};
use std::{
    io,
    path::{Path, PathBuf},
};
pub(super) fn run(
    config: &Path,
    reader: &mut impl io::Read,
    writer: &mut impl io::Write,
) -> io::Result<()> {
    let mut following = config.to_path_buf();
    for _ in 0..1024 {
        let Some(bytes) = framing::read(reader)? else {
            return Ok(());
        };
        let request = serde_json::from_slice::<Request>(&bytes).ok();
        let target = if request
            .as_ref()
            .is_some_and(|r| matches!(r.action, Action::InspectPage { .. }))
        {
            &following
        } else {
            config
        };
        let response = passgo_core::config::editor::request(target, &bytes);
        if serde_json::from_slice::<Response>(&response).is_ok_and(|r| r.error.is_none())
            && let Some(Request {
                action: Action::Save { output, .. },
                ..
            }) = request
        {
            following = output
                .map(PathBuf::from)
                .unwrap_or_else(|| config.to_path_buf());
        }
        framing::write(writer, &response)?;
    }
    Err(io::ErrorKind::InvalidData.into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiple_requests_keep_boundaries_and_oversized_frames_are_terminal() {
        let request = br#"{"version":1,"action":{"type":"inspect"}}"#;
        let mut wire = Vec::new();
        framing::write(&mut wire, request).expect("first request");
        framing::write(&mut wire, request).expect("second request");
        let mut response = Vec::new();
        run(
            Path::new("missing-profile.toml"),
            &mut &wire[..],
            &mut response,
        )
        .expect("session");
        let mut reader = &response[..];
        assert_eq!(
            framing::read(&mut reader).expect("first reply"),
            framing::read(&mut reader).expect("second reply")
        );
        assert!(framing::read(&mut reader).expect("EOF").is_none());
        let mut output = Vec::new();
        assert!(
            run(
                Path::new("missing-profile.toml"),
                &mut &65537u32.to_be_bytes()[..],
                &mut output
            )
            .is_err()
        );
        assert!(output.is_empty());
    }
}
