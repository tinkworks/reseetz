# Benchmarks

This file is the one source of every number reseetz publishes. Each row gives our value, the
date, the machine and the command that reproduces it. The README and other docs only quote rows
from here, by row id. The rules are in [AGENTS.md](../AGENTS.md#benchmarks-and-public-docs).

Values are medians. A row shows how many runs it took and their range. A number from a shared or
CI machine says so in its machine column.

The nightly `Properties` run compares the speed of signing and redaction with that of the commit the nightly run before it
measured, 8 runs of each in turn on one machine, with [perf-report](https://github.com/tinkworks/perf-report)
(`scripts/perf.sh`). It fails nothing, its answer is in the run's summary, and no row here comes from it.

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
| `M2` | Intel Xeon @ 2.20 GHz, 4 vCPUs, 3 GiB RAM, Linux x86_64, cloud VM on a shared host |
| `M3` | Intel Xeon @ 2.10 GHz, 4 vCPUs, 15 GiB RAM, Linux x86_64 (ext4), cloud VM on a shared host |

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
thread, and receipts are written one at a time, so a busy proxy pays it per exchange (below).

### Many exchanges at once

The same command then sends 640 exchanges from 8 and from 32 clients, each its next one as soon as
the last is read. The connection closes after the receipt is written, so "signed" is receipts per
second. The clients, the proxy and the provider share one process.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| B20 | Exchanges per second, 8 at once, no signer | 26894 | 5 (25742–27711) | 2026-12-24 | `M3` | `cargo run --release -p reseetz-server --example measure_receipt` |
| B21 | Exchanges per second, 8 at once, signed | 633 | 5 (574–1218) | 2026-12-24 | `M3` | same |
| B22 | Exchanges per second, 32 at once, no signer | 12102 | 5 (10138–13106) | 2026-12-24 | `M3` | same |
| B23 | Exchanges per second, 32 at once, signed | 672 | 5 (655–1352) | 2026-12-24 | `M3` | same |
| B24 | Median round trip, 32 at once, signed | 45875 µs | 5 (22884–47400 µs) | 2026-12-24 | `M3` | same |

The signed rate is about the same with 32 clients as with 8: receipts are written one at a time, and
more clients only wait longer (B24). In the same runs, signing one exchange at a time added 699 µs
(5 runs, 628–1746 µs), so the disk of `M3` flushes much faster than that of `M1` (B3) and these rows
say nothing about macOS. The disk is shared, and the ranges are wide.

On `M3` the proxy does not need group commit (one directory flush for several receipts): agents would
have to finish more than 600 exchanges every second to reach the limit. It would also save at most
one of the three flushes a receipt takes on Linux, where the `fsync` of each file is a full one. On
macOS the directory's flush is nearly the whole cost, so the limit is lower and group commit would
save more. That is unmeasured, listed in [benchmarks-pending.md](benchmarks-pending.md).

## Applying a redaction list

`redact::apply` ([erk.md](erk.md)) on a capture and its list, without the time erk takes. "Before" is commit
`7546efa`, the first version of the contract, on the same day and machine with the same shapes. "Large" is 64 MiB of
nested tool results in 64 parts. The peak memory is the whole program's, as `/usr/bin/time -l` says for the built
example, the capture included. `M1` was shared with other builds (load average 12 to 15).

| Row | Measure | Value | Before | Peak memory (before) | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| B6 | One message of 2 KiB, nothing found | 23 µs | 12 µs | 1 MiB (1 MiB) | 5 (21–46 µs) | 2026-12-22 | `M1` | `cargo run --release -p reseetz-receipt --example measure_redaction -- small` |
| B7 | Large, nothing found | 528 ms | 288 ms | 248 MiB (339 MiB) | 5 (521–556 ms) | 2026-12-22 | `M1` | `cargo run --release -p reseetz-receipt --example measure_redaction -- large` |
| B8 | Large, 100 values found | 777 ms | 1686 ms | 250 MiB (342 MiB) | 5 (764–792 ms) | 2026-12-22 | `M1` | `cargo run --release -p reseetz-receipt --example measure_redaction -- large 100` |
| B9 | Large, 10,000 values found (the limit) | 1029 ms | not run | 272 MiB | 5 (1024–1034 ms) | 2026-12-22 | `M1` | `cargo run --release -p reseetz-receipt --example measure_redaction -- large 10000` |

The text view that erk reads grew too: from 1.86 to 2.67 times the content for the large capture, because it now
holds the text on both sides of each quote. Before, the time grew with the number of found values (1,000 took 14 s);
now one pass over a text looks for all of them. The example's other shapes are 32 MiB made to be slow: the slowest takes
631 ms, and none takes more than 416 MiB (before: 347 ms and 900 MiB), as a text view over 64 MiB is refused.

## Build size without the database and job parts

What removing the template's database and job crates (`reseetz-db`, `reseetz-jobs`, with the `postgres`
and `valkey` features, #124) saved. "Before" is commit `4367dc5`, measured on the same machine the same day
just before "after", one build at a time and nothing else building. `full` is the feature set releases
ship: before, OpenTelemetry, Postgres and Valkey; after, OpenTelemetry. The crate count is the distinct
packages, workspace crates included:

```bash
cargo tree --locked --workspace --all-features -e normal,build,dev --prefix none | sed 's/ (\*)$//; s/ (proc-macro)$//' | sort -u | wc -l
cargo tree --locked -p reseetz --features full -e normal,build --prefix none | sed 's/ (\*)$//; s/ (proc-macro)$//' | sort -u | wc -l
```

A clean build is a debug build of the CLI into an empty target directory, with every source already
downloaded:

```bash
rm -rf /tmp/t && time CARGO_TARGET_DIR=/tmp/t cargo build --locked -p reseetz --features full
```

| Row | Measure | Value | Before | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- | --- |
| B10 | Crates in the workspace's graph, every feature and dev-dependency | 171 | 264 | 1 (171) | 2026-12-22 | `M2` | the first `cargo tree` above |
| B11 | Crates in the shipped CLI's graph (`reseetz --features full`) | 165 | 238 | 1 (165) | 2026-12-22 | `M2` | the second `cargo tree` above |
| B12 | Clean debug build of the shipped CLI | 97.3 s | 120.7 s (3 runs, 119.7–124.7 s) | 3 (93.9–99.5 s) | 2026-12-22 | `M2` | the `cargo build` above |

## Build size without the template's server and commands

What cutting the rest of the template (#138) changed. "Before" is `131117a`, the commit above it. Both
were built on the same machine in turns, with 2 build jobs. `M1` was shared with other builds (load
average 14 to 18). The crate counts use the two `cargo tree` commands above; "before" is one less than
B10 and B11 because `cargo tree` lists the dependencies for the system it runs on, here macOS.

```bash
rm -rf /tmp/t && time CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR=/tmp/t cargo build --locked -p reseetz --features full
CARGO_TARGET_DIR=/tmp/t cargo build --locked --profile dist -p reseetz --features full
```

| Row | Measure | Value | Before | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- | --- |
| B13 | Crates in the workspace's graph, every feature and dev-dependency | 136 | 170 | 1 (136) | 2026-12-22 | `M1` | the first `cargo tree` above |
| B14 | Crates in the shipped CLI's graph (`reseetz --features full`) | 130 | 164 | 1 (130) | 2026-12-22 | `M1` | the second `cargo tree` above |
| B15 | Clean debug build of the shipped CLI | 32.1 s | 36.2 s (3 runs, 35.9–39.2 s) | 3 (31.6–32.4 s) | 2026-12-22 | `M1` | the first `cargo build` above |
| B16 | Size of the debug binary | 27,377,512 bytes | 36,826,632 bytes | 3 (the same) | 2026-12-22 | `M1` | `stat -f %z /tmp/t/debug/reseetz` after B15 |
| B17 | Size of the released binary (`dist` profile) | 6,157,344 bytes | 8,042,592 bytes | 1 | 2026-12-22 | `M1` | the second `cargo build` above |

## Build size without OpenTelemetry

What removing the OpenTelemetry export and the unused modules of `reseetz-core` (#143) changed. "Before"
is B13 and B14, commit `a9be178`. The `full` feature went with it, so the commands above that name it run
only at the commits before; now they are:

```bash
cargo tree --locked --workspace --all-features -e normal,build,dev --prefix none | sed 's/ (\*)$//; s/ (proc-macro)$//' | sort -u | wc -l
cargo tree --locked -p reseetz -e normal,build --prefix none | sed 's/ (\*)$//; s/ (proc-macro)$//' | sort -u | wc -l
```

| Row | Measure | Value | Before | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- | --- |
| B18 | Crates in the workspace's graph, every feature and dev-dependency | 114 | 136 | 1 (114) | 2026-12-22 | `M1` | the first `cargo tree` here |
| B19 | Crates in the shipped CLI's graph | 108 | 130 | 1 (108) | 2026-12-22 | `M1` | the second `cargo tree` here |

## Not yet measured

Claims with no number yet are listed in [benchmarks-pending.md](benchmarks-pending.md), a file of
independent bullets that merges without conflicts.
