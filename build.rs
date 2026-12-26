use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=assets/WinMon.ico");
    println!("cargo:rerun-if-changed=assets/WinMon.rc");
    let version = env!("CARGO_PKG_VERSION");
    let file_version = format!(
        "{},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    let rc = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("WinMon.rc");
    let resources = include_str!("assets/WinMon.rc")
        .replace("@FILE_VERSION@", &file_version)
        .replace("@VERSION@", version);
    fs::write(&rc, resources).unwrap();
    embed_resource::compile(rc, embed_resource::NONE)
        .manifest_required()
        .expect("Windows SDK resource compiler required for WinMon");
}
