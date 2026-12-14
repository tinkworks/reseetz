//! Storage backends for reseetz, each behind an off-by-default feature.
//!
//! - [`migrate`]: the embedded `migrations/` list, the [`migrate::Migrator`] trait and
//!   [`migrate::FakeMigrator`] (always built); `PgMigrator` with `postgres`. The on-disk layout,
//!   `schema_migrations` table and advisory lock match golang-migrate, so the Go and Rust tools
//!   can share a database.
//! - `pg` (feature `postgres`): pooled tokio-postgres with TLS through our rustls/ring config.
//! - [`testdb`]: one throwaway database per test when `RESEETZ_TEST_DATABASE_URL` is set (create and
//!   drop with `postgres`), so data-layer tests run on the fake by default and on real Postgres in CI.
//! - `valkey` (feature `valkey`): a [`reseetz_core::cache::Cache`] over a redis-rs connection manager.

pub mod migrate;
#[cfg(feature = "postgres")]
pub mod pg;
pub mod testdb;
#[cfg(feature = "valkey")]
pub mod valkey;

pub use reseetz_core::cache::BoxFut;
