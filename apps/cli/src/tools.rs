use super::Result;
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path};
#[cfg(feature = "client")]
mod bench;
#[cfg(feature = "client")]
pub(crate) use bench::{
    Bench, UdpMode, bench, default_udp_mode, echo, require_proxy, verified_path,
};

/// Stable measurement errors, with no raw transport, target or configuration details.
#[cfg(feature = "client")]
pub(crate) fn failure_code(error: &(dyn std::error::Error + 'static)) -> String {
    if let Some(error) = error.downcast_ref::<passgo_core::Error>() {
        return match error {
            passgo_core::Error::Protocol(reason) => format!("PROTOCOL_{reason}"),
            passgo_core::Error::Transport(passgo_transport::Error::Io(io))
            | passgo_core::Error::Io(io)
            | passgo_core::Error::Dial(io) => format!("IO_{:?}", io.kind()),
            passgo_core::Error::Transport(reason) => format!("TRANSPORT_{reason}"),
            passgo_core::Error::Config(_) | passgo_core::Error::ConfigField { .. } => {
                "CONFIGURATION".into()
            }
            passgo_core::Error::Rules(_) => "RULES".into(),
            passgo_core::Error::Cancelled => "CANCELLED".into(),
        };
    }
    if let Some(io) = error.downcast_ref::<std::io::Error>() {
        return format!("IO_{:?}", io.kind());
    }
    let text = error.to_string();
    for (prefix, code) in [
        ("UDP echo timed out after ", "UDP_ECHO_TIMEOUT"),
        ("UDP echo payload mismatch", "UDP_ECHO_MISMATCH"),
        ("TCP echo payload mismatch", "TCP_ECHO_MISMATCH"),
        ("TCP echo truncated", "TCP_ECHO_TRUNCATED"),
    ] {
        if text.starts_with(prefix) {
            return code.into();
        }
    }
    "ECHO_FAILED".into()
}

fn create(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
pub fn keygen(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let raw = rand::random::<[u8; 32]>();
    create(&dir.join("device-token.hex"), hex::encode(raw).as_bytes())?;
    create(
        &dir.join("device.toml"),
        format!(
            "[[devices]]\nid = \"device-1\"\ntoken_sha256 = \"{}\"\n",
            hex::encode(Sha256::digest(raw))
        )
        .as_bytes(),
    )?;
    println!(
        "created device-token.hex and device.toml in {}",
        dir.display()
    );
    Ok(())
}
pub fn certificate(dir: &Path, names: Vec<String>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let cert = rcgen::generate_simple_self_signed(names)?;
    create(
        &dir.join("server-key.pem"),
        cert.signing_key.serialize_pem().as_bytes(),
    )?;
    create(&dir.join("server.pem"), cert.cert.pem().as_bytes())?;
    println!("created test certificate in {}", dir.display());
    Ok(())
}
