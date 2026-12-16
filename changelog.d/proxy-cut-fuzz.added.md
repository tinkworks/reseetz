- `reseetz_server::cut::cut_bodies` exposes the Messages cut for embedding and fuzz targets. An
  SSE response with no content block now falls back to a whole-body v2 receipt instead of
  producing a request-only v3 receipt that leaves the response uncommitted.
