- `reseetz proxy` runs the pass-through proxy an agent points its base URL at
  (`ANTHROPIC_BASE_URL=http://127.0.0.1:8080` for Claude Code). It listens on loopback only, and
  before it listens it checks the upstream URL, loads the signing key from its file (refusing one
  others can read), and creates the receipt directory owner-only or refuses one others can access.
  Ctrl-C or SIGTERM drains requests in flight and exits cleanly. See docs/proxy.md.
