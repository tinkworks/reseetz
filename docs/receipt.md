# Receipt format (versions 1, 2 and 3)

A receipt is the signed record of one exchange the proxy handled. Three programs must agree on its
bytes: the proxy that writes it, the CLI that verifies it offline, and mek's server that verifies it
again. This page is the contract. The library that builds and parses receipts (#7) implements it;
where code and this page differ, the page wins and the code has a bug.

A receipt proves two things and nothing else: **these bytes were captured and signed by the holder of
this key**, and **nothing signed was changed since**. It does not prove the provider said it. That
needs the provider proof (item 3 of "Next" in AGENTS.md, "Provider proofs"), which arrives in a later version
(see [What v1 does not do](#what-v1-does-not-do)).

Key words: MUST, MUST NOT and MAY are used as in RFC 2119.

## Choice of encoding

The requirement is **exactly one byte string for a given receipt**: the signature covers bytes, the
commitments hash bytes, and a verifier in another language has to arrive at the same bytes.

| Option | For | Against |
| --- | --- | --- |
| Deterministic CBOR, RFC 8949 section 4.2 | A standard with decoders in every language. Byte strings are native, so hashes and keys cost no base64 (33% larger). Integers have one shortest form; lengths are explicit, so a parser never scans for a delimiter. Small. | General decoders accept non-canonical input (long integers, indefinite lengths, unsorted maps) and don't say so. A verifier has to check canonical form itself. |
| Canonical JSON, RFC 8785 (JCS) | Readable. Every language parses it. | Canonical form depends on ECMAScript number formatting and on sorting keys by UTF-16 code units, which are easy to get wrong in a second language. No byte strings: keys, hashes and salts are base64, and a signed JSON blob inside JSON needs escaping or a second parse. Parsers disagree on duplicate keys, big numbers and lone surrogates. |
| Hand-rolled length-prefixed binary | Smallest. No dependency. Trivial to make unique. | Every program writes its own parser from this page, with nothing to test against. No tools to inspect a file. Every later field needs a convention we invent. |

**Chosen: CBOR in a restricted profile (below), checked strictly.** It is the only one of the three
that gives a standard, inspectable format with byte strings and a single shortest-form rule, and
the profile removes the usual CBOR traps by forbidding everything the format doesn't use: floats,
tags, indefinite lengths, negative integers, text keys. A conforming verifier is a ~150-line parser
(the test that reads the examples, `crates/reseetz-server/tests/receipt_examples.rs`, is one). The
library MUST NOT hand a receipt to a general CBOR decoder and trust the result; it parses the
profile directly and fails on anything outside it.

Sources: RFC 8949 section 4.2 (core deterministic encoding), RFC 8785 (JSON canonicalization), RFC 8032
(Ed25519), FIPS 180-4 (SHA-256).

### The profile

A receipt is **one CBOR data item with nothing after it**. Only these are allowed:

- unsigned integers (major type 0) in `0..=2^64-1`;
- byte strings (type 2) and text strings (type 3, valid UTF-8), definite length;
- arrays (type 4), definite length;
- maps (type 5), definite length, **keys unsigned integers**, in ascending order, none repeated.

Every integer and every length is in its **shortest form** (`0..=23` in the initial byte; then 1, 2, 4
and 8 bytes). **Nesting is at most 4 containers**: count the arrays and maps on the path from
the item down to its innermost value, the item itself included. A chain of 4 is allowed and a chain of
5 is a rejection. Integers and strings are not containers, and an empty array or map is one. The
envelope is decoded as one item and the body, a byte string inside it, as a second one, each counted
from its own start (the envelope is 1 container deep, the body 3: body, capture or parts, part).
Anything else is a rejection: negative integers, tags,
floats, `true`/`false`/`null`/`undefined`, indefinite lengths, a non-integer key, a repeated or
unordered key, a non-shortest integer or length, bytes after the item. Ascending integer keys is the
bytewise order of RFC 8949 section 4.2.1 for this key type, so the profile is a subset of core
deterministic encoding: a deterministic encoder writes it unchanged.

Maps are used for records, with small integer keys, so each field has one place and no name text is
repeated in every receipt. Keys are never reused: a field that changes meaning gets a new key.

## Structure

```text
Receipt (map)
  1  version      uint            1 in v1, 2 in v2, 3 in v3
  2  body         bytes           the encoded Body (below), as it is signed
  3  signer       bytes[32]       Ed25519 public key
  4  signature    bytes[64]       Ed25519 signature

Body (map)
  1  capture      map             Capture
  2  split        uint            how the capture is divided into parts; 0 in v1 and v2, 1 in v3
  3  parts        array of Part   in order
  4  seq          uint            v2/v3 only: per-signer sequence number (see Version 2)
  5  prev         bytes[32]       v2/v3 only: SHA-256 of the previous receipt
  6  refused      uint            v2/v3 only: capture-store refusals since the previous receipt

Capture (map)
  1  method       text            "POST"
  2  path         text            "/v1/messages"
  3  status       uint            200
  4  started_ns   uint            nanoseconds since the Unix epoch
  5  elapsed_ns   uint            nanoseconds from request arrival to the end of the response
  6  flags        uint            bit 0: truncated

Part (map)
  1  kind         uint            what the part is
  2  commitment   bytes[32]      SHA-256 commitment to the part's content
```

The body is a byte string inside the receipt, not a nested map, so the signed bytes are the very bytes
in the file: a verifier checks the signature before it decodes the body, and nothing is re-encoded
and compared.

Every map has exactly the keys listed, no more and no fewer. There are no optional fields in v1. A
change that adds, removes or reinterprets a field is a new version. Version 2 and 3 bodies have
exactly keys 1 to 6, where a v1 body has exactly 1 to 3: the version byte selects the shape and the
allowed `split` (see [Version 2](#version-2-chained-receipts) and
[Version 3](#version-3-the-messages-cut)).

## Fields

### `version` (receipt key 1)

An unsigned integer; `1` in v1 and `2` in v2. It is the first field written, so a reader can tell a
version it doesn't know before it reads anything else. A verifier MUST reject any value it does not
implement, including `0` and every higher number: it never reads a newer receipt "as far as it
understands". The version is signed (it is part of the signed message below), so it can't be
changed to make an old verifier read a new receipt as an old one.

### `body` (receipt key 2)

A byte string holding the canonical encoding of the Body map. Maximum size: the receipt limit below.

### `signer` (receipt key 3)

The 32-byte Ed25519 public key of the user key (RFC 8032), the one `reseetz key new` makes (#3). The
receipt carries it so a verifier can check the signature; whether this key is *trusted* is the
verifier's policy (a key it was given, or the public key a user shared with mek). A valid signature
by an unknown key proves only that someone with that key signed it. The signature is verified
before any trust decision, and a receipt that fails it is never reported as "signed by" anyone.

Rotation (#3) needs nothing in the format: each receipt names the key that signed it, and a verifier
that trusts a user's old and new keys accepts both.

### `signature` (receipt key 4)

A 64-byte Ed25519 signature (RFC 8032, pure Ed25519, not Ed25519ph) over this **message**:

```text
"reseetz-receipt" 0x00  ||  cbor(version)  ||  body
```

where `cbor(version)` is the one byte `01` in v1 (`02` in v2) and `body` is the bytes of key 2. The text prefix
separates this key's receipt signatures from anything else it might sign (an attestation, a
token). Because the message includes the version, a signature made for version 1 never verifies as
another version. Ed25519 is deterministic, so a receipt has one valid signature per key and body, and
the examples in this repository can be rebuilt byte for byte.

What is signed is the body only: method, path, status, times, flags, and the commitment to every
part. The envelope fields (version, signer) are bound through the message and the key check. Nothing
else is in a receipt: **no header, no API key, no query string, no content**. That follows
`capture.rs`, which keeps no header and drops the query so that no credential can reach a receipt.

### `body.capture.method` (1)

Text, 1 to 16 bytes, ASCII upper-case letters only (`GET`, `POST`).

### `body.capture.path` (2)

Text, 1 to 2048 bytes, starting with `/`, printable ASCII (`0x21..=0x7e`) with no `?` and no `#`. It is the
request path as the proxy saw it, already percent-encoded, with its query removed (`capture.rs`).

### `body.capture.status` (3)

The upstream response status, `100..=599`.

### `body.capture.started_ns` (4)

When the request arrived, nanoseconds since the Unix epoch, read from the proxy's injected clock
(`Capture::started`). This is the only time a receipt carries; a verifier uses no other
and never its own clock to judge the receipt. Whether the time is plausible is policy, and the time
is the signer's claim until the provider proof binds it.

### `body.capture.elapsed_ns` (5)

Nanoseconds from the request's arrival to the end of the response body, on the clock's monotonic
time (`Capture::elapsed`).

### `body.capture.flags` (6)

A bit set. Bit 0 (`1`) is `truncated`: the capture holds less than the full exchange (a body past
`MAX_BODY_BYTES`, a hang-up, a body error). All other bits MUST be zero. A verifier reports a truncated receipt as
truncated; it is valid, because it is true that this was captured, but a reader must not take it
for the whole exchange.

### `body.split` (2)

How the capture is cut into parts, which decides the kind of every part.

| Value | Meaning | Parts |
| --- | --- | --- |
| `0` | whole bodies | exactly two: kind 1 then kind 2 |
| `1` | the Messages cut (v3 only) | one or more parts of kinds 3 to 7, in the order of [Version 3](#version-3-the-messages-cut) |
| others | reserved | rejected |

`split` 1 is rejected in v1 and v2, and any other value is rejected in every version: not "unknown,
skipped". Version 3 requires `split` 1 (a v3 body with `split` 0 is a version/shape mismatch), and
its rules are below.

### `body.parts` (3)

An array of at most 4096 Part maps, in capture order. In split 0 it is exactly two; split 1 has at
least one and follows the kind rules of Version 3.

### `part.kind` (1)

What the part's content is.

| Kind | Content | Used by |
| --- | --- | --- |
| 1 | the request body, whole | split 0 |
| 2 | the response body, whole | split 0 |
| 3 | system prompt | split 1 (v3) |
| 4 | message | split 1 (v3) |
| 5 | tool call | split 1 (v3) |
| 6 | tool result | split 1 (v3) |
| 7 | response block | split 1 (v3) |

Kinds `3` to `7` are rejected in split 0 (v1 and v2); in split 1 they must obey the kind rules of
[Version 3](#version-3-the-messages-cut). A kind outside `1..=7` is always a rejection.

### `part.commitment` (2)

32 bytes, the commitment to the part's content:

```text
commitment = SHA-256( "reseetz-part-v1" 0x00 || cbor([kind, index, salt, content]) )
```

- `kind`: the part's kind, as above. It is in the hash so that a part can't be shown as another
  kind (a tool result passed off as a system prompt).
- `index`: the part's position in `parts`, from 0. It is in the hash so that parts can't be reordered
  or moved to another receipt position.
- `salt`: 32 bytes from a cryptographically secure random generator, **one fresh salt per part**.
  A part that is hidden can't be guessed from its commitment, even when its content is short or
  predictable ("yes", an empty body), and two commitments can't be compared for equal content.
- `content`: the part's bytes, exactly as captured.

The array is encoded in the profile (an array of an unsigned integer, an unsigned integer and two byte
strings), so the hashed bytes are unique. The salt and the content are **not** in the receipt. The proxy
keeps them next to it, and only whoever holds the content and the salt can show that a part matches its
commitment.

## Version 2: chained receipts

Version 1 receipts stand alone: nothing in one shows whether another receipt was dropped. Version 2
chains each receipt to its signer's previous receipt, so a verifier given a run of receipts can
report a missing, repeated or reordered receipt, and each gap the writer itself recorded. The v2
body is the v1 body plus exactly keys 4, 5 and 6; everything else is identical to v1 (split is
still exactly 0, parts are still exactly kinds 1 then 2, the signed message framing is unchanged
apart from the version byte, and the size limits and nesting are the same):

| Key | Field | Type | Meaning |
| --- | --- | --- | --- |
| 4 | `seq` | uint | per-signer sequence number: `0` for the first receipt a signer ever writes, then `+1` per receipt |
| 5 | `prev` | bytes[32] | SHA-256 of the previous receipt's canonical encoding (the whole envelope, as written to its file); 32 zero bytes at genesis (`seq` 0) |
| 6 | `refused` | uint | capture-store refusals between the previous receipt and this one, by snapshot semantics (below) |

Parsing dispatches on the version: version 1 requires a body of exactly keys 1 to 3 and carries
no chain fields; version 2 requires exactly keys 1 to 6 with `prev` 32 bytes (`seq` and `refused`
are any `u64` at parse; whether they are continuous is a chain-level check, not a body-level one).
Any other version is rejected as in v1. A v2 verifier keeps implementing v1, so receipts already
issued stay checkable; a v1 verifier rejects v2 at rule 4, before reading anything else.

### Refused, by snapshot semantics

`refused` is not counted at the receipt that caused it. The writer samples the capture store's
monotonic refused total (across all takes) **before** signing a capture — before that capture's own
push to the store — and records `sample − sample taken for the previous receipt`. A refusal caused
by this capture's own push therefore lands in the **next** receipt's field. For a signer's first
receipt, `refused = sample − 0`: the refusals since this store/process began. A restarted signer
cannot know a dead process's refusals, so across a restart the field counts only refusals since
the new process began; its `prev` is seeded from the highest-sequence receipt file in the directory
that verifies (below), or the genesis zeros when there is none, and its sequence continues past
every receipt or salts file in the directory, so no name is reused. Dropping a receipt file still
shows (a missing `seq` and a broken `prev` link), but store refusals that fell across a restart
before the new process's first receipt are recorded only from the new process's own sample.

### Restart after a crash

The writer makes each receipt durable before it counts as written: the salts file and the receipt
file are each fsynced before they are hard-linked to their names, and the directory is fsynced once
after both links (`F_FULLFSYNC` on macOS; on Windows there is no directory fsync, so a crash there
can still lose the newest name). A crash before that returns can still leave the newest receipt
empty, cut short or missing, and so can any file damaged later.

If the directory fsync fails, the write fails: both files are removed and the directory is fsynced
again, so a crash right after cannot bring them back. If that second fsync fails too, a crash can
still bring the receipt back. When a later receipt was written before the crash, both link to the same
predecessor, and the chain check reports a broken `prev` link at the later one: it shows, it is not hidden.

A restarted writer therefore does not trust the highest-numbered file. It walks the receipts from
the highest sequence down and links to the first that verifies: it parses (format and signature),
is chained, and carries the `seq` its file name says. Each receipt above it is **skipped**: logged
with its `seq` (never its bytes), left on disk exactly as it is, and its number never reused. What
skipping means for the chain:

- The receipt that was lost is not replaced or repaired. The next receipt has the next unused
  `seq` and links to the last one that verifies, so a verifier given the receipts that verify sees
  one `missing seq` problem at the lost number and every `prev` link around it holding. The run is
  not valid: a receipt is gone, and the chain says which, rather than hiding it.
- Nothing is chained to bytes nobody signed. Before this rule a torn last receipt was hashed as
  `prev`, so the next receipt linked to garbage and the chain could not be checked across it.
- Skipping cannot hide a receipt that verifies: only receipts above the newest one that verifies
  are skipped, and a verifier sees the gap. A writer that deliberately deleted a receipt would be
  seen the same way ([threat-model.md](threat-model.md#a-user-who-drops-inconvenient-exchanges)).

### Checking a chain

Chain verification takes receipts **in the caller's order** and never sorts them. A run is valid
iff all of these hold:

- every receipt has the same signer;
- every receipt is version 2 (a v1 receipt in a run is a problem, reported as unchained);
- `seq` increases by exactly 1 at each step;
- each `prev` equals SHA-256 of the previous receipt-in-slice's canonical encoding; and
- if the first receipt has `seq` 0, its `prev` is the 32 genesis zero bytes.

A run starting at `seq > 0` is a **window**: its first `prev` cannot be checked against a receipt
that was not given, and that alone is not a problem. (A verifier that wants the whole history
asks for the run from genesis; a window proves continuity only inside itself.)

The verifier reports, it does not just answer yes or no. Problems name what is wrong: a missing
`seq` (the expected and found numbers), a repeated `seq`, an out-of-order `seq`, a broken `prev`
link (with the `seq` whose link is broken), mixed signers, and unchained (v1) entries. Linkage,
sequence and signer problems invalidate the run. Separately, each receipt with `refused > 0` is
reported as a recorded gap after the previous `seq` (for a run's first receipt, after `seq − 1`,
or before genesis at `seq` 0), with a total across the run. Recorded gaps are reported, not
invalidating: they are the writer's own honest account of exchanges the store refused, and a run
carrying them is still a chain. The library's `verify_chain` returns this report; `reseetz
verify --chain <dir>` reads a directory's `*.receipt` files in file-name order and prints it. A file
that does not verify is reported with its `seq` and left out of the run, and the command fails.

Chaining shows a dropped receipt **inside** a chain a verifier is given. It does not stop a user
starting a new chain, signing with a second key, or bypassing reseetz altogether (see
[docs/threat-model.md](threat-model.md)).

## Version 3: the Messages cut

Version 3 is version 2 with `split` 1: the body carries the same keys 1 to 6 (including the chain
fields `seq`, `prev` and `refused`, so v2 and v3 receipts chain together) and the parts are the
semantic pieces of a Messages exchange — system prompt, messages, tool calls, tool results and
response blocks — each with its own salted commitment. A part can therefore be hidden without
breaking the signature.

### A part's content

The cut is defined over the **parsed JSON values** of the captured bodies, never over the captured
bytes. A part's content is the compact JSON serialization of its value: object keys in ascending
byte order, no whitespace, arrays in order, strings minimally escaped, numbers as serde_json
writes the parsed i64/u64/f64. (Capture whitespace and key order are therefore not preserved; a
holder of the bodies recomputes the same parts by parsing and cutting. A second-language
reimplementation of this serialization is future work, not yet specified here.) The content is
hashed into `part.commitment` exactly as in v1.

### The cut

The writer cuts a capture only when it can do so exactly; otherwise it writes a v2 whole-body
receipt (the fallback, below). The cut returns nothing for a capture that is `truncated`, or whose
bodies do not match these rules. Parts are in this order:

**Request** (must parse as a JSON object with `messages` as an array):

- If `system` is present (any JSON value): one part, kind 3, content is that whole value.
- For each element of `messages` (must be an object):
  - if its `content` is an array: one part per element, in order. An element that is an object
    with `"type":"tool_result"` is kind 6; with `"type":"tool_use"` is kind 5; anything else is
    kind 4. An empty array adds no parts;
  - otherwise (a string or any other value, or no `content`): one part, kind 4, content is the
    whole message object.

**Response**, appended after the request parts, one part per content block, kind 7:

- If the body parses as JSON: it must be an object with `content` as an array, and each element is
  one part. A body that parses as JSON without a `content` array (an error shape) does not cut
  and SSE is not tried.
- Otherwise the body is SSE, parsed as events (`event:` and `data:` lines; multi-line data joined
  with `\n`; a blank line ends an event; comment lines and `ping` are ignored). Blocks are
  assembled strictly, and anything unexpected means no cut:
  - `content_block_start` with `index` and an object `content_block`: starts a block; indices must
    increase strictly, each used once;
  - `content_block_delta` with a started, unstopped `index` and a `delta` object:
    `text_delta` appends `text` to the block's `text` (a missing field starts as `""`; a non-string
    fails), `thinking_delta` appends `thinking`, `signature_delta` appends `signature`, and
    `input_json_delta` appends `partial_json` to the block's tool-input accumulator. Any other
    delta type or a missing/non-string field does not cut;
  - `content_block_stop` with a started, unstopped `index`: marks the block stopped; if its input
    accumulator is non-empty it must parse as JSON and becomes the block's `input` value;
  - `message_start`, `message_delta`, `message_stop` and `ping` are ignored (their data, when
    present, must still parse as JSON); any other event type does not cut;
  - a block still open at the end of the body does not cut.

The cut yields at least one part and at most 4096; a capture with no parts (no system, no
messages, no response blocks) does not cut.

### Fallback and parsing

The signer writes a v3 receipt when the cut succeeds and a v2 whole-body receipt otherwise
(truncated, unparsable, or any shape the rules above do not state), in the same chain. Neither is
clamped or guessed.

In a v3 receipt, `split` is exactly 1, there is at least one part, every kind is in `3..=7`,
kind 3 (system prompt) appears at most once and only at index 0, and kind 7 (response block) parts
form a suffix (no non-7 part after the first 7). Any other shape is a rejection (rule 7). A v3
body with `split` 0, or a v1/v2 body with `split` 1, is rejected as a version/shape mismatch.
Chain verification ([Checking a chain](#checking-a-chain)) treats v2 and v3 receipts alike.

## The notary's identity

The provider proof (see [What v1 does not do](#what-v1-does-not-do)) is made with a **notary**, a party
that takes part in the TLS session and signs commitments to it. The receipt names it, so a verifier can
decide whether it trusts that notary, and the name is inside the signed body: a proof can't be stripped
of its notary or reattributed to another.

**Decision (#15): verifier-chosen trust.** A verifier accepts a proof only from a notary on its own
allowlist, matched by the identity below. A notary the user runs is allowed but untrusted by default: a
notary the user controls proves nothing to a third-party reviewer. The recommended notary is mek's
server (which already verifies receipts, #25), deployed beside grotz; a reseetz-run service is the
compatible open-source option.

**The field.** In the version that adds the provider proof, the body has key 7, `notary`, a map with
exactly:

| Key | Field | Type | Meaning |
| --- | --- | --- | --- |
| 1 | `host` | text | the notary's host name, lowercase DNS form |
| 2 | `key` | bytes[32] | the notary's Ed25519 public key |

`host` is 1 to 253 bytes: lowercase ASCII letters, digits, `.` and `-`, in labels of 1 to 63 that never
start or end with `-` and are never empty. A writer refuses anything else (an uppercase host gets no
receipt; it is never lowercased), and a verifier rejects it. The encoding is exactly this profile map,
shortest form, with nothing after it. It is `reseetz_receipt::NotaryIdentity` (`encode`, `parse`,
`validate`), tested there for round trip, range, structure and arbitrary-input safety.

The version's other proof fields (the provider's server name, the TLS roots, the proven bytes and the
attested time) are #51's design; this page defines only the notary's identity, so no writer issues that
version yet. The MPC-TLS honesty assumption stays: a proof is only as strong as the notary's honesty,
and the allowlist is policy, not proof.

## Captures the format cannot encode

The proxy forwards and captures any request the `http` crate accepts, and the format is narrower
than that. The rule is the capture store's (`capture.rs`, `CaptureStore`): **a gap, never a forged
receipt**. A capture with any field below outside its range gets **no receipt**. The writer does
not clamp, truncate, re-case, percent-encode or otherwise normalize it: a receipt proves what was
captured, and a rewritten method or path would prove something that never happened (`post` and
`POST` are different methods, RFC 9110 section 9.1). The exchange itself is unaffected: it was
forwarded and answered before the writer ran, and a refusal never changes a byte the agent or the
provider sees.

| Field | The proxy can hold | Format allows | The writer, on a capture outside the range |
| --- | --- | --- | --- |
| method | any token: lower case (`post`), digits, `-` and other tokens (`M-SEARCH`), any length | 1 to 16 upper-case ASCII letters | no receipt, reason `method` |
| path | `*` (`OPTIONS *`), the empty path of `CONNECT`, bytes outside `0x21..=0x7e`, more than 2048 bytes | `/` first, then `0x21..=0x7e` without `?` or `#`, 1 to 2048 bytes | no receipt, reason `path` |
| status | `100..=999`, and `0` (`NO_RESPONSE`: a cut request no response came for) | `100..=599` | no receipt, reason `status` |
| `started_ns`, `elapsed_ns` | a `Duration`, which holds more than 64 bits of nanoseconds | `0..=2^64-1` | no receipt, reason `time` |

Rules for the writer:

1. It checks the whole capture before it signs anything, with the same predicates the verifier
   applies (rule 7), so it can't issue a receipt its own verifier rejects.
2. It counts each refusal by reason and reports the count beside the capture store's refusals
   (`Taken::refused_after`), so the gap is visible to whoever reads the receipts. It records no path
   or header of the refused capture in the count or in a log line: the reason only.
3. It never retries with a changed value, and never issues a receipt for the other exchanges in
   place of the refused one.
4. A capture that is only large is not unencodable: a body past `MAX_BODY_BYTES` is kept truncated
   and the receipt carries `flags` bit 0.

A deployment whose agent legitimately speaks outside these ranges (a method such as `PATCH` is fine;
`M-SEARCH` is not) needs a new version, not a looser writer.

## Size limits

A verifier MUST reject a receipt that exceeds any of these. Most limits can only be known once the
bytes are read, so each is checked at the first point where it can be, and always before the
verifier allocates for or acts on what it limits:

| Limit | Value | Checked |
| --- | --- | --- |
| Receipt, in bytes | 262,144 (256 KiB) | before decoding: the input's length |
| Nesting | 4 containers (see [the profile](#the-profile)) | while decoding: on entering a container |
| Length of a string, array or map | the remaining input | while decoding: on reading its head, before any allocation. A length that claims more items or bytes than remain is a rejection, so the decoder never allocates more than the input it was given |
| Method | 16 bytes | after decoding the body, with the other field rules (rule 7) |
| Path | 2048 bytes | after decoding the body (rule 7) |
| Parts | 4096 (4096 parts take about 155 KB) | after decoding the body (rule 7); the body is already bounded by the receipt limit |
| Content of one part, when disclosed | 33,554,432 (32 MiB), the `MAX_BODY_BYTES` of `capture.rs` | on the disclosure, before it is hashed |

Order of work: the receipt limit, then the envelope decode (nesting, lengths), then the signature
(rule 5), then the body decode (the same checks again), then the field rules. A field rule is
therefore only ever applied to a body whose signature verified.

The four examples are 232, 236, 271 and 386 bytes. Size arithmetic on lengths read from a receipt uses checked
operations (`usize` is 32 bits on some targets).

## What a verifier must reject

A verifier returns **valid** only when every rule below holds, and otherwise says which rule failed.
It never returns a partial pass: a receipt it can't fully check is a failure, not a warning. It
reads nothing but the receipt (and, to check a disclosed part, that part): no network, no clock.

1. The input is larger than the receipt limit, empty, or truncated.
2. The encoding leaves the profile: a negative integer, tag, float, simple value, indefinite length,
   non-integer key, repeated or unordered key, non-shortest integer or length, text that is not
   UTF-8, nesting past 4 containers, or any byte after the item.
3. The receipt is not a map with exactly keys 1, 2, 3 and 4, of the types above; the signer is not
   32 bytes or the signature not 64.
4. `version` is not a version the verifier implements (including 0).
5. The signature does not verify over the message. This is checked before the body is decoded.
6. The body is not exactly keys 1, 2 and 3 (v1) or 1 to 6 (v2 and v3), the capture exactly keys 1 to 6, or a part exactly keys 1 and 2,
   or any field has the wrong type. An unknown or missing field is a failure, signed or not: a field
   the verifier doesn't know is one it can't check.
7. A field is out of range: method, path, status, flags with a bit other than bit 0, a count over a
   limit (the writer applies the same predicates and issues no receipt for a capture outside them: [Captures the format cannot encode](#captures-the-format-cannot-encode)), a `split` its version does not define (only 0 in v1 and v2, only 1 in v3), a kind its split does not allow or in the wrong place (split 0: exactly kinds 1 then 2; split 1: kinds 3 to 7 under the Version 3 rules), or a
   commitment not 32 bytes.
8. A disclosed part (see below) does not hash to the commitment at its index, or names an index
   or kind the receipt does not have.
9. The caller asks for a **provider proof** (mek's server does) and the receipt has none. Neither a v1 nor
   a v2 receipt has one yet, so both fail that policy.

The verifier never panics on any input, and every parser of receipts has a fuzz target.

### Checking a disclosed part

A disclosure is a part's `index`, `salt` and `content`. The verifier recomputes the commitment for
the kind and index it finds in the receipt, and requires equality with the 32 bytes there. Parts that
are not disclosed stay hidden, and the signature still verifies: that is what lets the content be
redacted after capture and still be proven to have been committed to. A hidden part can't be forged,
because its commitment was signed with the rest of the body at capture time; a changed part can't
be passed off, because it would need a hash collision or the signer's key.

How disclosures are packaged and carried belongs to #16. The rules for redaction, and how erk's
report decides which parts are hidden, are in [erk.md](erk.md). Neither adds a field to the receipt.

## Plan for selective disclosure

The receipt is shaped so that selective disclosure reuses its parts. The Messages cut landed as
version 3 (`split` 1, above); version 2 is chaining. Redaction and the packaging of disclosures
belong to a later change and add no field to the receipt. Any further change to the split or part
kind rules is a new version ([Changing the format](#changing-the-format)). Every deployed verifier
that does not implement a later version rejects its receipts at rule 4 (unknown version), before it
reads anything else, and never reads one "as far as it understands". Nor can a later-version
receipt be passed off as an earlier one: the version is in the signed message, so rewriting it fails
the signature. What carries over unchanged is the signed message framing, the commitment function
and the per-part commitments. Consequences:

- A verifier that must read later-version receipts is upgraded before writers start to issue them.
  A writer issues the version its verifiers implement (v2 for chaining, v3 for the cut).
- A verifier for a later version SHOULD keep implementing the earlier ones, so receipts already
  issued stay checkable (as the v2/v3 verifier keeps v1).
- What selective disclosure needs is in place:
- **Commitments are per part.** The signature covers the list of commitments, never the content,
  and v3 splits the exchange into semantic parts (system prompt, messages, tool calls and results,
  response blocks) with their own salts and commitments.
- **The cut is deterministic over parsed values** and falls back to whole bodies for anything it
  cannot compute exactly, as specified in [Version 3](#version-3-the-messages-cut).
- **The commitment function is final.** Domain-separated, salted per part, bound to kind and
  index. A different function, or a tree instead of a list, is a new version, not a new
  field.
- **A list rather than a Merkle root.** A list costs 38 bytes a part, and a conversation of a few
  hundred parts stays under the limit with a flat verification loop and no proof paths to get wrong.
  If receipts ever need thousands of parts, a later version can sign a Merkle root of the same commitments
  and disclosures carry paths. Nothing in v1 prevents that.
- **Metadata is not hidden.** Method, path, status, times and flags are in the clear. The path is
  `/v1/messages` and the times are what a verifier needs to place the receipt. Redacting them is not
  needed by #16.

## Attaching a receipt to a change

A receipt is signed at capture, before any commit exists, so it cannot name the change it supports. The
binding is a second signed document, an **attachment**, that holds the repository, the commit's full object
id and the SHA-256 of each receipt it covers, and nothing of what a receipt says. A verifier given a commit
accepts a receipt for it only through an attachment for exactly that commit. A receipt moved to another
commit, repository or set of receipts fails. The format, the sidecar, what it proves and what it does not
are in [attachment.md](attachment.md).

## What v1 does not do

- **No provider proof.** v1 is the client's signature. A user can sign anything they like, so a v1
  receipt shows what the user's proxy recorded, not that the provider said it. The proof (zkTLS or
  a notary, item 3 of "Next" in AGENTS.md) is a body field added with a new version, inside the signed bytes so
  it can't be stripped, and a verifier that requires it rejects v1 (rule 9).
- **No key trust.** The format names the signer; policy decides whether to believe the name.
- **No revocation or expiry.** There is no clock in verification other than `started_ns`.
- **No confidentiality.** Content is not in the receipt, but the path, status and times are.

## Worked examples

Four receipts are stored as lowercase hex, one line each, in
[`receipt-examples/`](receipt-examples/):

| File | Bytes | What it shows |
| --- | --- | --- |
| `complete-exchange.hex` | 232 | `POST /v1/messages`, status 200, both bodies whole, `flags` 0 |
| `truncated-exchange.hex` | 236 | the same path with a response cut short: `flags` 1 (truncated) |
| `chained-exchange.hex` | 271 | the complete exchange as a v2 genesis receipt: `seq` 0, `prev` 32 zero bytes, `refused` 0 |
| `cut-exchange.hex` | 386 | a v3 genesis receipt with `split` 1: system prompt, message, tool call, tool result and response block parts |

All are signed with obviously fake keys (the seed is 32 bytes of `0x01` and `0x02`) and carry fixed
salts (`0x11…`, `0x22…`; `0x33…`, `0x44…`; the cut example uses `0x55…` to `0x99…`), so they can
be rebuilt exactly. Never use these seeds. The chained example reuses the complete exchange's
inputs (the seed-`0x01` key and its salts) and adds only the chain fields; the cut example's parts
are explicit `(kind, content)` pairs whose contents are the compact serializations listed in the
crate test. The inputs are in the tests, which are the working description of the format:
`crates/reseetz-server/tests/receipt_examples.rs` reads both v1 files, decodes them with a strict
decoder of the profile, verifies the signature and the structure, rebuilds each from its inputs and
requires the same bytes, checks a disclosed part against its commitment, and requires that flipping any one bit of any byte of the first example is rejected;
the receipt crate's `chained_genesis_golden_parses_and_rebuilds_byte_for_byte` and
`cut_exchange_golden_parses_and_rebuilds_byte_for_byte` parse their files and rebuild them byte for
byte from their inputs.

The first example, cut at the fields (hex; the body is a byte string, shown decoded beneath its head):

```text
a4                                    Receipt: map of 4
  01 01                               version = 1
  02 58 7c <124 bytes>                body, a byte string:
      a3                                Body: map of 3
        01 a6                           capture: map of 6
          01 64 504f5354                  method "POST"
          02 6c 2f76312f6d6573736167 6573 path "/v1/messages"
          03 18c8                         status 200
          04 1b 18b3d491c318b280          started_ns
          05 1a 4a817c80                  elapsed_ns = 1,250,000,000
          06 00                           flags 0
        02 00                           split 0
        03 82                           parts: array of 2
          a2 01 01 02 5820 f4b6db01…      kind 1 (request body), commitment
          a2 01 02 02 5820 333dc67a…      kind 2 (response body), commitment
  03 58 20 8a88e3dd…                  signer: 32-byte public key
  04 58 40 85d795cd…                  signature: 64 bytes
```

## Changing the format

A change to any byte of this page's rules is a new `version`. Adding a verifier rule is a
compatible change only when every v1 receipt a conforming writer can make still passes. A writer
makes exactly the bytes above: there is one encoding, so two writers given the same capture,
salts and key produce the same receipt.
