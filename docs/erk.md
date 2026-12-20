# Redaction with erk

erk (tinkworks/erk) finds secrets in text and reports where. reseetz holds a capture whose parts are
committed to in a signed receipt. This page is the contract between them: how erk reports a
redaction, and how reseetz applies it to make a redacted receipt. The code is `reseetz_receipt::redact`;
where code and this page differ, the page wins and the code has a bug. Key words (MUST, MUST NOT) are
used as in RFC 2119.

## The rule: redaction fails closed

A redaction list is applied whole or not at all. Every one of these is an error, and an error returns
no receipt, no disclosure and no partial result:

- a span outside its part's content;
- a span off a character boundary, or empty or reversed;
- spans that overlap, repeat or are out of order;
- a report for a part that does not exist;
- a report for another version of the content (its `source` names a different commitment);
- a report in a format this version does not know: another `version`, a key it does not know, or
  a finding positioned by line, field, path or column rather than by bytes;
- a `count` that is not the number of findings, a repeated key, malformed or oversized JSON;
- two reports for one part, or a part with no report (nothing says erk looked at it);
- a part that is not UTF-8 text (erk could not have scanned those bytes as they are);
- a capture whose salt and content do not recompute the receipt's commitments.

The list is checked in full before anything is returned. A verifier never has to guess what a missing
or odd report meant: there is none that is not an error.

## What erk reports

erk's report is JSON, version 1 (`docs/report.schema.json` in erk; read at erk commit
`785c7119fcb1c3be6d3af241462400889a1dad10`, main; its reader for the same document is tinkworks/erk#106,
open when this was written). One report covers one scanned input:

```json
{"version":1,"source":"<label>","findings":[{"kind":"github-pat","placeholder":"[ERK:github-pat:1943149e]","start":30,"end":70}],"count":1}
```

reseetz uses only the whole-input shape: `start` and `end` are byte offsets in the input erk was
given, `end` is one past the last byte. `kind`, `placeholder` and `label` are never used to decide
anything and are never carried into a receipt. erk's other shapes (transcript `line` and `field`,
diff and log `path`, `line` and `column`) are refused: they do not say which bytes.

reseetz is erk's caller, so reseetz chooses what erk scans and what `source` says.

- **What erk scans: one part's content, as one piece of text.** That is the bytes the commitment is
  over (`docs/receipt.md`, "part.commitment"): for a version 3 receipt the compact JSON serialization
  of the part's value, for version 1 and 2 the whole captured body. No other bytes are scanned
  (not the header, not the receipt).
- **`source`** is `reseetz-part:<index>:<commitment>`: the part's position from 0 in decimal, no leading
  zeros, and its 32-byte commitment as 64 lowercase hex digits. The commitment is in the receipt
  already, so the label reveals nothing, and a report made for other content has another commitment:
  that is how "for another version of the content" is caught. With erk's CLI, `source` is the file
  name given, so write the part to a file of that name and run `erk redact --json <name>`.
- **The redaction list** is one report per part, every part, as JSON Lines: one report on each line,
  which is what concatenating erk's `--json` outputs gives. At most 16 MiB, at most 100,000 findings
  per report (erk's own limits).

A part with nothing found still needs its report (`"findings":[],"count":0`): that report is the only
statement that erk scanned it.

## Spans

- **Unit: bytes**, counted from 0 over the part's content as erk was given it. Not characters,
  not UTF-16 units, not offsets into the output erk wrote. (The sample's part 2 has `é` twice before the
  secret: the span starts at byte 36, character 34.)
- A span is `start..end`: `start < end`, `end <= content length`.
- Spans are in ascending order, and each `start` is at or after the previous `end`. Touching spans are
  fine; overlapping, repeated or reversed ones are not. erk writes them in this order already.
- `start` and `end` are on character boundaries of the content as UTF-8.
- Offsets are read as 64-bit and converted to `usize` with a checked conversion (32-bit targets); the
  module is `#![deny(clippy::arithmetic_side_effects)]`.

## What reseetz does with them

A part with one or more findings is **hidden whole**: its salt and content are not in the redacted
receipt, and its commitment, which the signature already covers, stands in for it. A part with no
findings is **disclosed**: its salt and content go with the receipt. `apply` returns one slot per part,
in order, `Hidden { index, kind }` or `Disclosed { index, kind, salt, content }`. The receipt itself is
not touched, so its signature verifies unchanged; no field is added (`docs/receipt.md`, "How
disclosures are packaged").

Why the whole part and not just the spans: a commitment is a hash of the whole content
(`docs/receipt.md`). Without the removed bytes, nobody can recompute it, so a part with a hole in it
cannot be checked against its commitment, and a verifier that accepted it would be taking the
redactor's word. Proving a part with a hole needs a new commitment (one over pieces of the part), which
is a new receipt version, not a field. That is the cost of the first version: a secret in a long message
hides the message. The spans are still used: they are checked against the content, so a list that does
not describe the part is an error rather than a guess, and they say which parts to hide. They are not
carried into the output: where a span is and how long it is would tell a reader the length of the
secret.

The module also checks, before any report is read, that the capture is the signed one: every part's salt
and content recompute its commitment, or the whole call is `OpeningMismatch`.

## What a verifier can prove about a redacted receipt

`Redacted::verify` (and any verifier that follows this page) does this after it has checked the
signature:

1. There is one slot per part of the receipt, in order, of the receipt's kind.
2. Each disclosed part recomputes its commitment from kind, index, salt and content.

Then it can say, and nothing more:

- **Something was removed, and where**: the hidden parts, by position and kind. It cannot tell *why*
  a part is hidden (a secret, or the holder's choice) and does not see how much was removed from it.
- **The rest is unchanged**: every disclosed part is byte for byte what was committed at capture, in its
  place, and the hidden parts are still bound by their signed commitments (they cannot be swapped or
  forged: `docs/verification.md`, claim 1).
- **That it is the same capture**: the receipt's signature and chain are as before.

It cannot prove that what was hidden was a secret, that erk found every secret (erk is best effort,
and "the secret no detector knows passes through"), or what is in a hidden part. A part holding a secret
that erk missed is disclosed with it.

## Version of this contract

This page is version 1 of the contract. A change to any rule above (a second report version, span units, a
new position shape, span-level hiding) is a new version and a new `source` prefix, never a reading of the
old one that is more generous; a reader that does not know it refuses it.

## The sample

`crates/reseetz-receipt/tests/erk/redactions.jsonl` is the output of erk's CLI (`erk redact --json`, built
from erk main at `785c7119fcb1c3be6d3af241462400889a1dad10`) on the four parts of the capture in
`redact.rs`'s tests, one file per part named by its `source`. It is committed, not generated, because
erk is not a dependency: both are FSL-1.1-ALv2, which `deny.toml` does not allow, and a license exception
is the owner's call (see the PR). The secrets in it are made up. When erk's report changes, make the
sample again with that erk and record its commit here.
