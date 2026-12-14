//! Runs the built binary the way CI does.

use std::process::Command;

#[test]
fn prints_its_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_{{bin}}")).arg("--version").output().expect("run {{bin}}");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), concat!("{{bin}} ", env!("CARGO_PKG_VERSION")));
}
