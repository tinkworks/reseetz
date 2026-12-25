- When the receipt directory can't be flushed to disk, the proxy removes the receipt it just wrote
  and now flushes that removal too, so a crash right after does not bring the receipt back.
