- The proxy forwards any complete HTTP/1.1 request, even when the agent stops sending or hangs up
  right after sending it. The provider answers it, and may bill it, and the exchange is captured
  like any other; before, such a request could be dropped without reaching the provider. A request
  cut short of its `content-length` is still captured as cut.
