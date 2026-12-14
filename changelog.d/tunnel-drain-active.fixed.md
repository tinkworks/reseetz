- Tunnel: a connection aborted at the shutdown drain timeout is counted closed, so the `active`
  connections gauge returns to zero after shutdown instead of keeping the aborted ones.
