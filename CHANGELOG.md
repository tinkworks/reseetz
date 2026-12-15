# Changelog

User-visible changes, in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format.
Don't edit this file: add a fragment in [changelog.d/](changelog.d/README.md).
`scripts/release/release.sh X.Y.Z` folds the fragments and anything still under `## [Unreleased]`
into the release's heading.

## [Unreleased]

## [0.1.0] - 2026-12-15

### Added

- The Messages proxy can record each exchange in memory as one capture: method, path (without its
  query), request body, response body, status and timing from the injected clock. A capture holds
  no request or response header, so the API key and every credential header stay out of it.
- The proxy now writes chained (version 2) receipts: each carries its sequence number, the hash of
  the previous receipt, and how many exchanges the capture store refused since it, so a dropped
  exchange shows inside a chain.
- `reseetz verify --chain <dir>` verifies a directory's receipts as one chain and reports a
  missing, repeated or reordered receipt and each recorded refusal gap.
- A pass-through proxy for the Anthropic Messages API forwards requests and streams responses
  unchanged over TLS. It refuses plain `http` upstreams except on loopback, refuses credentials in
  the upstream URL, and answers 502 within 10 seconds when the upstream does not accept a
  connection or finish the TLS handshake.
- The proxy now writes version 3 receipts for Messages exchanges: the system prompt, each
  message, tool call, tool result and response block is its own salted commitment, so one part
  can be hidden or disclosed without breaking the signature. Exchanges that cannot be cut
  exactly (a truncated exchange, a non-JSON body, an unexpected stream shape) fall back to
  whole-body version 2 receipts in the same chain. `reseetz verify` prints each part's kind
  (system prompt, message, tool call, tool result, response block).
- `reseetz proxy` runs the pass-through proxy an agent points its base URL at
  (`ANTHROPIC_BASE_URL=http://127.0.0.1:8080` for Claude Code). It listens on loopback only, and
  before it listens it checks the upstream URL, loads the signing key from its file (refusing one
  others can read), and creates the receipt directory owner-only or refuses one others can access.
  Ctrl-C or SIGTERM drains requests in flight and exits cleanly. See docs/proxy.md.
- The receipt format of `docs/receipt.md` now has a library, `reseetz-receipt`: it builds and
  encodes signed receipts and strictly parses and verifies them (signature first, then the
  body and its field rules), and checks a disclosed part against its commitment. The worked
  examples in `docs/receipt-examples/` parse with it and rebuild byte for byte.
- The receipt format is specified in `docs/receipt.md`: fields, canonical encoding, signature, size limits
  and what a verifier rejects, with two worked example receipts.
- `reseetz proxy` now signs each capture at capture time with the signing key and writes its v1
  receipt, with the salts needed to disclose its bodies kept beside it, into the receipt
  directory, never overwriting an existing file. A capture the receipt format cannot encode gets
  no receipt and is counted by reason; signing never changes or fails the proxied exchange.
- `reseetz key new` creates the Ed25519 key that signs captures, readable only by you, in a
  directory only you can write, and never replaces an existing one. A crash while it writes leaves
  no half-written key; a leftover or cut-short file gets an error that says how to recover.
  `reseetz key show` prints the public key and refuses a key file or directory that others can
  access, or a symlink.
- `reseetz verify <receipt>` checks a version 1 receipt offline (signature, version, structure
  and every field rule), exits 0 on a good receipt and non-zero with the reason on a bad one,
  and reports what was checked and what was not (signer trust, a provider proof, disclosed parts
  and time plausibility). `--require-provider-proof` fails on v1 receipts, which carry no
  provider proof.
- `reseetz verify --json` prints a single JSON object for a receipt or a chain: parsed fields,
  captured metadata, parts, chain gaps and problems, the rejection reason on failure, and what
  was checked and not checked. The default text report and exit codes are unchanged.

### Changed

- The proxy's in-memory capture store is bounded (1024 captures and 256 MiB by default, set when the
  store is made; bodies are shrunk to their length when stored, so the byte limit is real memory).
  When a capture does not fit, the store refuses it and every later one until the next take: the
  refused exchange is counted and logged without any request data, and still passes through
  unchanged. `take()` hands over the captures and, in the same step, how many exchanges were refused
  after them (`Taken::refused_after`), so a signer can tell a run with a gap from a complete one.
  The warning is logged for the first refusal after each take and then each time the count doubles.
- `CaptureStore::with_limits` now returns an error when `max_bytes` is below `MIN_MAX_BYTES`
  (64 MiB of bodies plus 64 KiB for the request line): a smaller limit let one large response close
  the store until the next take. A refused exchange no longer logs "exchange captured" first, and a
  refused one no longer has its bodies copied before it is turned away.
- reseetz is now licensed under FSL-1.1-ALv2 (Functional Source License, converting to Apache-2.0 after two years) instead of MIT OR Apache-2.0.

### Fixed

- A capture of an exchange whose request was cut short now keeps the request bytes the proxy
  received. When the provider answers before the request ends, the capture holds the prefix that
  arrived by then instead of an empty request body. When the agent stops sending, hangs up or (over
  HTTP/2) resets or ends its stream short after the proxy started sending the request upstream,
  and no answer comes, the exchange is now captured, flagged truncated, with that prefix, no
  response body and status `NO_RESPONSE` (0); before, nothing was recorded. An agent that leaves
  while the proxy is still connecting to the provider is not captured, as before. An exchange is
  still captured at most once.

### Security

- The proxy app can only be served through `serve_proxy`, which refuses to start on a non-loopback
  address (`0.0.0.0` and `[::]` included) without TLS, so an agent's API key no longer crosses a
  network in the clear. The error names the address; configure TLS or bind to a loopback address.
  `reseetz proxy` (#5) inherits this because it must call `serve_proxy`.

