# Benchmarks

This file is the one source of every number reseetz publishes. Each row gives our value, the
date, the machine and the command that reproduces it. The README and other docs only quote rows
from here, by row id. The rules are in [AGENTS.md](../AGENTS.md#benchmarks-and-public-docs).

Values are medians. A row shows how many runs it took and their range. A number from a shared or
CI machine says so in its machine column.

## Format

- A row id is a capital letter and a number (`B1`), unique in the file. Group rows in sections
  by what they measure, one table per section.
- The columns are `Row`, `Measure`, `Value`, `Runs (range)`, `Date`, `Machine`, `Command`. A
  section may add columns (a second value, memory), but not drop these.
- `Date` is `YYYY-MM-DD`. `Machine` is an id from the Machines table, so add the machine first.
- `Command` reproduces the value.
- A doc cites a row as `[B1](benchmarks.md#section-heading)`; `cargo t` checks that the README's
  links resolve.

## Machines

| Id | Machine |
| --- | --- |
| `M1` | Apple M3 Max (16 cores), macOS arm64, local workstation |

## Receipt signing in the proxy

An exchange through the in-process proxy ([#20](../crates/reseetz-server/examples/embed.rs)):
an HTTP/1.1 `POST /v1/messages` against a loopback fake provider, one exchange at a time,
round trip measured from writing the request to reading the whole response. "Signed" is the
same path with a `ReceiptSigner`, which writes a v3 receipt (and its salts sidecar) per
exchange. The command prints every run; each row is the median of the runs' own medians.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| B1 | Per-exchange round trip, no signer | 152 µs | 5 (148–164 µs) | 2026-12-16 | `M1` | `cargo run --release -p reseetz-server --example measure_receipt` |
| B2 | Per-exchange round trip, signed (receipt fsynced) | 6580 µs | 5 (6122–7132 µs) | 2026-12-20 | `M1` | same |
| B3 | Added per exchange by signing (B2 − B1 of the same run) | 6409 µs | 5 (6008–6972 µs) | 2026-12-20 | `M1` | same |
| B4 | Receipt file size (v3 Messages cut) | 270 bytes | 5 (270 bytes) | 2026-12-16 | `M1` | same |
| B5 | Salts sidecar size | 64 bytes | 5 (64 bytes) | 2026-12-16 | `M1` | same |

Signing costs more than the exchange it records, and since #120 nearly all of it is making the
receipt durable: each file gets a plain `fsync` before it is linked and the directory one
`F_FULLFSYNC` after (docs/receipt.md, "Restart after a crash"), which on macOS is the flush of the
drive's write cache. Before that change the same command gave B2 583 µs and B3 421 µs (2026-12-16),
and 546 µs and 407 µs (5 runs, medians, ranges 514–588 µs and 281–441 µs) on 2026-12-20 on `M1`
just before the new runs. Syncing each file with std's `sync_all` (`F_FULLFSYNC` three times per
receipt) measured B3 at 17448 µs (5 runs, 16871–18510 µs) the same day, so the files take the plain
`fsync` and only the directory the full flush. The 2026-12-20 runs shared `M1` with other builds
(load average 5 to 9).

The exchange is forwarded and answered first, and the store push doesn't wait for the receipt,
but the flush holds the connection's end (the round trip above reads to the close) and a runtime
thread, and receipts are written one at a time, so a busy proxy pays it per exchange. Whether a
proxy with many exchanges at once needs group commit (one flush for every receipt written within a
few milliseconds) is unmeasured, listed in [benchmarks-pending.md](benchmarks-pending.md).

## Not yet measured

Claims with no number yet are listed in [benchmarks-pending.md](benchmarks-pending.md), a file of
independent bullets that merges without conflicts.
