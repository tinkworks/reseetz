# Redaction with erk

erk (tinkworks/erk) finds secrets in text and reports where. reseetz holds a capture whose parts are
committed to in a signed receipt. This page is the contract between them: how erk reports a
redaction, and how reseetz applies it to make a redacted receipt. The code is `reseetz_receipt::redact`;
where code and this page differ, the page wins and the code has a bug. Key words (MUST, MUST NOT) are
used as in RFC 2119.

## The rule

Redaction fails closed, and it hides on either of two texts and on repeats. In full:

1. **What is scanned.** Every part is scanned as two texts, and the request path as one. erk MUST be
   given all of them:
   - the **raw view**: the part's content exactly as committed (`docs/receipt.md`, "part.commitment"; for
     version 3 the compact JSON of the part's value, for 1 and 2 the whole captured body);
   - the **text view**: `text_view(content)`, the content cut at every quote that no backslash precedes,
     each piece with its JSON escapes decoded and ended by a newline, in order. A decoded piece that
     still holds a quote or an escape is followed by its own pieces, to 8 levels (JSON inside a string
     inside a string). A piece that could start inside an escape, because it was clipped after the
     backslash of a `\n`, is followed by its first line without the rest of the escape. The strings that a stream of events (`data:` lines) splits over its events follow,
     joined;
   - the **path view**: `path_view(path)`, the request path as signed, a newline, the path with its `%XX`
     decoded, a newline.

   Why both views of a part: erk reading the raw JSON sees `\n`, `\t`, `\"` and `\u0067` as those
   characters, not as what they stand for, so it misses a quoted
   `DB_PASSWORD=\"…\"`, a yaml password after `\n`, and a token with a `\u0067` in it. The text view has the
   real characters. The raw view is kept because it has the text around a value unbroken. Neither
   covers the other, so a finding in either hides the part.

   Why the cut does not ask which quotes open a string: tool output is often clipped, and JSON inside a
   string that is clipped, or that follows a stray quote (`5" wide`), has its quotes the wrong way round.
   Every piece is in the view, whichever side of a quote it is on.
2. **What hides a part.** A part is hidden whole if
   - erk reports a finding in either view of it, or
   - its raw content or its text view repeats a **found value**: the bytes of a span in any part, and the
     same bytes with their escapes decoded (`decode_body`, so a value found as `\u0067hp_…` is also looked
     for as `ghp_…`). A password erk found in one message is thereby hidden in every part that repeats
     it, raw, escaped, split over events, and in keys.

   A value of 16 bytes or more is repeated by **any 16 bytes of it**, so a clipped repeat counts. Pieces
   that hold a quote or white space, or fewer than 6 distinct bytes, are not looked for: they are the
   JSON around a value or a row of dashes. A value with no other piece is looked for whole. A value of 8 to
   15 bytes is looked for whole, if it holds a letter and a digit.
3. **What it fails on.** Anything else is an error and returns no receipt, no disclosure and no partial
   result:
   - a span outside its text, off a character boundary, empty or reversed;
   - spans that overlap, repeat or are out of order;
   - a report for a part that does not exist, or for another version of the content (its `source` names
     another commitment);
   - a report in a format this version does not know: another `version`, a key it does not know, a
     repeated key, a finding positioned by line, field, path or column (whatever their values, even
     beside a span), or anything that is not a JSON object;
   - `"truncated":true`: erk left findings out (erk#106 adds this key after `count`). A truncated report
     never discloses anything, so it fails the whole list; `"truncated":false` is the same as no key;
   - a `count` that is not the number of findings, more than 100,000 findings in a report (refused
     while reading, before they are kept), malformed JSON, a blank line;
   - two reports for one view of one part, or a part without both reports (nothing says erk scanned it);
   - no report for the path, or two;
   - **a secret in the path**: a finding in the path view, or a repeat of a found value in it. The path is in
     the signed receipt, so nothing can hide it and the receipt must not be shown;
   - a part that is not text: not UTF-8, or with a control character other than tab, line feed and
     carriage return. JSON and event streams have none, so the bytes are compressed or UTF-16 and erk
     could not have read them;
   - more than 10,000 distinct found values, as erk reported them, or more than 4,194,304 distinct
     16-byte pieces of them;
   - a capture whose salt and content do not recompute the receipt's commitments.
4. **What stays possible.** Said plainly, so nobody reads more into a redacted receipt:
   - A secret erk does not find is disclosed (erk is best effort: "a secret no detector knows passes
     through").
   - A found value shorter than **8 bytes**, or one of 8 to 15 bytes without both a letter and a digit,
     hides only its own part: it is not looked for in the other parts. Such a value is too common (`pass`,
     `required`, `12345678`) to tell a secret from other text, and a hide-everything rule would hide
     nearly every part. A short password repeated elsewhere is disclosed there.
   - A repeat is looked for as the same bytes, raw or decoded. A value changed in the other part (case,
     split by spaces, base64, a different encoding) is not a repeat, and neither is one clipped to fewer
     than 16 bytes.
   - A secret that is nowhere whole: clipped everywhere so that erk no longer knows it, or split over two
     parts, two strings of one part, or two streams of one answer.
   - JSON nested in strings deeper than 8 levels is not decoded further (the raw view still has it).
   - The receipt on disk holds the path as it was sent, without its query. The Messages API puts no
     secret there. `reseetz` never logs a part of a path that is not one of the API's own route words.

The list is checked in full before anything is returned. A verifier never has to guess what a missing
or odd report meant: there is none that is not an error.

## What erk reports

erk's report is JSON, version 1 (`docs/report.schema.json` in erk, at erk commit
`785c7119fcb1c3be6d3af241462400889a1dad10`, main; erk#106, open when this was written, adds `truncated`
and a reader for the same document). One report covers one scanned text:

```json
{"version":1,"source":"<label>","findings":[{"kind":"github-pat","placeholder":"[ERK:github-pat:1943149e]","start":30,"end":70}],"count":1}
```

reseetz uses only the whole-text shape: `start` and `end` are byte offsets in the text erk was given,
`end` one past the last byte. `kind`, `placeholder` and `label` are never used to decide anything and
never carried into a receipt. erk's other shapes (transcript `line` and `field`, diff and log `path`,
`line` and `column`) are refused: they do not say which bytes, and they would hide the text view's
string boundaries.

reseetz is erk's caller, so it chooses what erk scans and what `source` says.

- **`source`** is `reseetz-part-v2:<index>:<commitment>:<view>`: the part's position from 0 in decimal,
  no leading zeros, its 32-byte commitment as 64 lowercase hex digits, and `raw` or `text`. The commitment
  is in the receipt already, so the label reveals nothing, and a report made for other content has
  another commitment: that is how "for another version of the content" is caught. With erk's CLI,
  `source` is the file name given, so write the view to a file of that name and run
  `erk redact --json <name>`. For the path view it is `reseetz-path-v2:<hash>`, the SHA-256 of the path as
  64 lowercase hex digits.
- **erk scans `source` too**, and writes a placeholder over what it takes for a secret there. It leaves
  these labels as they are (the sample's 37, and 300 more with random hashes, on 2026-12-21 with the
  erk of the sample). A label it did change would be an error here, not a disclosure.
- **The redaction list** is two reports per part, every part, and one for the path, in any order, as JSON
  Lines: one report on each line,
  which is what concatenating erk's `--json` outputs gives. At most 16 MiB **for the whole list** (erk's
  16 MiB is for one report; here it is the list). A capture with no parts, or with empty ones, needs its
  reports like any other.

A view with nothing found still needs its report (`"findings":[],"count":0`): that report is the only
statement that erk scanned it.

## Spans

- **Unit: bytes**, counted from 0 over the text erk was given: the raw view's bytes are the part's
  content; the text view's are the UTF-8 bytes of `text_view(content)`. Not characters, not UTF-16
  units, not offsets into the output erk wrote. (The sample's part 2 has `é` twice before the secret: the
  span starts at byte 36, character 34.) A span in the text view is not an offset into the content.
- A span is `start..end`: `start < end`, `end <=` the text's length.
- Spans are in ascending order, and each `start` is at or after the previous `end`. Touching spans are
  fine; overlapping, repeated or reversed ones are not. erk writes them in this order already.
- `start` and `end` are on character boundaries of the text as UTF-8.
- Offsets are read as 64-bit and converted to `usize` with a checked conversion (32-bit targets); the
  module is `#![deny(clippy::arithmetic_side_effects)]`. A report is read key by key from a JSON object:
  an array is never read as one, and the number of findings is limited while reading.

## What reseetz does with them

A part that is hidden has its salt and content left out of the redacted receipt, and its commitment,
which the signature already covers, stands in for it. A part that is not hidden is disclosed: its salt and
content go with the receipt. `apply` returns one slot per part, in order, `Hidden { index, kind }` or
`Disclosed { index, kind, salt, content }`. The receipt itself is not touched, so its signature verifies
unchanged; no field is added (`docs/receipt.md`, "How disclosures are packaged").

Why the whole part and not just the spans: a commitment is a hash of the whole content
(`docs/receipt.md`). Without the removed bytes, nobody can recompute it, so a part with a hole in it
cannot be checked against its commitment, and a verifier that accepted it would be taking the
redactor's word. Proving a part with a hole needs a new commitment (one over pieces of the part), which
is a new receipt version, not a field. That is the cost of this version: a secret in a long message hides
the message. Because a hidden part's result does not depend on where in it the secret was, a span
in the text view (which is not an offset into the content) needs no mapping back. The spans are still
checked against their text, so a list that does not describe the part is an error rather than a guess,
and they are not carried into the output: where a span is and how long it is would tell a reader the
length of the secret.

Before any report is read, the capture must be the signed one: every part's salt and content recompute
its commitment, or the whole call is `OpeningMismatch`.

## What a verifier can prove about a redacted receipt

`Redacted::verify` (and any verifier that follows this page) does this after it has checked the
signature:

1. There is one slot per part of the receipt, in order, of the receipt's kind.
2. Each disclosed part recomputes its commitment from kind, index, salt and content.

Then it can say, and nothing more:

- **Something was removed, and where**: the hidden parts, by position and kind. It cannot tell *why*
  a part is hidden (a finding, a repeat, or the holder's choice) and does not see how much was removed.
- **The rest is unchanged**: every disclosed part is byte for byte what was committed at capture, in its
  place, and the hidden parts are still bound by their signed commitments (they cannot be swapped or
  forged: `docs/verification.md`, claim 1).
- **That it is the same capture**: the receipt's signature and chain are as before.

It cannot prove that what was hidden was a secret, that erk found every secret, that a disclosed part
holds no short repeat of a found value (rule 4), or what is in a hidden part. The verifier does not see
erk's reports: the rules above are the redactor's, and a verifier trusts them as much as it trusts the
redactor to have run them.

## Version of this contract

This page is version 2 of the contract. Version 1 (`reseetz-part:` labels) had a text view that left out
clipped strings and did not scan the path, so a list made for it is refused. A change to any rule above (a second report version, span units, a
new position shape, a new view, span-level hiding) is a new version and a new `source` form, never a
reading of the old one that is more generous; a reader that does not know it refuses it.

## The sample

`crates/reseetz-receipt/tests/erk/redactions.jsonl` is the output of erk's CLI (`erk redact --json`, built
from erk main at `d76800a7c9cf179cdfbf942044a4225d982e471e`) on both views of the 18 parts of the capture
in `redact.rs`'s tests, and on its path. It covers the escapes of rule 1 (a token after `\n`, after `\t`, after
`\"`; a quoted env password; a yaml password; a token that starts with a `\u` escape and one with it in the
middle), a password repeated raw and escaped in two parts erk finds nothing in, a yaml password in JSON
inside a string that is clipped at its end, its start or both or follows a stray quote, and a token
split over two events. It is committed, not generated, because erk is not a dependency: both are
FSL-1.1-ALv2, which `deny.toml` does not allow, and a license exception is the owner's call. The secrets
in it are made up. When erk's report changes, make the sample again with that erk and record its commit
here:

```bash
RESEETZ_ERK=/path/to/erk cargo nextest run -p reseetz-receipt --run-ignored only -E 'test(regenerate_the_sample)'
```

`crates/reseetz-server/tests/redaction.rs` sends generated exchanges through the proxy with a made-up secret
in each place an exchange has, and searches the log, the `Debug` output, the receipt and the redacted
receipt for a piece of it. It uses a stand-in for erk; with `RESEETZ_ERK` set it uses that erk.
