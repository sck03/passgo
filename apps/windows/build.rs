use std::{env, path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=assets");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let object = out.join(if msvc { "resources.res" } else { "resources.o" });
    let mut cmd = Command::new(if msvc { "rc.exe" } else { "windres" });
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
