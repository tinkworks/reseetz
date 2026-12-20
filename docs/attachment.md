# Attaching receipts to a change

A [receipt](receipt.md) is signed when the exchange is captured. No commit exists yet, so it cannot say
which change it supports, and a receipt that is not tied to a change proves nothing about it (#24). An
**attachment** is the tie: a small signed document that says "these receipts support this commit". The
library is `reseetz_receipt::attach`; where it and this page differ, the page wins.

## Choice: a sidecar, not a header or a field

| Option | Verdict |
| --- | --- |
| A trailer or field in the commit message | Changing the message changes the commit's id, which the attachment must name. A receipt would have to exist before the commit and name the commit it is in. Impossible. It would also publish the receipt in history. |
| A field in the pull request description | Anyone who can edit the text can move it. Not signed, not bound to a commit. |
| A header on a request to mek | Lasts one request; nothing for a later check to find. |
| **A sidecar: the attachment kept next to the change, keyed by the commit's id** | Chosen. The commit stays as it is. The attachment is signed, so where it is stored needs no trust. |

Where the sidecar lives is the consumer's choice: a git note under `refs/notes/reseetz` (the note's object
is the commit id, the text is the attachment's bytes in lowercase hex), or a file in mek's store named by the
commit. The binding is the attachment's bytes, not the place.

## What is public and what is not

The attachment holds a repository name, a commit id and SHA-256 digests: nothing of a receipt's content, and
a digest of a signed receipt reveals nothing about it. **It may be published.** The receipts may not: a
receipt says what a model was sent and answered, and its path, status and times are in the clear. They stay
with their owner and travel to a verifier that is allowed to see them, never into a commit, a note, a log or
a comment on a public change. A verifier's errors never include receipt content.

## Structure

```text
Attachment (map)
  1  version      uint            1
  2  body         bytes           the encoded AttachBody, as it is signed
  3  signer       bytes[32]       Ed25519 public key
  4  signature    bytes[64]       Ed25519 signature

AttachBody (map)
  1  repository   text            "owner/name", lowercase (the rule of check receipts)
  2  commit       bytes           the commit's git object id: 20 bytes (SHA-1) or 32 (SHA-256)
  3  receipts     array of bytes[32]   SHA-256 of each receipt's canonical encoding,
                                   1 to 16 of them, strictly ascending
```

Every map has exactly these keys. The signature covers `"reseetz-attach" 0x00 || cbor(version) || body`. Its
own domain keeps it from being read as a receipt's or a check receipt's signature. It uses the restricted CBOR
profile of [receipt.md](receipt.md#the-profile) and the user key (`reseetz key new`).

## A verifier

`attach::verify(attachments, receipts, repository, commit, allowed_attachers)` takes the attachments found for
the change, the receipts offered, the repository and the **full commit id from the verifier's own copy of the
repository** (never read from the attachment), and the attacher keys the caller accepts. The list is the
caller's policy (#113, built apart from this format); an empty list accepts nobody, so a result can't be used
before a key has been checked. It fails, with its own error each time, when:

1. there is no attachment, or more than one (whatever they say: the answer is ambiguous). **Two attachments
   always fail**: anyone who can write to the place attachments are kept can block a commit by adding a
   second one, and two agents cannot both attach to the same commit (one attachment covers all the receipts
   of that commit, 1 to 16);
2. the attachment is over 1,024 bytes, outside the CBOR profile, of an unknown version, or its signature does
   not verify, or its key is one of the 14 encodings of a low-order point (such a key verifies a signature for
   any message, e.g. key `01 00..00` with R = `01 00..00` and S = 0, so it is refused for every signer of
   receipts, check receipts and attachments), then, only after the signature, its body is malformed (a repository that is not lowercase
   `owner/name`, a commit id not 20 or 32 bytes, digests empty, more than 16, repeated or unsorted);
3. it names another repository or another commit (compared byte for byte, so a prefix is another commit);
4. the number of receipts offered differs from the signed number, or one is over 262,144 bytes, or does not
   parse and verify as a [receipt](receipt.md#what-a-verifier-must-reject);
5. the receipts offered are not exactly the signed set: one missing, one extra, one repeated, one replaced;
6. the attacher's key is not in `allowed_attachers`.

It never panics on any input, reads no network and no clock, and bounds the work: at most 16 receipts of at
most 256 KiB each, after the count is checked. On success it returns the attacher's key and the parsed
receipts. It is fuzzed (`attach_verify`, [fuzzing.md](fuzzing.md)) and has a property test and a test for each case
above.

## Rebase, squash and amend make a new commit

The binding is to an exact commit id. A rebase, a squash merge, an amend or a cherry-pick produces a commit
with another id, and the attachment for the old id says nothing about it: `verify` fails with "another
commit". This is the point, not a limitation to work around: the new commit has other content or other
history, and nothing has said that the receipts support it. Whoever holds the receipts and judges them to
support the new commit signs a new attachment for its id. The old one stays true of the old commit.

For mek this means a squash-merged pull request needs a new attachment for the squash commit before its
receipts count there.

## What an attachment proves

**The holder of `signer` says these receipts support this commit, and nothing about the commit or the
receipts changed since they said it.** Each receipt keeps its own meaning: its signer signed those captured
bytes.

## What it does not prove

- **That the receipts have anything to do with the change.** The attacher chose them; the format cannot see
  what the commit contains or what the model was asked. It binds, it does not judge.
- **That the attacher is the receipts' signer, or is to be believed.** The attacher's key and each receipt's
  signer are both returned; which keys count is policy, not this format (#113, settled: the owner's key and
  one named key per agent; the allowlist is built apart from this).
- **That the provider said anything** (receipt.md, "What v1 does not do"), or when: no clock is used.
- **That no other receipts exist.** An attachment lists what it covers; it cannot show what was left out.
- **Revocation.** A signed attachment stays valid until the commit it names is gone.

## Not yet

- A command that signs and checks an attachment (`reseetz receipt attach`, `verify`) and mek's server using
  it: this change is the format and the library.
- Which keys count (#113).
