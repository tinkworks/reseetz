//! Stub for hosts without Unix file modes (Windows): same signatures, a typed error instead of a
//! compile failure. Restricting a key there means ACLs, which this template doesn't implement.

use crate::Error;
use std::path::Path;
use zeroize::Zeroizing;

pub(super) fn mode(_path: &Path) -> Result<u32, Error> {
    Err(Error::Unavailable("reading key file permissions"))
}

pub(super) fn set_mode(_path: &Path, _mode: u32) -> Result<(), Error> {
    Err(Error::Unavailable("restricting key file permissions"))
}

pub(super) fn create_dir(_dir: &Path, _mode: u32) -> Result<(), Error> {
    Err(Error::Unavailable("creating a private key directory"))
}

pub(super) fn dir_problem(_dir: &Path) -> Result<Option<&'static str>, Error> {
    Err(Error::Unavailable("checking a key directory"))
}

pub(super) fn dir_owner_mode(_dir: &Path) -> Result<Option<(u32, bool)>, Error> {
    Err(Error::Unavailable("checking a private directory"))
}

/// Nothing is written: a key file that can't be restricted must not be created.
pub(super) fn create_new(_path: &Path, _bytes: &[u8], _mode: u32) -> Result<(), Error> {
    Err(Error::Unavailable("creating a private key file"))
}

pub(super) fn read_private(_path: &Path) -> Result<Zeroizing<Vec<u8>>, Error> {
    Err(Error::Unavailable("reading a private key file"))
}
