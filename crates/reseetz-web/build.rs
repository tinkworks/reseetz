//! Points `RESEETZ_WEB_DIST` at the built UI, or at an empty directory when there is none, so the crate
//! compiles without bun (the server then answers 503 "web UI not built"). In the repository the
//! UI is `web/dist`; a packaged crate (crates.io) can't reach that, so the release copies it into
//! the crate's own `dist/` before `cargo package` (Cargo.toml `include`), and that copy is used
//! when `web/dist` isn't there.

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let candidates = [manifest.join("../../web/dist"), manifest.join("dist")];
    // A directory: Cargo rescans it recursively, so rebuilding the UI re-embeds it.
    println!("cargo:rerun-if-changed={}", candidates[0].display());
    // Cargo treats a missing path as always changed. The crate's own `dist/` exists only while
    // packaging, so naming it in a checkout would rebuild this crate on every command.
    if candidates[1].is_dir() {
        println!("cargo:rerun-if-changed={}", candidates[1].display());
    }
    let dir = if let Some(dist) = candidates.iter().find(|d| d.join("index.html").is_file()) {
        dist.canonicalize().expect("canonical web UI dir")
    } else {
        let empty = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("empty-dist");
        std::fs::create_dir_all(&empty).expect("create empty dist");
        empty
    };
    println!("cargo:rustc-env=RESEETZ_WEB_DIST={}", dir.display());
}
