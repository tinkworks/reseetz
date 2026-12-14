- Changelog entries are fragments in `changelog.d/` (one file per change), folded into
  CHANGELOG.md by `release.sh`; a `Changelog` check asks every PR that changes shipped code for
  one, or for the `no-changelog` label or a `No changelog: <reason>` line.
