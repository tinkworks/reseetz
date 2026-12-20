# Fuzzing

The parsers that read network input have coverage-guided fuzz targets (`cargo fuzz`, libFuzzer)
in `fuzz/`. A panic in one is a denial of service, and a fuzzer finds the inputs that hand-written
and property tests miss.

| Target           | Code                                                                  | Checks beyond "no panic"                                       |
|------------------|-----------------------------------------------------------------------|----------------------------------------------------------------|
| `token_verify`   | `reseetz_tokens::Hmac256::verify`                                     | nothing verifies under a key that signed nothing               |
| `cursor_decode`  | `reseetz_core::paginator::decode`                                     | a decoded cursor re-encodes to the same value                  |
| `receipt_parse`  | `reseetz_receipt::Receipt::parse`                                     | a parsed receipt re-encodes and re-parses equal                |
| `attach_verify`  | `reseetz_receipt::attach::{Attachment::parse, verify}`                | a parsed attachment re-encodes to its input byte for byte      |
| `check_parse`    | `reseetz_receipt::check::CheckReceipt::parse`                         | a parsed check receipt re-encodes to its input byte for byte   |
| `receipt_verify` | `reseetz_receipt::verify_chain` and `check_disclosed`                 | a duplicated receipt is never a valid chain, reports consistent |
| `redaction_list` | `reseetz_receipt::redact::apply` | a list that applies verifies; no input panics |
| `proxy_cut_request` | `reseetz_server::cut::cut_bodies` (request body)                    | a cut is a valid split-1 body; a truncated capture never cuts  |
| `proxy_cut_response` | `reseetz_server::cut::cut_bodies` (JSON and SSE response body)     | a cut is a valid split-1 body; a truncated capture never cuts  |

`fuzz/` is its own workspace with its own `Cargo.lock`, on the nightly pinned in
`fuzz/rust-toolchain.toml`; the main workspace and its CI never build it.

## Running

```bash
cargo install cargo-fuzz --locked --version "$(scripts/ci/tools.sh version cargo-fuzz)"
cd fuzz
cargo fuzz run token_verify -- -max_total_time=60
```

The first run installs the pinned nightly. A crash writes `fuzz/artifacts/<target>/crash-*` and
prints the panic; replay it with `cargo fuzz run <target> fuzz/artifacts/<target>/crash-…`.

The `Fuzz` workflow runs each target for 10 minutes every night on main, from the corpus the last
run left (cached), and opens an issue per failing target with the input in base64 and the replay
command. A PR that changes `fuzz/` or a fuzzed parser runs each target for 30 seconds. Run it by hand with another
duration from the Actions tab (`seconds`).

## A crash

1. Replay it, find the cause, fix it.
2. Add the input as a named regression test in the crate (not only in the corpus): the test runs in
   every CI, the corpus only in the nightly fuzz job.
3. Add a changelog fragment for the fix if users could hit it.

## Adding a target

1. `fuzz/fuzz_targets/<name>.rs`: `fuzz_target!(|input: &str| { … })` (or `&[u8]` for binary
   formats). Call the parser, then assert what must hold for any input that parses (a round trip,
   a bound), not only that it returned.
2. A `[[bin]]` entry in `fuzz/Cargo.toml` and the target in `.github/workflows/fuzz.yml`'s matrix.
3. A row in the table above.

A parser that is pure and cheap is a good target. One that needs a socket or a runtime is better
served by a property test against a fake (`props`/`model` modules, docs/development.md).
