- Clippy rejects `Instant::now`, `SystemTime::now` and `tokio::time::sleep` without a reasoned `expect`. A project made
  from the template gets the rule with its next update, and has to change its own calls (docs/development.md, Lints).
