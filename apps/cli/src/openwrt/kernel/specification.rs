use super::{MAX_SPEC, Result, Specification};
use std::{
    io::{Read, Write},
    path::Path,
    process::Stdio,
};
pub(in crate::openwrt) async fn prepare(state: &Path, library: &Path) -> Result<()> {
    let owner = crate::openwrt::read(&state.join("owner"), 64)?
        .trim()
        .to_owned();
    let tun = crate::openwrt::read(&state.join("tun"), 32)?
        .trim()
        .to_owned();
    if owner.len() != 39
        || !owner.starts_with("passgo-")
        || !owner[7..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || !crate::router::device(&tun)
    {
        return Err("invalid expected network identity".into());
    }
    let directory = state.join(format!(
        "expected-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    std::fs::create_dir(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    }
    let trace = directory.join("trace");
    let result = async {
        let metadata = std::fs::symlink_metadata(library)?;
        if !metadata.is_file() {
            return Err("missing nft compiler transport".into());
        }
        let status = tokio::process::Command::new("nft")
            .args(["-c", "-f"])
            .arg(state.join("install.nft"))
            .env("LD_PRELOAD", library)
            .env("PASSGO_NFT_TRACE", &trace)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await?;
        if !status.success() {
            return Err("expected nft compilation failed".into());
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&trace)?
            .take((2 * MAX_SPEC + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 2 * MAX_SPEC {
            return Err("expected nft input exceeds bound".into());
        }
        let specification = Specification::from_compiler(&bytes, &owner, &tun)?;
        let bytes = serde_json::to_vec(&specification)?;
        if bytes.len() > MAX_SPEC {
            return Err("expected network specification exceeds bound".into());
        }
        let path = directory.join("specification");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(&path)?;
        output.write_all(&bytes)?;
        output.sync_all()?;
        drop(output);
        let target = state.join("network.expected");
        if std::fs::symlink_metadata(&target).is_ok_and(|m| !m.is_file()) {
            return Err("unexpected network specification owner".into());
        }
        std::fs::rename(&path, target)?;
        Ok(())
    }
    .await;
    for name in ["trace", "specification"] {
        let _ = std::fs::remove_file(directory.join(name));
    }
    let _ = std::fs::remove_dir(directory);
    result
}
