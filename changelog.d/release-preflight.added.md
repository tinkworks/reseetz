- Releases check their one-time setup first: a crate that was never on crates.io fails the
  `verify` job in seconds (a warning on the release PR's dry run) instead of the publish job
  after every build. `scripts/release/first-publish.sh` does the first publish and prints each
  crate's trusted-publisher page; `scripts/release/setup-github.sh` creates the environments.
