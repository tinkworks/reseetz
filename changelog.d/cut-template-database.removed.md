- The template's database and job parts are gone: the `reseetz migrate`, `reseetz jobs` and
  `reseetz devup` commands, `reseetz serve`'s `--migrate`, `--jobs`, `--database-url`,
  `--valkey-url` and `--db-pool-size` flags, and the `postgres` and `valkey` features. The `full`
  feature, which releases ship, is now `otel` alone. `reseetz proxy`, `verify` and `key` are
  unchanged.
