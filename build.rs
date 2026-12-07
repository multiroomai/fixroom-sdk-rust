//! Records the version of the compiler building this crate, which is the one
//! building the app, for the `process.runtime.version` resource attribute:
//! Rust has no way to ask at run time.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let version = Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        // "rustc 1.88.0 (6b00bc388 2025-06-23)" → "1.88.0"
        .and_then(|text| text.split_whitespace().nth(1).map(str::to_owned))
        .unwrap_or_default();
    println!("cargo:rustc-env=FIXROOM_RUSTC_VERSION={version}");
}
