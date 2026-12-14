- `reseetz_core::ratelimit::Bucket::wait_time` returns `Duration::MAX` (never) for more tokens than the
  burst or for a bucket that doesn't refill, instead of a short or zero wait that kept a
  sleep-and-retry caller looping.
