# Running the proxy

`reseetz proxy` sits between an agent and the Anthropic API. The agent sends its requests to the
proxy, and the proxy forwards them to the provider unchanged and streams the answers back, SSE
included. It captures each exchange as it passes and signs the capture at capture time (#4),
writing a chained v2 receipt ([docs/receipt.md](receipt.md)) for it into the receipt directory.

```bash
reseetz key new        # once: the signing key, ~/.config/reseetz/key.pk8 (docs/signing-key.md)
reseetz proxy          # listens on http://127.0.0.1:8080, forwards to https://api.anthropic.com
```

| Flag | Variable | Default |
| --- | --- | --- |
| `--listen` | `RESEETZ_LISTEN` | `127.0.0.1:8080` |
| `--upstream` | `RESEETZ_UPSTREAM` | `https://api.anthropic.com` |
| `--key-file` | `RESEETZ_KEY_FILE` | `$XDG_CONFIG_HOME/reseetz/key.pk8`, else `~/.config/reseetz/key.pk8` |
| `--receipt-dir` | `RESEETZ_RECEIPT_DIR` | `$XDG_DATA_HOME/reseetz/receipts`, else `~/.local/share/reseetz/receipts` |
| `--shutdown-timeout` | | `10s` |

Logs go to stderr. The proxy exports no traces: when the variable `OTEL_EXPORTER_OTLP_ENDPOINT` is set,
it logs a warning that says so.

## In a container

The image (`ghcr.io/tinkworks/reseetz`, built from [ci/Dockerfile](../ci/Dockerfile)) holds only the `reseetz`
binary and runs it as the user `nonroot`. The proxy needs two things from `docker run`:

- **A volume for the home directory**, `/home/nonroot`. The signing key and the receipts are written there;
  without a volume they are gone with the container.
- **The host's network.** The proxy listens on loopback only, so a published port (`-p`) doesn't reach it.

```bash
image=ghcr.io/tinkworks/reseetz:VERSION                        # newer than 0.1.0; see below
docker run --rm -v reseetz:/home/nonroot "$image" key new      # once; prints the public key
docker run -d --name reseetz --network host -v reseetz:/home/nonroot "$image" proxy
docker stop -t 20 reseetz                                      # requests in flight get up to 10 s, then it exits
docker run --rm -v reseetz:/home/nonroot "$image" verify --chain /home/nonroot/.local/share/reseetz/receipts
```

- The image of release 0.1.0 always starts the old `serve` command, so these lines need a later one. Until
  there is one, build it: `docker build -f ci/Dockerfile -t reseetz .`, and `image=reseetz`.
- The volume `reseetz` holds your private key: `docker volume rm reseetz` deletes it with the receipts.
- To use a key and receipts from the host, mount their directories instead, and run as their owner: the proxy
  refuses a key or receipt directory of another user. That user has no home in the image, so name both paths:

  ```bash
  docker run -d --name reseetz --network host --user "$(id -u):$(id -g)" \
    -v "$HOME/.config/reseetz:/config" -v "$HOME/.local/share/reseetz/receipts:/receipts" \
    "$image" proxy --key-file /config/key.pk8 --receipt-dir /receipts
  ```

  Make both directories first, the receipts one with mode 0700: Docker would make a missing one as root.
- An agent in another container can share the proxy's network instead: start the proxy without `--network host`
  and the agent with `--network container:reseetz`.
- Docker Desktop (macOS, Windows) runs containers in a virtual machine. There `--network host` reaches your own
  machine only with host networking switched on in its settings.

These commands were written from the Dockerfile and the code, not run by hand. The release workflow runs the
first form on each image it builds: `key new`, then `proxy` on the host's network with a volume, an answer, and
a clean stop.

## What it checks before it listens

Every setting is checked at startup, so a bad one fails at once rather than on the first request:

- **Listen address.** An IP address and port on loopback (`127.0.0.1`, `[::1]`); port `0` picks a
  free one. Anything else (`0.0.0.0`, a LAN address) is refused: the agent's API key crosses the
  proxy in plaintext, so for now the proxy only listens where no network can reach it.
- **Upstream.** `https`, or plain `http` to a loopback host only (a local test provider). A URL with
  credentials or a query is refused.
- **Signing key.** Loaded and checked as `reseetz key show` does: refused if it is missing, open to
  group or others, not yours, a symlink, or not a key. The key is read from its file only; no flag
  takes its contents, so it never shows in a process list or shell history.
- **Receipt directory.** Created with mode 0700 if it is missing. An existing one must be a
  directory you own that group and others cannot access, and is never changed: `chmod 700 <dir>`
  fixes a refusal. Receipts are written there as exchanges complete (next section).

A refused flag (a non-loopback `--listen`) exits with 2, like any usage error; a setting that fails
its check exits with 1. The message names the setting and how to fix it.

Ctrl-C or SIGTERM stops accepting connections, gives requests in flight `--shutdown-timeout` to
finish, and exits with 0.

## Receipts

When an exchange completes, the proxy signs its capture with the key from `--key-file` and writes
the receipt into the receipt directory before anything is queued for upload, whether or not the
in-memory capture store still had room for the capture: the receipt file is the durable record.
Each receipt and its salts file are fsynced, and the directory after them, before the receipt
counts as written ([receipt.md](receipt.md#restart-after-a-crash)); a restart after a crash skips a
newest receipt that does not verify, logs its sequence, and chains from the last one that does.
The `proxy listening` line then says how many it skipped (`skipped_receipts` in JSON logs) and which,
and `reseetz verify --chain <receipt-dir>` reports the same files.
Signing never changes or fails the exchange.

Each receipt is two files, named by a sequence number zero-padded to 20 digits and never
overwriting an existing file (taken numbers are skipped for later ones):

- `<seq>.receipt`: the canonical chained receipt bytes ([receipt.md](receipt.md)) — version 3
  when the exchange cut into Messages parts (system prompt, messages, tool calls and results,
  response blocks), version 2 over the whole bodies otherwise (a truncated exchange or any shape
  the cut does not recognize exactly).
- `<seq>.receipt.salts`: the raw per-part salts, 32 bytes each in part order (two for a whole-body
  v2 receipt), kept next to the receipt so a part can later be disclosed against its commitment.
  This sidecar is interim storage; disclosures are not packaged by the proxy yet.

Each receipt carries its per-signer sequence number, the SHA-256 of the previous receipt, and how
many exchanges the capture store refused between the previous receipt and this one, so a gap
inside one chain shows: `reseetz verify --chain <receipt-dir>` reports a dropped, repeated or
reordered receipt and each recorded refusal gap. Chaining does not prevent starting a new chain
or signing with a new key, and bypassing reseetz entirely shows nothing at all.

A capture the format cannot encode (docs/receipt.md, "Captures the format cannot encode": a
lower-case method, an `OPTIONS *` path, a status outside 100–599 including an unanswered
exchange, or a time past `u64` nanoseconds) gets no receipt instead of a rewritten one. Each
refusal is counted by reason (`method`, `path`, `status`, `time`, and the writer's own
`flags`/`split`/`write`/`internal`) and logged with the reason and count only — never a body,
header or key. The exchange itself was already forwarded and answered unchanged.

## Point an agent at the proxy

An agent reaches the proxy by its base URL: the scheme, host and port it would otherwise use for
`https://api.anthropic.com`. The agent keeps its own API key and sends it as usual; the proxy forwards
it to the provider and never logs or captures it.

**Claude Code** reads `ANTHROPIC_BASE_URL`:

```bash
ANTHROPIC_BASE_URL=http://127.0.0.1:8080 claude
```

**Anthropic SDKs** take the same variable, or a base URL when the client is made:

```python
client = anthropic.Anthropic(base_url="http://127.0.0.1:8080")
```

```typescript
const client = new Anthropic({ baseURL: "http://127.0.0.1:8080" });
```

**Any other client** works the same way: replace `https://api.anthropic.com` with
`http://127.0.0.1:8080` (or the `--listen` address) and leave the path as it is. A request to
`http://127.0.0.1:8080/v1/messages` goes to `https://api.anthropic.com/v1/messages`. With
`--upstream` set to a base URL with a path, that path is put in front of the agent's.

## Embedding in a Rust program

A Rust program can start the same proxy in-process instead of running the CLI. `ProxyServer::bind`
takes an `Upstream` and `ServeOptions`, binds a listener (port `0` picks a free port), and applies
the same loopback/plaintext check as `reseetz proxy`; point the agent's base URL at `base_url()`
and stop it with `shutdown().await`, which drains in-flight requests. The capture and signing pieces
are composed by the caller too: `Capturer` over a `CaptureStore` signs receipts through a
`ReceiptSigner` when added with `Upstream::with_capture`, or an upstream can be forwarded without
capture.

```rust
use reseetz_server::{ProxyServer, ServeOptions};
use reseetz_server::proxy::Upstream;

let upstream = Upstream::new("https://api.anthropic.com", reseetz_tls::ClientOptions::default())?;
let proxy = ProxyServer::bind(upstream, "127.0.0.1:0".parse()?, ServeOptions::default()).await?;
let base_url = proxy.base_url();
// Point the agent at `base_url`, then stop when done:
proxy.shutdown().await?;
```

The complete runnable wiring, with a fake provider, a capture store and a signed receipt, is in
[`crates/reseetz-server/examples/embed.rs`](../crates/reseetz-server/examples/embed.rs)
(`cargo run -p reseetz-server --example embed`).

Programs that cannot embed Rust use the `reseetz proxy` command's local HTTP address instead:
`reseetz proxy` listens on `http://127.0.0.1:8080` by default (or the address given to
`--listen`), so point the program's base URL there and leave the path unchanged.
