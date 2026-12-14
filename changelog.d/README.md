# Changelog fragments

One file per user-visible change, folded into [CHANGELOG.md](../CHANGELOG.md) at release
(`scripts/release/release.sh`, through `scripts/release/changelog.sh cut`). A shared
`## [Unreleased]` list conflicted between parallel PRs; separate files never do.

- **Name:** `<slug>.<kind>.md`, where kind is `added`, `changed`, `deprecated`, `removed`,
  `fixed` or `security` (the Keep a Changelog headings). Use the PR's topic or issue as the slug,
  e.g. `retry-overflow.fixed.md`.
- **Body:** one or more `- ` bullets, continuation lines indented two spaces, in the voice of the
  existing entries: what a user notices, not how it was done.
- **No entry needed:** tests, docs, CI and scripts. A PR that changes shipped code
  (`crates/`, `apps/`, `desktop/src/`, `web/src/`) and still has nothing to tell users takes the
  `no-changelog` label or a `No changelog: <reason>` line in its body.

`scripts/release/changelog.sh check` checks the names and bodies; the `Changelog` workflow runs it
with the fragment rule (`scripts/ci/fragment.sh`).
