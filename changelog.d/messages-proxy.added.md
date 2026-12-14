- A pass-through proxy for the Anthropic Messages API forwards requests and streams responses
  unchanged over TLS. It refuses plain `http` upstreams except on loopback, refuses credentials in
  the upstream URL, and answers 502 within 10 seconds when the upstream does not accept a
  connection or finish the TLS handshake.
