pub(crate) mod key;
pub(crate) mod proxy;
pub(crate) mod verify;

/// Parses `5s`, `250ms`, `2m` for clap.
pub(crate) fn duration(s: &str) -> Result<std::time::Duration, String> {
    reseetz_core::stats::parse_duration(s).ok_or_else(|| format!("invalid duration {s:?} (try 5s, 250ms, 2m)"))
}
