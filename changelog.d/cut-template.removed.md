- What was left of the template reseetz started from is gone. `reseetz proxy`, `reseetz verify` and
  `reseetz key` are the only commands, and work as before.
  - Commands: `serve`, `get`, `ws`, `loadgen`, `call`, `mcp`, `token`, `cert`, `env`, `migrate`, `jobs`,
    `admin`, `devup`, `scaffold` and `inspect`.
  - Routes, all of `reseetz serve`: `/healthz`, `/readyz`, `/metrics`, `/ws` and everything under
    `/api/`. The proxy never answered them: it forwards every path to the provider.
  - The container image starts `reseetz` instead of `reseetz serve`, so name the command
    (`docker run --network host ... proxy`), and it no longer exposes port 8080 or sets `RESEETZ_ADDR`.
  - Build features `postgres` and `valkey`; `full`, which releases ship, is `otel` alone.
