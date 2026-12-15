//! Unix glue: file modes through `std::os::unix`. Keep logic out of here (see `keyfile.rs`).

use crate::Error;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

pub(super) fn mode(path: &Path) -> Result<u32, Error> {
    let meta = std::fs::metadata(path).map_err(|source| io(path, source))?;
    Ok(meta.permissions().mode())
}

pub(super) fn set_mode(path: &Path, mode: u32) -> Result<(), Error> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(|source| io(path, source))
}

pub(super) fn create_new(path: &Path, bytes: &[u8], mode: u32) -> Result<(), Error> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path).map_err(|source| io(path, source))?;
    file.write_all(bytes).map_err(|source| io(path, source))
}

fn io(path: &Path, source: std::io::Error) -> Error {
    Error::Io { path: path.display().to_string(), source }
}
