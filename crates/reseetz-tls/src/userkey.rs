//! The user's signing key: an Ed25519 key that signs what the proxy captures (docs/signing-key.md).
//!
//! [`create`] writes a new PKCS#8 key file only its owner can read and never replaces one.
//! [`load`] reads it back for the proxy and refuses a file that group or others can access. The
//! private bytes never appear in an error, a `Debug` or a log line; only the public key does.

use crate::{Error, keyfile};
use std::path::{Path, PathBuf};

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
    pkcs8: Vec<u8>,
    public: Vec<u8>,
}

impl std::fmt::Debug for UserKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserKey").field("public", &reseetz_attest::hex(&self.public)).finish_non_exhaustive()
    }
}

impl UserKey {
    fn from_pkcs8(pkcs8: Vec<u8>, label: &Path) -> Result<Self, Error> {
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

/// Creates a new key at `path`, readable only by its owner, and returns it. Parent directories
/// are created. An existing file (a key or anything else) is never replaced: [`Error::KeyExists`].
pub fn create(path: &Path) -> Result<UserKey, Error> {
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|source| io(dir, source))?;
    }
    let pkcs8 = reseetz_attest::generate().map_err(|_| Error::KeyInvalid(path.display().to_string()))?;
    match keyfile::create_new(path, &pkcs8) {
        Ok(()) => {}
        Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(Error::KeyExists(path.display().to_string()));
        }
        Err(e) => return Err(e),
    }
    UserKey::from_pkcs8(pkcs8, path)
}

/// Loads the key at `path`. A file that group or others can access is refused before it is read.
pub fn load(path: &Path) -> Result<UserKey, Error> {
    if let Some(mode) = keyfile::exposed(path)? {
        return Err(Error::KeyExposed { path: path.display().to_string(), mode });
    }
    let bytes = std::fs::read(path).map_err(|source| io(path, source))?;
    UserKey::from_pkcs8(bytes, path)
}

fn io(path: &Path, source: std::io::Error) -> Error {
    Error::Io { path: path.display().to_string(), source }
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
