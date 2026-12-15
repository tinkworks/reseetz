//! Unix glue: file modes, owners and durable writes through `std::os::unix` and `rustix`. Keep
//! logic out of here (see `keyfile.rs`).

use crate::Error;
use rustix::fs::OFlags;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// A PKCS#8 Ed25519 key is 83 bytes; anything past this is not a key and is not read.
const MAX_KEY_BYTES: usize = 4096;

pub(super) fn mode(path: &Path) -> Result<u32, Error> {
    let meta = std::fs::metadata(path).map_err(|source| io(path, source))?;
    Ok(meta.permissions().mode())
}

pub(super) fn set_mode(path: &Path, mode: u32) -> Result<(), Error> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|source| io(path, source))
}

/// Creates `dir` and any missing parents with `mode`; an existing directory is left as it is.
pub(super) fn create_dir(dir: &Path, mode: u32) -> Result<(), Error> {
    std::fs::DirBuilder::new().recursive(true).mode(mode).create(dir).map_err(|source| io(dir, source))
}

/// Whether `dir` (opened once, then asked through that handle) is owned by this user and closed to
/// group and others for writing: the reason it is not, or `None`.
pub(super) fn dir_problem(dir: &Path) -> Result<Option<&'static str>, Error> {
    let meta = std::fs::File::open(dir).and_then(|f| f.metadata()).map_err(|source| io(dir, source))?;
    if !meta.is_dir() {
        return Ok(Some("is not a directory"));
    }
    Ok(super::dir_problem(meta.mode(), meta.uid() == me()))
}

/// The mode of `dir` and whether this user owns it, asked through one handle; `None` when it is not a
/// directory.
pub(super) fn dir_owner_mode(dir: &Path) -> Result<Option<(u32, bool)>, Error> {
    let meta = std::fs::File::open(dir).and_then(|f| f.metadata()).map_err(|source| io(dir, source))?;
    Ok(meta.is_dir().then(|| (meta.mode(), meta.uid() == me())))
}

/// Writes `bytes` to a new file at `path`, all or nothing, and never over an existing file.
///
/// The bytes go to a hidden file beside `path`, created with `mode` and `O_EXCL`, and are fsynced.
/// A hard link then gives them the final name (it fails if the name is taken, which a rename would
/// not), the hidden name is removed and the directory is fsynced. A crash leaves either no key or
/// a whole one, plus at worst the hidden file, which the next attempt reports as
/// [`Error::KeyTempLeftover`].
pub(super) fn create_new(path: &Path, bytes: &[u8], mode: u32) -> Result<(), Error> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().ok_or_else(|| io(path, std::io::ErrorKind::InvalidInput.into()))?;
    let tmp: PathBuf = dir.join(format!(".{}.tmp", name.to_string_lossy()));
    let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).custom_flags(flag(OFlags::NOFOLLOW)).open(&tmp)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(Error::KeyTempLeftover(tmp.display().to_string())),
        Err(source) => return Err(io(&tmp, source)),
    };
    let published = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| io(&tmp, source))
        .and_then(|()| std::fs::hard_link(&tmp, path).map_err(|source| io(path, source)));
    drop(file);
    let removed = std::fs::remove_file(&tmp).map_err(|source| io(&tmp, source));
    published?;
    removed?;
    std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|source| io(dir, source))
}

/// Reads a private key file. It is opened once, without following a final symlink, and every
/// check (regular file, owned by this user, owner-only mode, size) is made on that handle.
pub(super) fn read_private(path: &Path) -> Result<Zeroizing<Vec<u8>>, Error> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flag(OFlags::NOFOLLOW | OFlags::NONBLOCK))
        .open(path)
        .map_err(|source| io(path, source))?;
    let meta = file.metadata().map_err(|source| io(path, source))?;
    if !meta.is_file() {
        return Err(Error::KeyInvalid(path.display().to_string()));
    }
    if meta.uid() != me() {
        return Err(Error::KeyNotOwned(path.display().to_string()));
    }
    let mode = meta.mode() & 0o777;
    if super::too_open(mode) {
        return Err(Error::KeyExposed { path: path.display().to_string(), mode });
    }
    // Fixed capacity: growing the buffer would leave copies of the key behind.
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_KEY_BYTES + 1));
    file.take(u64::try_from(MAX_KEY_BYTES + 1).unwrap_or(u64::MAX)).read_to_end(&mut bytes).map_err(|source| io(path, source))?;
    if bytes.len() > MAX_KEY_BYTES {
        return Err(Error::KeyInvalid(path.display().to_string()));
    }
    Ok(bytes)
}

fn me() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn flag(flags: OFlags) -> i32 {
    flags.bits().cast_signed()
}

fn io(path: &Path, source: std::io::Error) -> Error {
    Error::Io { path: path.display().to_string(), source }
}
