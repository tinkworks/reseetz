// What mek (tinkworks/mek) checks on a pull request to tinkworks/reseetz, beside .github/workflows/ci.yml.
// Shadow only: mek posts its check and nothing requires it; ci.yml's `ci` stays the required one.
//
// mek runs this file as the pull request leaves it (for a fork's: as it is on the default branch), on
// the files as they would be after the merge. Each machine function runs mek's own pinned tools, with
// no network.
//
// What only ci.yml checks:
//   - `cross`: clippy for macOS and Windows, and the loom tests.
//   - `attest`: the pre-push attestation of the head commit.
//   - `features`: `cargo hack --each-feature`. mek's `features` checks something else (below).
//   - `lint`'s `cargo doc`, and `static`'s cargo-shear and `ci-verdict workflows`.
//   - What mek has no function for yet (its docs/design.md, "What a pipeline can call"); a call would fail
//     the whole run: cargo-deny (`dependencyPolicy`), cargo-semver-checks (`publicApi`), the boundary
//     crates' lints (`checkUnsafe`; `repoRules` has the rule `unsafe`), tlala on ReceiptProtocol
//     (`verify`) and the changelog (`release`; changelog.yml has it).
//
// `plan`'s config is ci-verdict.toml's `nothing`, `[check.rust]` and `[check.release]` `paths`, copied;
// scripts/ci/mek-pipeline.test.sh fails when they, or the test filter below, differ from ci.yml's.
const { rust, release } = await plan({
  nothing: [
    ".bazel*",
    ".claude/**",
    ".editorconfig",
    ".githooks/**",
    ".github/**",
    ".shellcheckrc",
    "CHANGELOG.md",
    "CLAUDE.md",
    "LICENSE*",
    "Makefile",
    "RELEASING.md",
    "SECURITY.md",
    "_typos.toml",
    "bacon.toml",
    "bazel/**",
    "changelog.d/**",
    "ci/**",
    "docs/**",
    "fuzz/**",
    "mek/**",
    "repo-rules.toml",
    "scripts/**",
    "tools/**",
  ],
  check: {
    rust: {
      paths: [
        "**/Cargo.toml",
        "*.rs",
        ".cargo/**",
        ".config/nextest.toml",
        ".devcontainer/devcontainer.json",
        ".dockerignore",
        ".gitattributes",
        ".github/actions/**",
        ".github/workflows/ci.yml",
        ".github/workflows/release.yml",
        ".gitignore",
        ".template.toml",
        "AGENTS.md",
        "BUILD.bazel",
        "CONTRIBUTING.md",
        "Cargo.lock",
        "Cargo.toml",
        "MODULE.bazel",
        "README.md",
        "apps/**",
        "ci/attest-signers.txt",
        "ci/paths.txt",
        "ci/runtime-reads.txt",
        "ci/tools.sha256",
        "ci/tools.txt",
        "clippy.toml",
        "crates/**",
        "deny.toml",
        "docs/benchmarks.md",
        "docs/receipt-examples/**",
        "rust-toolchain.toml",
        "rustfmt.toml",
        "scripts/ci/actionlint.sh",
        "scripts/ci/ci-setup.sh",
        "scripts/ci/flaky.sh",
        "scripts/ci/pinned-binary.sh",
        "scripts/ci/stale-base.py",
        "scripts/ci/tools.sh",
        "scripts/ci/verdict.sh",
        "scripts/ci/vm-tools.sh",
        "scripts/cloud-env-setup.sh",
        "scripts/cross-clippy.sh",
        "scripts/leak-check.sh",
        "scripts/release/**",
        "scripts/stub-cc.sh",
        "scripts/verify.sh",
        "tools/**",
      ],
    },
    release: {
      paths: [
        "**/Cargo.toml",
        ".config/nextest.toml",
        ".github/workflows/ci.yml",
        ".github/workflows/release.yml",
        "Cargo.lock",
        "Cargo.toml",
        "apps/reseetz/tests/**",
        "ci/paths.txt",
        "ci/tools.txt",
        "crates/reseetz-testkit/**",
        "rust-toolchain.toml",
        "scripts/leak-check.sh",
        "scripts/release/**",
      ],
    },
  },
});

// The e2e release-script tests, the slowest, run only when something they read changed, as in ci.yml.
const withoutRelease = "not (binary(e2e) & test(/^(changelog_|first_publish_|publish_|release_|set_version_)/))";
const tests = {
  when: rust,
  profile: "ci",
  env: { NEXTEST_PROFILE: "ci", PBT_SEED: "20261212", PBT_FAILURE_DIR: "none" },
};

await Promise.all([
  // Compiles nothing.
  repoRules(),
  lockRules({ when: rust }),
  format(),
  textLint(),
  // Not shfmt: the scripts aren't formatted with it.
  shellLint({ tools: ["shellcheck", "actionlint", "zizmor"] }),
  shellTest({ paths: ["scripts/**/*.test.sh"] }),

  // Whether these commands build every dependency with the same features; compiles nothing.
  features({
    when: rust,
    runs: [
      { function: "lint", profile: "ci" },
      { function: "lint", profile: "ci", features: "all" },
      { function: "test", profile: "ci" },
    ],
  }),

  // Compiles.
  clippy({
    when: rust,
    sets: [
      { name: "default", profile: "ci" },
      { name: "all-features", profile: "ci", features: "all" },
    ],
  }),
  test(release ? tests : { ...tests, filter: withoutRelease }),
  // The Makefile's COVERAGE_FLOOR (repo-rules.toml, `mek-coverage-floor`). On the dev profile, which `ci` is
  // without debuginfo: mek's report looks only in that one's target directory.
  coverage({ when: rust, floor: 94, env: { NEXTEST_PROFILE: "ci" } }),
]);
