# reseetz

Proves what a model said: a proxy between an agent and its model provider that keeps verifiable receipts.

**Status: signed receipts work; provider proofs don't yet.** What works today:

- **The proxy.** `reseetz proxy` passes Anthropic Messages API traffic through unchanged, SSE
  included, and captures each exchange ([docs/proxy.md](docs/proxy.md)).
- **Signed capture.** Each exchange is signed with your key ([docs/signing-key.md](docs/signing-key.md))
  as it completes, cut into Messages parts (system prompt, messages, response blocks) when the
  exchange has that shape, so a part can later be disclosed on its own.
- **Receipt files.** One chained receipt per exchange, with its salts beside it, fsynced before it
  counts as written; a restart after a crash chains from the last receipt that verifies
  ([docs/receipt.md](docs/receipt.md#restart-after-a-crash)).
- **Verification.** `reseetz verify` checks a receipt, or a directory as a chain, offline
  ([docs/verify.md](docs/verify.md)).

Signing adds 6409 µs to an exchange through the proxy, almost all of it the flush that makes the
receipt durable ([B3](docs/benchmarks.md#receipt-signing-in-the-proxy)); a receipt is 270 bytes and
its salts 64 ([B4, B5](docs/benchmarks.md#receipt-signing-in-the-proxy)).

Not yet: a proof that the response came from the provider
([milestone 3](https://github.com/tinkworks/reseetz/milestone/3)), selective disclosure with erk's
redactions end to end ([milestone 4](https://github.com/tinkworks/reseetz/milestone/4)), and the
integration in waaagh and mek ([milestone 5](https://github.com/tinkworks/reseetz/milestone/5)). The
[milestones](https://github.com/tinkworks/reseetz/milestones) list the order of work. The repository
started as the [rust-build](https://github.com/tinkworks/rust-build) template.

## What it is for

An agent says "the model told me to do this". A reviewer has only the agent's transcript, and a
transcript can be edited. reseetz sits in the path of every model call and keeps a receipt for it:

- **Signed capture.** The client signs the captured context with the user's key when it captures it.
  This shows who submitted it and that it has not changed since.
- **Provider proof.** A proof that the response came from the provider's server, made without the
  provider's help (TLSNotary style: MPC-TLS or a notary). It reveals neither the API key nor the parts
  that were redacted.

A receipt is a small, versioned file ([format](docs/receipt.md)). A command-line tool verifies it offline, and so does mek's server.

## Where it sits

reseetz is one part of a platform of separate repositories:

- **waaagh** (the agent operator) sends its model traffic through reseetz.
- **mek** (source hosting and code review): its CLI and MCP server send agent operations through
  reseetz, and mek's server checks that reseetz was in the pipe and was used properly.
- **erk** (the secrets scrubber) removes secrets before anything is uploaded. Receipts must stay valid
  after that redaction.

reseetz is not a scrubber and it does not judge whether a model was right. It shows what was said.
[docs/threat-model.md](docs/threat-model.md) lists who a receipt and a provider proof defend against,
what stops each attack, and what they do not show.

## Layout

| Path | What |
| --- | --- |
| `crates/reseetz-core` | Clock, id generators, retry, rate limiter and other small building blocks. |
| `crates/reseetz-attest` | Ed25519 signed attestations and a signer allowlist ([docs/attest.md](docs/attest.md)). |
| `crates/reseetz-tls` | rustls configs on the `ring` provider; the user signing key ([docs/signing-key.md](docs/signing-key.md)). |
| `crates/reseetz-receipt` | Receipt formats 1 to 3: signed receipts, strictly parsed and verified offline ([docs/receipt.md](docs/receipt.md)). |
| `crates/reseetz-server` | The Messages proxy, capture and signing; `ProxyServer` embeds it in another program ([docs/proxy.md](docs/proxy.md)). |
| `crates/reseetz-client` | The proxy's connection to the provider: TCP and rustls with ALPN and timeouts. |
| `crates/reseetz-telemetry` | Logs as text or JSON, and OpenTelemetry export (feature `otel`). |
| `apps/reseetz` | The CLI: `proxy`, `verify` and `key`. |

## Commands

| Command | |
| --- | --- |
| `reseetz proxy` | the pass-through proxy an agent points its base URL at ([docs/proxy.md](docs/proxy.md)) |
| `reseetz verify` | verify a receipt offline, or a directory as a chain (`--chain`), and report what was checked and what was not ([docs/verify.md](docs/verify.md)) |
| `reseetz key` | the signing key: create it, show its public key |

## Releases

The release process is described in [RELEASING.md](RELEASING.md); the automation is
[.github/workflows/release.yml](.github/workflows/release.yml).

One-time setup:

1. `scripts/release/setup-github.sh` creates the `release` and `crates-io` environments, deployable
   from `main` and `v*` tags (needs `gh` with admin on the repository).
2. Add the `HOMEBREW_TAP_TOKEN` secret in the `release` environment (fine-grained PAT, Contents:
   read/write on `tinkworks/homebrew-tap`), or set the repository variable `HOMEBREW_TAP=false` to
   skip the Homebrew tap.
3. No crate publishes to crates.io today (root `publish = false`). If a crate opts in, do the first
   publish with `scripts/release/first-publish.sh` and add its trusted publisher; see
   [Releases → crates.io](RELEASING.md#cratesio).

Then `make release VERSION=X.Y.Z` opens the release PR. Merging it publishes: the GitHub release
(and the `vX.Y.Z` tag once published), binaries, the GHCR image, the Homebrew formula for stable
versions, and crates.io when publishable.

## Build

```bash
cargo c && cargo lint && cargo t
```

See [AGENTS.md](AGENTS.md) for the working rules and [docs/](docs/) for development, CI, fuzzing and
verification notes.
[docs/research/provider-proofs.md](docs/research/provider-proofs.md) surveys ways to prove a provider
returned a response. [docs/benchmarks.md](docs/benchmarks.md) is where reseetz's own measurements go.

## License

Licensed under the [Functional Source License, Version 1.1, ALv2 Future License](LICENSE-FSL.md)
(FSL-1.1-ALv2): the source is available, you may use it for anything except a competing service, and
each version becomes Apache-2.0 two years after its release. Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in this project by you is licensed the same way.
