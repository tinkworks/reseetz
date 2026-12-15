- A capture of an exchange whose request was cut short now keeps the request bytes the proxy
  received. When the provider answers before the request ends, the capture holds the prefix that
  arrived by then instead of an empty request body. When the agent stops sending, hangs up or (over
  HTTP/2) resets or ends its stream short after the proxy started sending the request upstream,
  and no answer comes, the exchange is now captured, flagged truncated, with that prefix, no
  response body and status `NO_RESPONSE` (0); before, nothing was recorded. An agent that leaves
  while the proxy is still connecting to the provider is not captured, as before. An exchange is
  still captured at most once.
