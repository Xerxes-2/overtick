use std::{path::Path, process::Command};

pub(crate) fn build_fixture(name: &str) -> Vec<u8> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let target_dir = crate_dir.join("../target/wasm-fixtures");
    let status = Command::new("cargo")
        .args(["build", "--release", "--target", "wasm32-unknown-unknown", "--manifest-path"])
        .arg(crate_dir.join("fixtures").join(name).join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .status()
        .expect("cargo build wasm32 fixture failed to spawn");
    assert!(status.success(), "cargo build wasm32 {name} failed");
    let file = format!("wasm32-unknown-unknown/release/{}.wasm", name.replace('-', "_"));
    std::fs::read(target_dir.join(file)).unwrap()
}
