# Check receipts

A check receipt is the signed result of one check that ran on a developer's own machine. A CI service
reuses it instead of running the check again: mek, for a pull request whose `trust` setting is `local`
(tinkworks/mek#46). The library is `reseetz_receipt::check`; where it and this page differ, the page wins.

A check receipt proves one thing: **the holder of this key says this check had this outcome on these
inputs**. It does not prove the check ran, or ran honestly. A key holder can sign without running anything.
So a verifier counts only keys it was given, and the service checks again where it matters: mek runs
everything on main after a merge, and a local answer that disagrees with main's is taken back.

## Why it is not a receipt version

[Exchange receipts](receipt.md) record what a model provider said. A check receipt records something else, so
it is its own document with its own signing domain, `"reseetz-check" 0x00`. A signature over one can never be
read as the other, whatever the bytes of the body. It shares everything else: the restricted CBOR profile, the
Ed25519 user key (`reseetz key new`), and the order of work of a verifier.

## Structure

```text
CheckReceipt (map)
  1  version      uint            1
  2  body         bytes           the encoded CheckBody, as it is signed
  3  signer       bytes[32]       Ed25519 public key
  4  signature    bytes[64]       Ed25519 signature

CheckBody (map)
  1  repository   text            "owner/name", lowercase
  2  subject      bytes[32]       the service's digest of the check's inputs
  3  check        text            the check's name, for people
  4  outcome      uint            1 passed, 2 failed
  5  started_ns   uint            nanoseconds since the Unix epoch, by the signer's clock
  6  elapsed_ns   uint            how long it ran
  7  log          bytes[32]       SHA-256 of the check's log
```

Every map has exactly these keys. The signature covers
`"reseetz-check" 0x00 || cbor(version) || body`, where `body` is the byte string of key 2.

## Fields

- **`subject`** is what makes a receipt reusable. It is the digest the service keys its answers by, computed
  the same way by the program that ran the check and by the service. For mek it is a job's `Inputs`: the files
  the job can see, its function and arguments, mek's version (which fixes its tools'), Rust's, and the kind of
  machine. The receipt says nothing about how it is computed; the service checks that it matches its own.
- **`repository`** is `owner/name`, each side one or more of `a-z 0-9 . _ -`, at most 200 bytes. GitHub's names
  ignore case, so a writer lowercases and a reader refuses anything else. The rule is about bytes, not about
  which names GitHub hands out: the service compares it with the repository it is answering for. It keeps a receipt for one
  repository from answering for another with the same files.
- **`check`** is 1 to 64 printable ASCII bytes without a space. It is shown, never decided on.
- **`outcome`** is 1 or 2. A failure is worth signing too: it tells the service the answer without a machine.
- **`started_ns`, `elapsed_ns`** are the signer's own clock and are shown, never trusted.
- **`log`** lets a log sent later be matched to this receipt.

## A verifier

Rejections, in order, each with its own error: input over 1,024 bytes; anything outside the CBOR profile
([receipt.md](receipt.md#the-profile)); an envelope without exactly keys 1 to 4; a version other than 1; a
body that is not a byte string; a signer or signature of the wrong length; a signature that doesn't verify; then, only after the signature, a body
without exactly keys 1 to 7, a field of the wrong type or length, or a repository, check name or outcome out of
range. A writer refuses the same bodies before it signs anything.

It is fuzzed (`check_parse`, [fuzzing.md](fuzzing.md)) and has property tests: every valid body round-trips
byte for byte, every invalid one is refused by the writer and the reader alike, and no input panics.

## Pre-push attestations

`reseetz-attest` ([attest.md](attest.md)) signs one statement for a whole commit: these checks passed on this
tree. GitHub Actions can verify it, but it can't stand in for a single job of a CI service that keys answers by
each job's own inputs. A check receipt is that per-job answer. Both stay until mek's path replaces the `attest`
job; which keys each trusts is the same question (#104).

## Not yet

- Which keys a service trusts (one per person, or per agent too: #104) and how a key is revoked (#52).
- Signing from the command line: mek's `mek check` signs as it runs each job.
