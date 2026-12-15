# Running the proxy

`reseetz proxy` sits between an agent and the Anthropic API. The agent sends its requests to the
proxy, and the proxy forwards them to the provider unchanged and streams the answers back, SSE
included. It captures each exchange as it passes; signed receipts (#4) will be written from those
captures.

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
  fixes a refusal. Nothing is written there yet.

A refused flag (a non-loopback `--listen`) exits with 2, like any usage error; a setting that fails
its check exits with 1. The message names the setting and how to fix it.

Ctrl-C or SIGTERM stops accepting connections, gives requests in flight `--shutdown-timeout` to
finish, and exits with 0.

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
