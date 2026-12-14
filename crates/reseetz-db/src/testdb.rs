//! One throwaway database per test, so the same test runs against the in-memory fake by default
//! and against a real server when `RESEETZ_TEST_DATABASE_URL` is set (CI runs it on every supported
//! Postgres major).
//!
//! [`TestDatabase::create`] (feature `postgres`) runs `CREATE DATABASE reseetz_test_<pid>_<n>` through
//! the base URL and hands back a URL for the new database; dropping the value runs
//! `DROP DATABASE … WITH (FORCE)`, which also ends connections a pool still holds. The DSN
//! rewrite and naming are plain functions, built and tested without a database crate.

use std::sync::atomic::{AtomicU32, Ordering};

/// The variable that switches tests from the fake to a real server.
pub const ENV: &str = "RESEETZ_TEST_DATABASE_URL";

/// The base URL from [`ENV`], if it is set and not empty.
pub fn url_from_env() -> Option<String> {
    std::env::var(ENV).ok().filter(|v| !v.is_empty())
}

/// A database name unique to this process and call: `reseetz_test_<pid>_<n>`. Lower case and
/// unquoted-identifier safe, so it can go straight into `CREATE DATABASE`.
pub fn unique_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("reseetz_test_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// `url` pointed at database `name`. A URL (`postgres://…/db?…`) gets its path replaced; a
/// key/value DSN (`host=… user=…`) gets `dbname=` appended, which overrides an earlier one.
pub fn with_database(url: &str, name: &str) -> String {
    let Some(rest) = url.strip_prefix("postgres://").or_else(|| url.strip_prefix("postgresql://")) else {
        return format!("{url} dbname={name}");
    };
    let scheme = &url[..url.len() - rest.len()];
    let (before_query, query) = match rest.find('?') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let authority = before_query.split('/').next().unwrap_or(before_query);
    format!("{scheme}{authority}/{name}{query}")
}

#[cfg(feature = "postgres")]
pub use pg::TestDatabase;

#[cfg(feature = "postgres")]
mod pg {
    use crate::pg::{PgError, pool};

    /// A database created for one test and dropped with it. See the module docs.
    pub struct TestDatabase {
        base: String,
        name: String,
        url: String,
    }

    impl TestDatabase {
        /// Creates a fresh, empty database on the server `base` points at. The `base` role needs
        /// `CREATEDB`; the database it names is only used to issue the statement.
        pub async fn create(base: &str) -> Result<Self, PgError> {
            let name = super::unique_name();
            let admin = pool(base, 1)?;
            let c = admin.get().await.map_err(|e| PgError::Pool(e.to_string()))?;
            c.batch_execute(&format!("CREATE DATABASE {name}")).await?;
            let url = super::with_database(base, &name);
            Ok(TestDatabase { base: base.to_string(), name, url })
        }

        /// The URL of the new database.
        pub fn url(&self) -> &str {
            &self.url
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        async fn drop_database(base: &str, name: &str) -> Result<(), PgError> {
            let admin = pool(base, 1)?;
            let c = admin.get().await.map_err(|e| PgError::Pool(e.to_string()))?;
            c.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await?;
            Ok(())
        }
    }

    impl Drop for TestDatabase {
        // Drop can't await, and may run inside a runtime: drop the database from a thread with
        // its own runtime and wait for it, so the next test never sees a half-dropped one.
        fn drop(&mut self) {
            let (base, name) = (self.base.clone(), self.name.clone());
            let done = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
                rt.block_on(Self::drop_database(&base, &name)).map_err(|e| e.to_string())
            })
            .join();
            match done {
                Ok(Ok(())) => {}
                Ok(Err(e)) => tracing::warn!(database = %self.name, error = %e, "dropping test database"),
                Err(_) => tracing::warn!(database = %self.name, "dropping test database panicked"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_path_is_replaced_and_query_kept() {
        assert_eq!(
            with_database("postgres://reseetz:reseetz@localhost:5432/reseetz?sslmode=disable", "t1"),
            "postgres://reseetz:reseetz@localhost:5432/t1?sslmode=disable"
        );
        assert_eq!(with_database("postgresql://u@h/db", "t2"), "postgresql://u@h/t2");
    }

    #[test]
    fn url_without_a_database_gets_one() {
        assert_eq!(with_database("postgres://u@h:5432", "t"), "postgres://u@h:5432/t");
        assert_eq!(with_database("postgres://u@h?sslmode=require", "t"), "postgres://u@h/t?sslmode=require");
    }

    #[test]
    fn key_value_dsn_gets_dbname_appended() {
        assert_eq!(with_database("host=127.0.0.1 port=5432 user=postgres", "t"), "host=127.0.0.1 port=5432 user=postgres dbname=t");
    }

    #[test]
    fn names_are_unique_and_identifier_safe() {
        let (a, b) = (unique_name(), unique_name());
        assert_ne!(a, b);
        for n in [a, b] {
            assert!(n.starts_with(&format!("reseetz_test_{}_", std::process::id())), "{n}");
            assert!(n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'), "{n}");
        }
    }
}
