# Verifying receipts

`reseetz verify` checks a receipt offline, or a directory of receipts as one signer's chain.
It reads no network and no clock: `started_ns` is the signer's claim, never judged.

```bash
reseetz verify path/to/00000000000000000001.receipt
reseetz verify --chain ~/.local/share/reseetz/receipts
reseetz verify path/to/00000000000000000001.receipt --json
reseetz verify --chain ~/.local/share/reseetz/receipts --json
```

| Flag | What |
| --- | --- |
| `--chain <dir>` | verify every `*.receipt` in `<dir>` as one signer's chain, in file-name order |
| `--json` | print one JSON object to stdout instead of the text report |
| `--require-provider-proof` | fail unless the receipt carries a provider proof (receipts carry none yet, so it always fails) |

`--chain` and a positional receipt are mutually exclusive.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | valid receipt or chain; a chain's recorded refusal gaps alone do not invalidate it |
| `1` | invalid receipt or chain, or a read, parse or provider-proof failure |
| `2` | usage error (clap: missing path, `--chain` with a receipt, unknown flag); not JSON |

On failure the human error line still goes to stderr. With `--json`, a failure also prints a
JSON object to stdout before exiting non-zero.

## What is checked

A valid receipt reports the checks that passed:

- `signature and structure verified`
- `version, field rules and field ranges verified`

and what was not checked:

- `signer trust (no trusted key was given; a valid signature by an unknown key proves only that key signed)`
- `provider proof (receipts carry none)`
- `disclosed parts (none were given to this command)`
- `time plausibility (started_ns is the signer's claim)`

The text report prints these lines verbatim; the JSON report carries the same strings in the
`checked` and `not_checked` arrays.

## JSON contract

With `--json`, stdout is one JSON object (pretty-printed).

### Single receipt, valid

```json
{
  "valid": true,
  "mode": "receipt",
  "path": "<as given>",
  "version": 1,
  "signer": "<lowercase hex, 64 characters>",
  "capture": {
    "method": "<str>",
    "path": "<str>",
    "status": 200,
    "started_ns": 0,
    "elapsed_ns": 0,
    "flags": 0,
    "truncated": false
  },
  "parts": [
    {"index": 0, "kind": 1, "kind_name": "request body", "commitment": "<hex 64>"}
  ],
  "chain": null,
  "checked": ["signature and structure verified", "version, field rules and field ranges verified"],
  "not_checked": ["...the four strings above..."]
}
```

For a chained (version 2 or 3) receipt, `chain` is
`{"seq": <u64>, "prev": "<hex 64>", "refused": <u64>}` instead of `null`.

### Chain, valid or invalid

```json
{
  "valid": true,
  "mode": "chain",
  "directory": "<as given>",
  "receipts": 3,
  "files": ["<sorted file paths as read>"],
  "problems": [],
  "gaps": [{"after_seq": 1, "seq": 2, "refused": 2}],
  "total_refused": 2,
  "checked": ["...the two strings above..."],
  "not_checked": ["...the four strings above..."]
}
```

An invalid chain has `"valid": false` and `problems` holds the Display text of each chain
problem (for example `missing seq 1 (expected seq 1 after the previous receipt, found seq 2)`);
it still exits non-zero. Recorded refusal gaps are reported in `gaps` (`after_seq` is `null`
for a gap before seq 0) and never invalidate a chain on their own.

### Failure

A receipt or chain read/parse failure, or a `--require-provider-proof` failure, prints:

```json
{
  "valid": false,
  "error": "<the same reason text the text report uses>"
}
```

For a chain parse failure, `<error>` is `"<path>: <reason>"`. The command then exits non-zero
with the same message on stderr.
