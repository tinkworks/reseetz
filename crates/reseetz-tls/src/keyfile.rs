//! Private key file permissions, and the platform-gating pattern in miniature.
//!
//! The logic ([`too_open`], [`exposed`]) builds and is tested on every host. Only the glue that
//! reads or sets a file mode is gated: `keyfile/unix.rs` on Unix, `keyfile/unavailable.rs`
//! elsewhere, which returns [`Error::Unavailable`] so callers still compile and decide what to do.
//! CI lints both arms from Linux (`cross` job, `--target aarch64-apple-darwin` and
//! `x86_64-pc-windows-msvc`).

use crate::Error;
use std::path::Path;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;

#[cfg(not(unix))]
mod unavailable;
#[cfg(not(unix))]
use unavailable as sys;

/// The mode a private key file gets: read/write for its owner only.
pub const KEY_MODE: u32 = 0o600;

/// Whether `mode` lets anyone but the owner read, write or execute the file.
pub fn too_open(mode: u32) -> bool {
    mode & 0o077 != 0
}

/// Restricts `path` to [`KEY_MODE`].
pub fn restrict(path: &Path) -> Result<(), Error> {
    sys::set_mode(path, KEY_MODE)
}

/// Writes `bytes` to a new file only its owner can read, with that mode from the first byte
/// (no window where the file is wider). An existing file is never replaced: the error's
/// [`std::io::ErrorKind`] is `AlreadyExists`.
pub fn create_new(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    sys::create_new(path, bytes, KEY_MODE)
}

/// The file's permission bits when group or others can access it, `None` when only the owner can.
pub fn exposed(path: &Path) -> Result<Option<u32>, Error> {
    let mode = sys::mode(path)? & 0o777;
    Ok(too_open(mode).then_some(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_only_modes_are_private() {
        for mode in [0o600, 0o400, 0o700, 0o100_600] {
            assert!(!too_open(mode), "{mode:o}");
        }
        for mode in [0o644, 0o640, 0o604, 0o601, 0o610, 0o666, 0o100_644] {
            assert!(too_open(mode), "{mode:o}");
        }
        assert!(!too_open(KEY_MODE));
    }

    #[cfg(unix)]
    #[test]
    fn restrict_closes_a_world_readable_key() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = reseetz_testkit::Scratch::new("tls-keyfile");
        let key = dir.join("key.pem");
        std::fs::write(&key, b"secret").expect("write");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(exposed(&key).expect("mode"), Some(0o644));
        restrict(&key).expect("restrict");
        assert_eq!(exposed(&key).expect("mode"), None);
        assert_eq!(sys::mode(&key).expect("mode") & 0o777, KEY_MODE);
        let missing = exposed(&dir.join("missing.pem")).expect_err("missing file");
        assert!(matches!(missing, Error::Io { .. }), "{missing}");
    }

    #[cfg(unix)]
    #[test]
    fn create_new_writes_owner_only_and_never_replaces() {
        let dir = reseetz_testkit::Scratch::new("tls-keyfile-new");
        let key = dir.join("key.pk8");
        create_new(&key, b"first").expect("create");
        assert_eq!(exposed(&key).expect("mode"), None);
        assert_eq!(sys::mode(&key).expect("mode") & 0o777, KEY_MODE);
        let again = create_new(&key, b"second").expect_err("exists");
        assert!(matches!(&again, Error::Io { source, .. } if source.kind() == std::io::ErrorKind::AlreadyExists), "{again}");
        assert_eq!(std::fs::read(&key).expect("read"), b"first");
    }

    #[cfg(not(unix))]
    #[test]
    fn other_hosts_report_unavailable() {
        let path = Path::new("key.pem");
        assert!(matches!(restrict(path), Err(Error::Unavailable(_))));
        assert!(matches!(exposed(path), Err(Error::Unavailable(_))));
        assert!(matches!(create_new(path, b"x"), Err(Error::Unavailable(_))));
    }
}
