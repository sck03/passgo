use super::Result;
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path};
#[cfg(feature = "client")]
mod bench;
#[cfg(feature = "client")]
pub(crate) use bench::{Bench, bench, echo, require_proxy, verified_path};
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
