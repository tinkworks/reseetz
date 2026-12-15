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

/// The mode a key directory gets: only its owner can enter or change it.
pub const KEY_DIR_MODE: u32 = 0o700;

/// Why a directory holding a key is not trusted, or `None`: someone else owns it, or group or
/// others can write to it (and so replace or remove the key in it).
pub fn dir_problem(mode: u32, owned_by_me: bool) -> Option<&'static str> {
    if !owned_by_me {
        Some("is not owned by you")
    } else if mode & 0o022 != 0 {
        Some("can be written by group or others")
    } else {
        None
    }
}

/// Why a private directory (one that will hold the user's receipts) is not trusted, or `None`:
/// someone else owns it, or group or others can read, enter or write it. Stricter than
/// [`dir_problem`], which only asks that a key directory be closed to writers.
pub fn private_dir_problem(mode: u32, owned_by_me: bool) -> Option<String> {
    if !owned_by_me {
        Some("is not owned by you".to_string())
    } else if too_open(mode) {
        Some(format!("is open to group or others (mode {:o})", mode & 0o777))
    } else {
        None
    }
}

/// Creates `dir` and missing parents owner-only ([`KEY_DIR_MODE`]); an existing one is untouched.
pub fn create_dir(dir: &Path) -> Result<(), Error> {
    sys::create_dir(dir, KEY_DIR_MODE)
}

/// Refuses a key directory that is not owned by this user or is writable by group or others.
pub fn check_dir(dir: &Path) -> Result<(), Error> {
    match sys::dir_problem(dir)? {
        Some(why) => Err(Error::KeyDirUnsafe { path: dir.display().to_string(), why }),
        None => Ok(()),
    }
}

/// Creates `dir` owner-only if it is missing, then refuses it unless it is a directory owned by this
/// user that group and others cannot access ([`private_dir_problem`]). An existing directory is
/// checked, never changed.
pub fn private_dir(dir: &Path) -> Result<(), Error> {
    create_dir(dir)?;
    let why = match sys::dir_owner_mode(dir)? {
        None => Some("is not a directory".to_string()),
        Some((mode, owned_by_me)) => private_dir_problem(mode, owned_by_me),
    };
    match why {
        Some(why) => Err(Error::PrivateDirUnsafe { path: dir.display().to_string(), why }),
        None => Ok(()),
    }
}

/// Reads a private key file through one handle opened without following a symlink, refusing a
/// file that is not a regular file, not owned by this user, or open to group or others. The bytes
/// are wiped when dropped.
pub fn read_private(path: &Path) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
    sys::read_private(path)
}

/// Restricts `path` to [`KEY_MODE`].
pub fn restrict(path: &Path) -> Result<(), Error> {
    sys::set_mode(path, KEY_MODE)
}

/// Writes `bytes` to a new file only its owner can read, with that mode from the first byte
/// (no window where the file is wider), all or nothing: the file appears whole and durable, or not
/// at all (a crash may leave a hidden `.<name>.tmp`, [`Error::KeyTempLeftover`]). An existing file
/// is never replaced: the error's [`std::io::ErrorKind`] is `AlreadyExists`.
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

    #[test]
    fn a_key_directory_must_be_ours_and_closed_to_writers() {
        assert_eq!(dir_problem(0o700, true), None);
        assert_eq!(dir_problem(0o755, true), None);
        assert_eq!(dir_problem(0o750, true), None);
        assert!(dir_problem(0o700, false).is_some());
        for mode in [0o770, 0o707, 0o777, 0o720, 0o702] {
            assert!(dir_problem(mode, true).is_some(), "{mode:o}");
        }
    }

    #[test]
    fn a_private_directory_must_be_ours_and_closed_to_everyone_else() {
        assert_eq!(private_dir_problem(0o700, true), None);
        assert_eq!(private_dir_problem(0o40_700, true), None);
        assert_eq!(private_dir_problem(0o700, false).as_deref(), Some("is not owned by you"));
        for mode in [0o750, 0o705, 0o755, 0o710, 0o701, 0o770, 0o777] {
            let why = private_dir_problem(mode, true).unwrap_or_else(|| panic!("{mode:o} is refused"));
            assert!(why.contains(&format!("{mode:o}")), "{why}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_creates_an_owner_only_directory_and_refuses_an_open_one() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = reseetz_testkit::Scratch::new("tls-private-dir");
        let dir = scratch.join("a").join("receipts");
        private_dir(&dir).expect("created");
        assert_eq!(sys::mode(&dir).expect("mode") & 0o777, KEY_DIR_MODE);
        private_dir(&dir).expect("an existing private directory passes");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).expect("chmod");
        let open = private_dir(&dir).expect_err("refused");
        assert!(matches!(&open, Error::PrivateDirUnsafe { why, .. } if why.contains("750")), "{open}");
        assert_eq!(sys::mode(&dir).expect("mode") & 0o777, 0o750, "an existing directory is never changed");
        let file = scratch.join("file");
        std::fs::write(&file, b"x").expect("write");
        let not_dir = private_dir(&file).expect_err("a file is refused");
        assert!(matches!(&not_dir, Error::Io { .. } | Error::PrivateDirUnsafe { .. }), "{not_dir}");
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
        assert!(matches!(create_dir(path), Err(Error::Unavailable(_))));
        assert!(matches!(check_dir(path), Err(Error::Unavailable(_))));
        assert!(matches!(private_dir(path), Err(Error::Unavailable(_))));
        assert!(matches!(read_private(path), Err(Error::Unavailable(_))));
    }
}
