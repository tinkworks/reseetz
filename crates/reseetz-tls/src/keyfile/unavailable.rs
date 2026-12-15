//! Stub for hosts without Unix file modes (Windows): same signatures, a typed error instead of a
//! compile failure. Restricting a key there means ACLs, which this template doesn't implement.

use crate::Error;
use std::path::Path;

pub(super) fn mode(_path: &Path) -> Result<u32, Error> {
    Err(Error::Unavailable("reading key file permissions"))
}

pub(super) fn set_mode(_path: &Path, _mode: u32) -> Result<(), Error> {
    Err(Error::Unavailable("restricting key file permissions"))
}

/// Nothing is written: a key file that can't be restricted must not be created.
pub(super) fn create_new(_path: &Path, _bytes: &[u8], _mode: u32) -> Result<(), Error> {
    Err(Error::Unavailable("creating a private key file"))
}
