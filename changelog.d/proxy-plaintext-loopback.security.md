- The proxy app can only be served through `serve_proxy`, which refuses to start on a non-loopback
  address (`0.0.0.0` and `[::]` included) without TLS, so an agent's API key no longer crosses a
  network in the clear. The error names the address; configure TLS or bind to a loopback address.
  `reseetz proxy` (#5) inherits this because it must call `serve_proxy`.
