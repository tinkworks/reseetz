# rb-jobs

Background jobs: retries with backoff, scheduling, uniqueness, periodic jobs, rescue. Postgres (SKIP LOCKED + LISTEN/NOTIFY) or in-memory.

An internal crate of [rust-build](https://github.com/tinkworks/rust-build): its API follows what the
rest of the workspace needs and may change
in any release. It is not meant as a standalone library.
