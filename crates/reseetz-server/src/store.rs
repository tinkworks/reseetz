//! User storage behind a trait so handlers don't care where users live. [`MemoryStore`] backs
//! tests, demos and the desktop app's embedded server.

use reseetz_core::clock::lock;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

pub use reseetz_core::cache::BoxFut;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))] // strip:web
pub struct User {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))] // strip:web
pub struct NewUser {
    pub name: String,
}

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub trait UserStore: Send + Sync + 'static {
    /// Up to `limit` users with `id > after`, ascending by id.
    fn list(&self, after: Option<i64>, limit: usize) -> BoxFut<'_, Result<Vec<User>, StoreError>>;
    fn create(&self, user: NewUser) -> BoxFut<'_, Result<User, StoreError>>;
    fn ping(&self) -> BoxFut<'_, Result<(), StoreError>>;
}

/// Users in a `Vec` in ascending id order: `seeded` numbers them in order and `create` appends
/// the next id, so `list` finds its cursor by binary search instead of scanning to it.
#[derive(Default)]
pub struct MemoryStore {
    users: Mutex<Vec<User>>,
}

impl MemoryStore {
    pub fn seeded(names: &[&str]) -> Self {
        let users = names.iter().zip(1..).map(|(n, id)| User { id, name: (*n).to_string() }).collect();
        MemoryStore { users: Mutex::new(users) }
    }
}

impl UserStore for MemoryStore {
    fn list(&self, after: Option<i64>, limit: usize) -> BoxFut<'_, Result<Vec<User>, StoreError>> {
        let users = lock(&self.users);
        // Ids ascend (see the type), so this is the first user past the cursor: O(log n) where a
        // scan from the start was O(position), 80% of a deep page's CPU at 500,000 users
        // (docs/benchmarks.md O3, O5).
        let start = after.map_or(0, |a| users.partition_point(|u| u.id <= a));
        let out = users.get(start..).unwrap_or_default().iter().take(limit).cloned().collect();
        Box::pin(std::future::ready(Ok(out)))
    }

    fn create(&self, user: NewUser) -> BoxFut<'_, Result<User, StoreError>> {
        let mut users = lock(&self.users);
        let id = users.last().map_or(1, |u| u.id + 1);
        let u = User { id, name: user.name };
        users.push(u.clone());
        Box::pin(std::future::ready(Ok(u)))
    }

    fn ping(&self) -> BoxFut<'_, Result<(), StoreError>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Users in Postgres (feature `postgres`), mirroring the sqlc queries in `sql/queries/users.sql`.
#[cfg(feature = "postgres")]
pub struct PgUserStore(pub reseetz_db::pg::Pool);

#[cfg(feature = "postgres")]
impl PgUserStore {
    async fn client(&self) -> Result<reseetz_db::pg::PooledClient, StoreError> {
        self.0.get().await.map_err(|e| StoreError(e.to_string()))
    }
}

#[cfg(feature = "postgres")]
fn pg_err(e: reseetz_db::pg::tokio_postgres::Error) -> StoreError {
    StoreError(e.to_string())
}

#[cfg(feature = "postgres")]
impl UserStore for PgUserStore {
    fn list(&self, after: Option<i64>, limit: usize) -> BoxFut<'_, Result<Vec<User>, StoreError>> {
        Box::pin(async move {
            let c = self.client().await?;
            let stmt = c.prepare_cached("SELECT id, name FROM users WHERE id > $1 ORDER BY id LIMIT $2").await.map_err(pg_err)?;
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let rows = c.query(&stmt, &[&after.unwrap_or(0), &limit]).await.map_err(pg_err)?;
            Ok(rows.iter().map(|r| User { id: r.get(0), name: r.get(1) }).collect())
        })
    }

    fn create(&self, user: NewUser) -> BoxFut<'_, Result<User, StoreError>> {
        Box::pin(async move {
            let c = self.client().await?;
            let stmt = c.prepare_cached("INSERT INTO users (name) VALUES ($1) RETURNING id, name").await.map_err(pg_err)?;
            let r = c.query_one(&stmt, &[&user.name]).await.map_err(pg_err)?;
            Ok(User { id: r.get(0), name: r.get(1) })
        })
    }

    fn ping(&self) -> BoxFut<'_, Result<(), StoreError>> {
        Box::pin(async move { reseetz_db::pg::ping(&self.0).await.map_err(|e| StoreError(e.to_string())) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block<T>(f: BoxFut<'_, T>) -> T {
        tokio::runtime::Builder::new_current_thread().build().expect("runtime").block_on(f)
    }

    /// The binary search returns exactly what the old scan did: users past the cursor, in order,
    /// for cursors before, on, between and past the ids.
    #[test]
    fn list_after_a_cursor_matches_a_scan() {
        let store = MemoryStore::default();
        for i in 0..50 {
            block(store.create(NewUser { name: format!("u{i}") })).expect("create");
        }
        let all = block(store.list(None, usize::MAX)).expect("all");
        assert_eq!(all.iter().map(|u| u.id).collect::<Vec<_>>(), (1..=50).collect::<Vec<_>>());
        for after in [None, Some(-5), Some(0), Some(1), Some(17), Some(49), Some(50), Some(51), Some(i64::MAX)] {
            for limit in [0, 1, 3, 100] {
                let scan: Vec<User> = all.iter().filter(|u| after.is_none_or(|a| u.id > a)).take(limit).cloned().collect();
                assert_eq!(block(store.list(after, limit)).expect("list"), scan, "after {after:?}, limit {limit}");
            }
        }
    }
}
