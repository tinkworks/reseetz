- Template setup: `scripts/template/init.py --name <prefix> --bin <binary> --repo <owner/name>`
  renames the crates, binary, environment variables, metrics, image, tap and links in one idempotent
  run, and [docs/template.md](docs/template.md) lists the settings, secrets and optional parts to
  delete. A `Template` workflow checks that a renamed copy still builds and passes its tests.
