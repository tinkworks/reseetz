- `rb-db`'s migrations moved from `sql/migrations` to `crates/rb-db/migrations`, inside the crate,
  so `rb-db` can be packaged for crates.io.
- A published `rb-web` serves the web UI: the release copies `web/dist` into the crate's
  gitignored `dist/` before packaging. `publish.sh` refuses to package or publish with modified
  or untracked files, and passes `--allow-dirty` only for that ignored copy.
