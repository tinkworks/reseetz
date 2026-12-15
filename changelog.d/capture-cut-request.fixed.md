- A capture of an exchange whose request was cut short now keeps the request bytes the proxy
  received. When the provider answers before the request ends, the capture holds the prefix that
  arrived by then instead of an empty request body. When the agent stops sending, hangs up or (over
  HTTP/2) resets or ends its stream short, and no answer comes, the exchange is now captured,
  flagged truncated, with that prefix, no response body and status `NO_RESPONSE` (0); before,
  nothing was recorded. An exchange is still captured at most once.
