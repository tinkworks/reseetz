- `scripts/template/strip.py --drop <components>` strips the template down to what a project
  needs: the desktop app, the web UI, the TLS tunnel, the fuzz targets or the unsafe-boundary
  example go, along with every workspace entry, feature, subcommand, test, CI job, Makefile target
  and doc section that refers to them. `--dry-run` shows what would change, `--check` verifies
  nothing is left, and a second run changes nothing (docs/strip.md).
