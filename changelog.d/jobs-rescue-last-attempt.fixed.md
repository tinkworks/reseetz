- Background jobs: a job whose worker died on its last attempt is discarded by the hourly rescue
  instead of being run again past `max_attempts`, so a job that crashes its worker every time no
  longer retries forever.
- A job retried or snoozed for longer than about 272 years (`Duration::MAX`, meaning "never") is
  scheduled that far out on every store: the in-memory store panicked, the Postgres store
  failed the update, and on Windows the in-memory store would have run it at once.
