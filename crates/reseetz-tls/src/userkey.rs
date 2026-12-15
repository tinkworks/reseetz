//! The user's signing key: an Ed25519 key that signs what the proxy captures (docs/signing-key.md).
//!
//! [`create`] writes a new PKCS#8 key file only its owner can read, all or nothing, and never
//! replaces one. [`load`] reads it back for the proxy and refuses a file or directory that others
//! can access. The private bytes are wiped from memory when dropped and never appear in an error,
//! a `Debug` or a log line; only the public key does.

use crate::{Error, keyfile};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// The default key file: `$XDG_CONFIG_HOME/reseetz/key.pk8`, else `$HOME/.config/reseetz/key.pk8`.
pub fn default_path(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match (xdg_config_home.filter(|s| !s.is_empty()), home.filter(|s| !s.is_empty())) {
        (Some(xdg), _) => PathBuf::from(xdg),
        (None, Some(home)) => Path::new(home).join(".config"),
        (None, None) => return None,
    };
    Some(base.join("reseetz").join("key.pk8"))
}

/// A loaded signing key.
pub struct UserKey {
    pkcs8: Zeroizing<Vec<u8>>,
    public: Vec<u8>,
}

impl std::fmt::Debug for UserKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserKey").field("public", &reseetz_attest::hex(&self.public)).finish_non_exhaustive()
    }
}

impl UserKey {
    fn from_pkcs8(pkcs8: Zeroizing<Vec<u8>>, label: &Path) -> Result<Self, Error> {
        let public = reseetz_attest::public_key(&pkcs8).map_err(|_| Error::KeyInvalid(label.display().to_string()))?;
        Ok(UserKey { pkcs8, public })
    }

    /// The 32-byte public key.
    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    /// The public key as lowercase hex: what a user shares.
    pub fn public_hex(&self) -> String {
        reseetz_attest::hex(&self.public)
    }

    /// The private key in PKCS#8 form, for `reseetz_attest::sign`. Never print or log it.
    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }
}

/// Creates a new key at `path`, readable only by its owner, and returns it. Missing parent
/// directories are made owner-only; the directory must be ours and closed to group and others for
/// writing. The write is all or nothing and an existing file (a key or anything else) is never
/// replaced: [`Error::KeyExists`]. A leftover from an interrupted write is [`Error::KeyTempLeftover`].
pub fn create(path: &Path) -> Result<UserKey, Error> {
    let dir = key_dir(path);
    keyfile::create_dir(dir)?;
    keyfile::check_dir(dir)?;
    if path.symlink_metadata().is_ok() {
        return Err(Error::KeyExists(path.display().to_string()));
    }
    let pkcs8 = key_or_rng_error(reseetz_attest::generate(), path)?;
    match keyfile::create_new(path, &pkcs8) {
        Ok(()) => {}
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(Error::KeyExists(path.display().to_string()));
        }
        Err(e) => return Err(e),
    }
    UserKey::from_pkcs8(pkcs8, path)
}

/// Loads the key at `path`. The directory must be ours and closed to group and others for writing.
/// The file is opened once and, on that handle, must be a regular file of ours that group and
/// others cannot access; only then is it read.
pub fn load(path: &Path) -> Result<UserKey, Error> {
    keyfile::check_dir(key_dir(path))?;
    UserKey::from_pkcs8(keyfile::read_private(path)?, path)
}

/// A generator failure is its own error, not a bad key.
fn key_or_rng_error(generated: Result<Zeroizing<Vec<u8>>, reseetz_attest::Error>, path: &Path) -> Result<Zeroizing<Vec<u8>>, Error> {
    generated.map_err(|e| match e {
        reseetz_attest::Error::Rng => Error::Rng,
        _ => Error::KeyInvalid(path.display().to_string()),
    })
}

fn key_dir(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    #[test]
    fn a_new_key_is_owner_only_and_loads_back() {
        let dir = reseetz_testkit::Scratch::new("userkey-new");
        let path = dir.join("nested").join("key.pk8");
        let made = create(&path).expect("create");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let loaded = load(&path).expect("load");
        assert_eq!(loaded.public_key(), made.public_key());
        assert_eq!(loaded.public_hex().len(), 64);
    }

    #[test]
    fn a_second_create_refuses_and_leaves_the_key_alone() {
        let dir = reseetz_testkit::Scratch::new("userkey-twice");
        let path = dir.join("key.pk8");
        let first = create(&path).expect("create");
        let before = std::fs::read(&path).expect("read");
        let err = create(&path).expect_err("must refuse");
        assert!(matches!(err, Error::KeyExists(_)), "{err}");
        assert_eq!(std::fs::read(&path).expect("read"), before);
        assert_eq!(load(&path).expect("load").public_key(), first.public_key());
    }

    #[test]
    fn a_group_or_world_readable_key_is_refused_without_being_read() {
        let dir = reseetz_testkit::Scratch::new("userkey-open");
        let path = dir.join("key.pk8");
        create(&path).expect("create");
        for mode in [0o640, 0o604, 0o644, 0o660, 0o666, 0o610] {
            chmod(&path, mode);
            let err = load(&path).expect_err("must refuse");
            assert!(matches!(err, Error::KeyExposed { mode: m, .. } if m == mode), "{mode:o}: {err}");
        }
        chmod(&path, 0o400);
        load(&path).expect("read-only for the owner is fine");
    }

    #[test]
    fn a_bad_or_missing_file_is_an_error_that_leaks_no_bytes() {
        let dir = reseetz_testkit::Scratch::new("userkey-bad");
        let path = dir.join("key.pk8");
        keyfile::create_new(&path, b"hunter2-not-a-key").expect("write");
        let err = load(&path).expect_err("not a key");
        assert!(matches!(err, Error::KeyInvalid(_)), "{err}");
        assert!(!err.to_string().contains("hunter2"));
        assert!(matches!(load(&dir.join("missing")), Err(Error::Io { .. })));
    }

    fn leftover(path: &Path) -> PathBuf {
        path.with_file_name(format!(".{}.tmp", path.file_name().expect("name").to_string_lossy()))
    }

    #[test]
    fn a_new_key_directory_is_owner_only() {
        let dir = reseetz_testkit::Scratch::new("userkey-dirmode");
        let path = dir.join("a").join("b").join("key.pk8");
        create(&path).expect("create");
        for d in [path.parent().expect("b"), path.parent().and_then(Path::parent).expect("a")] {
            assert_eq!(std::fs::metadata(d).expect("meta").permissions().mode() & 0o777, 0o700, "{}", d.display());
        }
    }

    #[test]
    fn a_group_or_world_writable_directory_refuses_create_and_load() {
        let dir = reseetz_testkit::Scratch::new("userkey-dirwrite");
        let path = dir.join("keys").join("key.pk8");
        create(&path).expect("create");
        let keys = path.parent().expect("keys");
        for mode in [0o770, 0o707, 0o777, 0o720] {
            chmod(keys, mode);
            let err = load(&path).expect_err("must refuse");
            assert!(matches!(err, Error::KeyDirUnsafe { .. }), "{mode:o}: {err}");
            assert!(err.to_string().contains("chmod 700"), "{err}");
            assert!(matches!(create(&keys.join("other.pk8")), Err(Error::KeyDirUnsafe { .. })), "{mode:o}");
        }
        chmod(keys, 0o755);
        load(&path).expect("a directory others can only read is fine");
    }

    #[test]
    fn a_symlinked_key_file_is_refused() {
        let dir = reseetz_testkit::Scratch::new("userkey-link");
        let real = dir.join("real.pk8");
        create(&real).expect("create");
        let link = dir.join("link.pk8");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert!(matches!(load(&link), Err(Error::Io { .. })));
        load(&real).expect("the real file loads");
    }

    #[test]
    fn a_directory_or_oversized_file_is_not_a_key() {
        let dir = reseetz_testkit::Scratch::new("userkey-shape");
        std::fs::create_dir(dir.join("d.pk8")).expect("mkdir");
        assert!(matches!(load(&dir.join("d.pk8")), Err(Error::KeyInvalid(_))));
        let big = dir.join("big.pk8");
        keyfile::create_new(&big, &vec![7_u8; 10_000]).expect("write");
        assert!(matches!(load(&big), Err(Error::KeyInvalid(_))));
    }

    #[test]
    fn a_truncated_or_empty_key_file_says_how_to_recover() {
        let dir = reseetz_testkit::Scratch::new("userkey-truncated");
        let path = dir.join("key.pk8");
        let whole = create(&path).expect("create");
        let bytes = std::fs::read(&path).expect("read");
        for len in [0, 1, bytes.len() / 2, bytes.len() - 1] {
            std::fs::write(&path, &bytes[..len]).expect("truncate");
            let err = load(&path).expect_err("not a key");
            assert!(matches!(err, Error::KeyInvalid(_)), "{len}: {err}");
            assert!(err.to_string().contains("reseetz key new"), "{err}");
            // `key new` never overwrites: the user moves the file aside, as the message says.
            assert!(matches!(create(&path), Err(Error::KeyExists(_))), "{len}");
        }
        std::fs::remove_file(&path).expect("move aside");
        let fresh = create(&path).expect("recovered");
        assert_ne!(fresh.public_key(), whole.public_key());
        assert_eq!(load(&path).expect("load").public_key(), fresh.public_key());
    }

    #[test]
    fn a_leftover_temp_file_says_how_to_recover_and_is_never_trusted() {
        let dir = reseetz_testkit::Scratch::new("userkey-leftover");
        let path = dir.join("key.pk8");
        let tmp = leftover(&path);
        std::fs::write(&tmp, b"half a key").expect("leftover");
        let err = create(&path).expect_err("must refuse");
        assert!(matches!(err, Error::KeyTempLeftover(_)), "{err}");
        assert!(err.to_string().contains("delete it"), "{err}");
        assert!(!path.exists(), "no key was made");
        assert!(matches!(load(&path), Err(Error::Io { .. })));
        std::fs::remove_file(&tmp).expect("delete");
        create(&path).expect("recovered");
        assert!(!tmp.exists(), "a successful write leaves no temp file");
    }

    #[test]
    fn an_existing_key_wins_over_a_leftover_temp_file() {
        let dir = reseetz_testkit::Scratch::new("userkey-both");
        let path = dir.join("key.pk8");
        let made = create(&path).expect("create");
        std::fs::write(leftover(&path), b"stale").expect("leftover");
        assert!(matches!(create(&path), Err(Error::KeyExists(_))));
        assert_eq!(load(&path).expect("load").public_key(), made.public_key());
    }

    #[test]
    fn a_failed_publish_removes_its_temp_file() {
        let dir = reseetz_testkit::Scratch::new("userkey-fail");
        let path = dir.join("key.pk8");
        std::fs::write(&path, b"someone else's file").expect("write");
        let err = keyfile::create_new(&path, b"new").expect_err("exists");
        assert!(matches!(&err, Error::Io { source, .. } if source.kind() == std::io::ErrorKind::AlreadyExists), "{err}");
        assert!(!leftover(&path).exists());
        assert_eq!(std::fs::read(&path).expect("read"), b"someone else's file");
    }

    #[test]
    fn a_generator_failure_is_not_reported_as_a_bad_key() {
        let path = Path::new("key.pk8");
        let err = key_or_rng_error(Err(reseetz_attest::Error::Rng), path).expect_err("rng");
        assert!(matches!(err, Error::Rng), "{err}");
        assert!(!err.to_string().contains("PKCS#8"), "{err}");
        let other = key_or_rng_error(Err(reseetz_attest::Error::Key), path).expect_err("other");
        assert!(matches!(other, Error::KeyInvalid(_)));
    }

    #[test]
    fn debug_shows_the_public_key_only() {
        let dir = reseetz_testkit::Scratch::new("userkey-debug");
        let key = create(&dir.join("key.pk8")).expect("create");
        let shown = format!("{key:?}");
        assert!(shown.contains(&key.public_hex()));
        assert!(!shown.contains("pkcs8"));
        let private = reseetz_attest::hex(key.pkcs8());
        assert!(!shown.contains(&private));
    }

    #[test]
    fn the_default_path_follows_xdg_then_home() {
        assert_eq!(default_path(Some("/x"), Some("/h")), Some(PathBuf::from("/x/reseetz/key.pk8")));
        assert_eq!(default_path(None, Some("/h")), Some(PathBuf::from("/h/.config/reseetz/key.pk8")));
        assert_eq!(default_path(Some(""), Some("/h")), Some(PathBuf::from("/h/.config/reseetz/key.pk8")));
        assert_eq!(default_path(None, None), None);
    }
}
