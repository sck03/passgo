use std::{env, path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-env-changed=PASSGO_LABEL");
    println!(
        "cargo:rustc-env=PASSGO_LABEL={}",
        env::var("PASSGO_LABEL").unwrap_or_else(|_| "0.2.0-dev".into())
    );
    println!("cargo:rerun-if-changed=assets");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let object = out.join(if msvc { "resources.res" } else { "resources.o" });
    let mut cmd = Command::new(if msvc {
        resource_compiler()
    } else {
        PathBuf::from("windres")
    });
    cmd.current_dir("assets");
    if msvc {
        cmd.arg("/nologo")
            .arg(format!("/fo{}", object.display()))
            .arg("resources.rc");
    } else {
        cmd.args(["-i", "resources.rc", "-O", "coff", "-o"])
            .arg(&object);
    }
    assert!(
        cmd.status()
            .expect("Windows resource compiler (rc.exe or windres) is required")
            .success(),
        "resource compilation failed"
    );
    println!("cargo:rustc-link-arg={}", object.display());
}

fn resource_compiler() -> PathBuf {
    // rustc locates MSVC itself, but rc.exe need not be in a normal terminal's PATH.
    if let Some(root) = env::var_os("ProgramFiles(x86)") {
        let directory = PathBuf::from(root).join("Windows Kits/10/bin");
        let host = if env::var("HOST").unwrap_or_default().starts_with("aarch64") {
            "arm64"
        } else {
            "x64"
        };
        if let Ok(entries) = std::fs::read_dir(directory) {
            let mut candidates: Vec<_> = entries
                .filter_map(Result::ok)
                .map(|e| e.path().join(host).join("rc.exe"))
                .filter(|p| p.is_file())
                .collect();
            candidates.sort();
            if let Some(path) = candidates.pop() {
                return path;
            }
        }
    }
    PathBuf::from("rc.exe")
}
