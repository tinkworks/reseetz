//! Spikes for "PR CI in one second" (the template's research note, deleted from this repository). Throwaway code: enough
//! to measure the claims, not a design.
//!
//! - [`key`]: a job's input key from git's own content hashes (`git ls-tree`), so computing it
//!   reads no file contents.
//! - [`attest`]: an Ed25519-signed statement `(key, checks, result)` and its verification.
//! - [`cache`]: a verdict store keyed by input key, with the rules a sound cache needs.

pub mod attest;
pub mod cache;
pub mod key;
