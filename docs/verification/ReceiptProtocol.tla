------------------------- MODULE ReceiptProtocol -----------------------------
(***************************************************************************)
(* The reseetz receipt protocol, versions 1 to 3 (docs/receipt.md): a signer  *)
(* captures an exchange and signs a receipt, receipts chain per signer, a     *)
(* part is disclosed by revealing its salt and content, and a verifier reads  *)
(* all of it. An attacker edits what is presented; the invariants say what    *)
(* an accepted receipt or chain can be. docs/verification.md lists what is    *)
(* proven here, what is tested elsewhere and what is assumed.                 *)
(*                                                                           *)
(* Cryptography is abstracted as deterministic injective tuples:             *)
(*   Commitment(kind, index, salt, content) ==                                *)
(*       <<"commit", kind, index, salt, content>>                             *)
(*   SigValue(key, version, body) == <<"sig", key, version, body>>            *)
(* The model checks the binding these give (a changed field changes the      *)
(* value); one-wayness of SHA-256 and unforgeability of Ed25519 are assumed: *)
(* the attacker may only reuse a signature that some signed receipt carries,  *)
(* never make one. SHA-256 is also assumed collision-free, so a chain link is *)
(* the identity of the receipt it hashes.                                     *)
(*                                                                           *)
(* The chain is built deterministically: signer k's n-th chained receipt has *)
(* version 2 (even n) or 3 (odd n), split 0 or 1, parts whose salts are        *)
(* Salt(k, n, i) (one fresh salt per part), seq n, prev = the previous link   *)
(* (genesis at 0) and refused = n (a recorded refusal gap at every seq > 0).  *)
(* How the writer samples the store's refused total is out of scope; the      *)
(* verifier's reporting of the signed refused field is checked.               *)
(*                                                                           *)
(* The receipt side and the chain side are checked in turn (mode): else the  *)
(* search would explore their cross product. A run of receipts is a list over *)
(* the chain's receipts plus one v1 receipt, so dropped, duplicated,          *)
(* reordered, withheld and windowed runs are all reachable.                   *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Signers,     \* the user keys (opaque public keys)
    MaxChained,  \* chained receipts each signer writes
    MaxRun       \* longest run presented for chain verification

ASSUME MaxChained \in Nat \ {0}
ASSUME MaxRun \in Nat \ {0}
ASSUME Signers # {}

------------------------------------------------------------------------------
(* Values                                                                     *)
------------------------------------------------------------------------------

VersionsAll == {0, 1, 2, 3, 4}
ImplementedVersions == {1, 2, 3}
MaxParts == 2

Genesis == <<"genesis">>
garbagePrev == <<"garbage-prev">>
garbageSig == <<"garbage-sig">>
bogusSalt == <<"bogus-salt">>
bogusContent == <<"bogus-content">>
noSalt == <<"no-salt">>
noContent == <<"no-content">>

\* The API key is text; it travels in the exchange's credential field only.
apiKey == "api-key"

\* A signer to sign the fixed extra receipts with (the set is non-empty).
SomeKey == CHOOSE k \in Signers : TRUE

\* One fresh salt per part: a function of the signer, the receipt's seq and
\* the part's index, so no two parts of the chain share one.
Salt(k, n, i) == <<"salt", k, n, i>>
Content(k, n, i) == <<"content", k, n, i>>

AllSalts == {Salt(k, n, i) : k \in Signers, n \in 0..(MaxChained - 1), i \in 1..(MaxParts + 1)} \cup {bogusSalt, noSalt}
AllContents == {Content(k, n, i) : k \in Signers, n \in 0..(MaxChained - 1), i \in 1..(MaxParts + 1)} \cup {bogusContent, noContent}

Commitment(kind, index, salt, content) == <<"commit", kind, index, salt, content>>
SigValue(key, version, body) == <<"sig", key, version, body>>

\* A commitment of the wrong length is still a 5-tuple here (the length rule
\* is a type rule, not a design property), with a kind no part has.
bogusCommitment == <<"commit", 8, 9, bogusSalt, bogusContent>>

\* The witness a commitment binds (the tuple's fields).
KOf(c) == c[2]
SaltOf(c) == c[4]
ContentOf(c) == c[5]

KindsAll == 1..8
Splits == {0, 1, 2}
Statuses == {0, 200, 599, 600}
FlagsSet == {0, 1, 2}
Methods == {"POST", "post"}
Paths == {"/v1/messages", "messages"}
Prevs(chain) == {Genesis, garbagePrev} \cup {<<k, n>> : k \in Signers, n \in 0..(MaxChained - 1)}
KeySets == {{1, 2, 3}, {1, 2, 3, 4, 5, 6}, {1, 2, 3, 4}, {1, 2, 3, 5, 6}, {1, 2, 3, 4, 5}}

\* Stands for the Rust report's after_seq = None (before genesis).
NoAfter == MaxChained + 1

\* The exchange the proxy handled. Its credential is an input of the capture,
\* and the capture the receipt carries (Exchange.capture) has no field for it.
Exchange ==
  [credential |-> apiKey,
   capture |-> [method |-> "POST", path |-> "/v1/messages", status |-> 200,
                started_ns |-> 1, elapsed_ns |-> 2, flags |-> 0]]
GoodCapture == Exchange.capture

Captures == [method : Methods, path : Paths, status : Statuses,
             started_ns : 0..3, elapsed_ns : 0..3, flags : FlagsSet]

NoChain == [present |-> FALSE, seq |-> 0, prev |-> Genesis, refused |-> 0]

Part(kind, index, salt, content) ==
  [kind |-> kind, commitment |-> Commitment(kind, index, salt, content)]

WholeParts(k, n) == [i \in 1..2 |-> Part(i, i - 1, Salt(k, n, i), Content(k, n, i))]

\* The Messages cut's part kinds, one valid v3 sequence per receipt.
CutKinds(n) == IF n = 1 THEN <<3, 4>> ELSE IF n = 2 THEN <<4, 7>> ELSE <<7>>
MessagesParts(k, n) ==
  LET kinds == CutKinds(n)
  IN [i \in 1..Len(kinds) |-> Part(kinds[i], i - 1, Salt(k, n, i), Content(k, n, i))]

ExpectedKeys(version) == IF version = 1 THEN {1, 2, 3} ELSE {1, 2, 3, 4, 5, 6}

VersionAt(n) == IF n = 1 THEN 3 ELSE 2
SplitAt(n) == IF n = 1 THEN 1 ELSE 0

ChainHashOf(k, n) == <<k, n>>

ChainedBody(k, n) ==
  LET version == VersionAt(n)
      split == SplitAt(n)
      parts == IF split = 0 THEN WholeParts(k, n) ELSE MessagesParts(k, n)
  IN [keys |-> ExpectedKeys(version),
      capture |-> GoodCapture,
      split |-> split,
      parts |-> parts,
      chain |-> [present |-> TRUE, seq |-> n,
                  \* One receipt of the pool links to the wrong predecessor (a
                  \* restart that seeded prev from a stale receipt): the chain
                  \* verifier must report a broken link for it, so that rule
                  \* has a reachable counterexample when it is disabled.
                  prev |-> IF n = 0 THEN Genesis
                          ELSE IF k = SomeKey /\ n > 0 /\ n = MaxChained - 1
                          THEN ChainHashOf(k, 0)
                          ELSE ChainHashOf(k, n - 1),
                  refused |-> n]]

MakeChained(k, n) ==
  LET body == ChainedBody(k, n)
      version == VersionAt(n)
  IN [version |-> version, body |-> body, signer |-> k, sig |-> SigValue(k, version, body)]

\* Fixed receipts: one v1 receipt and signed receipts the field rules must
\* reject (the key holder can sign anything; the verifier must not trust it).
V1Body == [keys |-> {1, 2, 3}, capture |-> GoodCapture, split |-> 0,
           parts |-> WholeParts(SomeKey, 0), chain |-> NoChain]
V1Receipt == [version |-> 1, body |-> V1Body, signer |-> SomeKey, sig |-> SigValue(SomeKey, 1, V1Body)]

SplitOneBody == [V1Body EXCEPT !.split = 1]
BadKindBody ==
  [V1Body EXCEPT !.parts = <<Part(2, 0, Salt(SomeKey, 0, 1), Content(SomeKey, 0, 1)),
                            Part(1, 1, Salt(SomeKey, 0, 2), Content(SomeKey, 0, 2))>>]
ThreePartsBody ==
  [V1Body EXCEPT !.parts = [i \in 1..3 |-> Part(IF i = 3 THEN 2 ELSE 1, i - 1, Salt(SomeKey, 0, 1), Content(SomeKey, 0, i))]]
V2Body == ChainedBody(SomeKey, 0)
MissingChainBody == [V2Body EXCEPT !.keys = {1, 2, 3}]
BadStatusBody == [V2Body EXCEPT !.capture.status = 0]
BadFlagsBody == [V2Body EXCEPT !.capture.flags = 2]
BadMethodBody == [V2Body EXCEPT !.capture.method = "post"]
BadV3Body ==
  [ChainedBody(SomeKey, 1) EXCEPT !.parts = <<Part(4, 0, Salt(SomeKey, 1, 1), Content(SomeKey, 1, 1)),
                                             Part(3, 1, Salt(SomeKey, 1, 2), Content(SomeKey, 1, 2))>>]

RawSigned(version, body) ==
  [version |-> version, body |-> body, signer |-> SomeKey, sig |-> SigValue(SomeKey, version, body)]

Extra ==
  {V1Receipt,
   RawSigned(4, V1Body),
   RawSigned(1, SplitOneBody),
   RawSigned(1, BadKindBody),
   RawSigned(2, MissingChainBody),
   RawSigned(2, BadStatusBody),
   RawSigned(2, BadFlagsBody),
   RawSigned(2, BadMethodBody),
   RawSigned(3, BadV3Body),
   RawSigned(1, ThreePartsBody)}

RangeOf(seq) == {seq[i] : i \in 1..Len(seq)}
Chained(chain) == UNION {RangeOf(chain[k]) : k \in Signers}
Pool(chain) == Chained(chain) \cup Extra
RunPool(chain) == Chained(chain) \cup {V1Receipt}
PoolSigs(chain) == {q.sig : q \in Pool(chain)}
CommitmentsAll(chain) ==
  UNION {{q.body.parts[i].commitment : i \in 1..Len(q.body.parts)} : q \in Pool(chain)}
  \cup {bogusCommitment}

------------------------------------------------------------------------------
(* State                                                                      *)
------------------------------------------------------------------------------

VARIABLES
    chain,         \* chain[k]: the chained receipts signer k has written, in order
    mode,          \* "build": sign; "receipt": check one receipt; "chain": check a run
    hasPresented,  \* whether presented holds a receipt the verifier was given
    presented,     \* that receipt, or a copy of one, edited
    disclosure,    \* the disclosed part (present = FALSE for none)
    policy,        \* the caller's require-proof policy
    verdict,       \* "none", "valid", or the rule that failed
    run,           \* the run of receipts presented for chain verification
    hasReport,     \* whether report holds ChainVerify(run)'s report
    report         \* that report

vars == <<chain, mode, hasPresented, presented, disclosure, policy, verdict,
          run, hasReport, report>>

NoDisclosure == [present |-> FALSE, index |-> 0, kind |-> 1,
                  salt |-> noSalt, content |-> noContent]
EmptyReport == [problems |-> {}, gaps |-> <<>>, total |-> 0]

Complete(ch) == \A k \in Signers : Len(ch[k]) = MaxChained

Init ==
  /\ chain = [k \in Signers |-> <<>>]
  /\ mode = "build"
  /\ hasPresented = FALSE
  /\ presented = V1Receipt
  /\ disclosure = NoDisclosure
  /\ policy = FALSE
  /\ verdict = "none"
  /\ run = <<>>
  /\ hasReport = FALSE
  /\ report = EmptyReport

\* The signer writes its next chained receipt.
Capture(k) ==
  /\ mode = "build"
  /\ Len(chain[k]) < MaxChained
  /\ chain' = [chain EXCEPT ![k] = Append(chain[k], MakeChained(k, Len(chain[k])))]
  /\ UNCHANGED <<mode, hasPresented, presented, disclosure, policy, verdict, run,
                 hasReport, report>>

StartChecking ==
  /\ mode = "build"
  /\ Complete(chain)
  /\ mode' = "receipt"
  /\ UNCHANGED <<chain, hasPresented, presented, disclosure, policy, verdict, run,
                 hasReport, report>>

\* The two sides are checked in turn, each starting clean, so the search never
\* explores their cross product.
ToChain ==
  /\ mode = "receipt"
  /\ mode' = "chain"
  /\ hasPresented' = FALSE
  /\ presented' = V1Receipt
  /\ disclosure' = NoDisclosure
  /\ verdict' = "none"
  /\ run' = <<>>
  /\ hasReport' = FALSE
  /\ report' = EmptyReport
  /\ UNCHANGED <<chain, policy>>

ToReceipt ==
  /\ mode = "chain"
  /\ mode' = "receipt"
  /\ hasPresented' = FALSE
  /\ presented' = V1Receipt
  /\ disclosure' = NoDisclosure
  /\ verdict' = "none"
  /\ run' = <<>>
  /\ hasReport' = FALSE
  /\ report' = EmptyReport
  /\ UNCHANGED <<chain, policy>>

Pick(q) ==
  /\ mode = "receipt"
  /\ q \in Pool(chain)
  /\ hasPresented' = TRUE
  /\ presented' = q
  /\ disclosure' = NoDisclosure
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, policy, run, hasReport, report>>

------------------------------------------------------------------------------
(* The attacker: one edit of a signed receipt, or of its disclosure           *)
(* (after an edit the receipt is no longer one the signer made, so further    *)
(* edits add nothing the pool does not already show).                         *)
------------------------------------------------------------------------------

EditVersion ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), v \in VersionsAll :
       presented = q /\ presented' = [q EXCEPT !.version = v]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditSigner ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), k \in Signers :
       presented = q /\ presented' = [q EXCEPT !.signer = k]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditSig ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), s \in PoolSigs(chain) \cup {garbageSig} :
       presented = q /\ presented' = [q EXCEPT !.sig = s]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditStatus ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), n \in Statuses :
       presented = q /\ presented' = [q EXCEPT !.body.capture.status = n]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditFlags ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), f \in FlagsSet :
       presented = q /\ presented' = [q EXCEPT !.body.capture.flags = f]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditSplit ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), s \in Splits :
       presented = q /\ presented' = [q EXCEPT !.body.split = s]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditKind ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain) :
       \E i \in 1..Len(q.body.parts), kd \in KindsAll :
         presented = q /\ presented' = [q EXCEPT !.body.parts[i].kind = kd]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditCommitment ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain) :
       \E i \in 1..Len(q.body.parts), c \in CommitmentsAll(chain) :
         presented = q /\ presented' = [q EXCEPT !.body.parts[i].commitment = c]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditSeq ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), n \in 0..(MaxChained + 1) :
       presented = q /\ presented' = [q EXCEPT !.body.chain.seq = n]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditPrev ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), p \in Prevs(chain) :
       presented = q /\ presented' = [q EXCEPT !.body.chain.prev = p]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditRefused ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), n \in 0..(MaxChained + 1) :
       presented = q /\ presented' = [q EXCEPT !.body.chain.refused = n]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

EditKeys ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ \E q \in Pool(chain), ks \in KeySets :
       presented = q /\ presented' = [q EXCEPT !.body.keys = ks]
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, disclosure, policy, run, hasReport, report>>

Witness(r, i) ==
  LET c == r.body.parts[i].commitment
  IN [present |-> TRUE, index |-> i - 1, kind |-> KOf(c),
      salt |-> SaltOf(c), content |-> ContentOf(c)]

\* Every disclosure the attacker can make: hide the part (no disclosure), the
\* true witness, or one of it with the content, salt, kind or index replaced
\* or another part's witness moved to this index.
DisclosureChoices(r) ==
  LET n == Len(r.body.parts)
      swap(i, j) ==
        [Witness(r, i) EXCEPT !.kind = KOf(r.body.parts[j].commitment),
                             !.salt = SaltOf(r.body.parts[j].commitment),
                             !.content = ContentOf(r.body.parts[j].commitment)]
  IN {NoDisclosure}
     \cup {Witness(r, i) : i \in 1..n}
     \cup {[Witness(r, i) EXCEPT !.content = bogusContent] : i \in 1..n}
     \cup {[Witness(r, i) EXCEPT !.salt = bogusSalt] : i \in 1..n}
     \cup {[Witness(r, i) EXCEPT !.kind = IF KOf(r.body.parts[i].commitment) = 8 THEN 7 ELSE 8] : i \in 1..n}
     \cup {[Witness(r, i) EXCEPT !.index = n] : i \in 1..n}
     \cup UNION {{swap(i, j) : j \in (1..n) \ {i}} : i \in 1..n}

Disclose ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ disclosure' \in DisclosureChoices(presented)
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, presented, policy, run, hasReport, report>>

SetPolicy ==
  /\ mode = "receipt"
  /\ policy' \in BOOLEAN
  /\ verdict' = "none"
  /\ UNCHANGED <<chain, mode, hasPresented, presented, disclosure, run, hasReport, report>>

RunAppend(q) ==
  /\ mode = "chain"
  /\ q \in RunPool(chain)
  /\ Len(run) < MaxRun
  /\ run' = Append(run, q)
  /\ hasReport' = FALSE
  /\ report' = EmptyReport
  /\ UNCHANGED <<chain, mode, hasPresented, presented, disclosure, policy, verdict>>

RunDrop ==
  /\ mode = "chain"
  /\ Len(run) > 0
  /\ run' = SubSeq(run, 1, Len(run) - 1)
  /\ hasReport' = FALSE
  /\ report' = EmptyReport
  /\ UNCHANGED <<chain, mode, hasPresented, presented, disclosure, policy, verdict>>

RunReset ==
  /\ mode = "chain"
  /\ run' = <<>>
  /\ hasReport' = FALSE
  /\ report' = EmptyReport
  /\ UNCHANGED <<chain, mode, hasPresented, presented, disclosure, policy, verdict>>

------------------------------------------------------------------------------
(* The verifier of one receipt (docs/receipt.md, "What a verifier must       *)
(* reject", rules 1 to 9 in order). Rules 1 to 3 hold of every value here:    *)
(* sizes are bounded by the model, and a receipt value is always a well-     *)
(* formed envelope with 32-byte signer and 64-byte signature.                 *)
------------------------------------------------------------------------------

IsChained(r) == r.body.chain.present

MethodOK(m) == m \in {"POST"}
PathOK(p) == p \in {"/v1/messages"}
FlagsOK(f) == f \in {0, 1}
CaptureShape(c) == DOMAIN c = {"method", "path", "status", "started_ns", "elapsed_ns", "flags"}
PartShape(p) == DOMAIN p = {"kind", "commitment"}

BodyShape(r) ==
  /\ r.body.keys = ExpectedKeys(r.version)
  /\ CaptureShape(r.body.capture)
  /\ \A i \in 1..Len(r.body.parts) : PartShape(r.body.parts[i])

MessagesKindsOK(parts) ==
  /\ Len(parts) >= 1
  /\ \A i \in 1..Len(parts) : parts[i].kind \in 3..7
  /\ \A i \in 1..Len(parts) : parts[i].kind = 3 => i = 1
  /\ \A i, j \in 1..Len(parts) : (i < j /\ parts[i].kind = 7) => parts[j].kind = 7

KindsOK(r) ==
  IF r.body.split = 0
  THEN Len(r.body.parts) = 2
       /\ r.body.parts[1].kind = 1
       /\ r.body.parts[2].kind = 2
  ELSE MessagesKindsOK(r.body.parts)

FieldsInRange(r) ==
  /\ MethodOK(r.body.capture.method)
  /\ PathOK(r.body.capture.path)
  /\ r.body.capture.status \in 100..599
  /\ FlagsOK(r.body.capture.flags)
  /\ r.body.split \in {0, 1}
  /\ (r.version = 3 => r.body.split = 1)
  /\ (r.version # 3 => r.body.split = 0)
  /\ Len(r.body.parts) \in 1..MaxParts
  /\ KindsOK(r)

DisclosureOK(r, d) ==
  ~d.present
  \/ /\ d.index \in 0..(Len(r.body.parts) - 1)
     /\ r.body.parts[d.index + 1].kind = d.kind
     /\ r.body.parts[d.index + 1].commitment = Commitment(d.kind, d.index, d.salt, d.content)

\* A signature is a value the signer made over exactly (key, version, body);
\* the attacker can copy one but not make one.
SignatureOK(ch, r) ==
  /\ r.sig \in PoolSigs(ch)
  /\ r.sig = SigValue(r.signer, r.version, r.body)

\* Provider proofs are the abstract placeholder of this model: no v1, v2 or
\* v3 receipt has one (it is a later version's body field), so a caller that
\* requires one rejects every receipt here. The proof's internals are out of
\* scope (docs/verification.md).
HasProof(r) == FALSE

Verify(ch, r, d, requireProof) ==
  IF r.version \notin ImplementedVersions THEN "version"
  ELSE IF r.signer \notin Signers THEN "signer"
  ELSE IF ~SignatureOK(ch, r) THEN "signature"
  ELSE IF ~BodyShape(r) THEN "body"
  ELSE IF ~FieldsInRange(r) THEN "field"
  ELSE IF ~DisclosureOK(r, d) THEN "disclosure"
  ELSE IF requireProof /\ ~HasProof(r) THEN "proof"
  ELSE "valid"

------------------------------------------------------------------------------
(* The verifier of a run (docs/receipt.md, "Checking a chain") and an        *)
(* independent declarative statement of what a chain is.                     *)
------------------------------------------------------------------------------

ChainHash(r) == <<r.signer, r.body.chain.seq>>

\* From the spec: same signer; every receipt chained; seq + 1 each step; prev
\* is the hash of the previous receipt in the run; genesis at seq 0's prev.
\* A run starting above 0 is a window: its first prev is not checked.
IsChain(rn) ==
  /\ \A i \in 1..Len(rn) : IsChained(rn[i])
  /\ \A i, j \in 1..Len(rn) : rn[i].signer = rn[j].signer
  /\ \A i \in 1..(Len(rn) - 1) : rn[i + 1].body.chain.seq = rn[i].body.chain.seq + 1
  /\ \A i \in 1..(Len(rn) - 1) : rn[i + 1].body.chain.prev = ChainHash(rn[i])
  /\ (Len(rn) > 0 => (rn[1].body.chain.seq = 0 => rn[1].body.chain.prev = Genesis))

\* The procedural verifier, a step per receipt (the Rust verify_chain's loop):
\* prevIndex is the previous chained receipt's position, 0 for none.
RECURSIVE ChainStep(_, _, _, _)
ChainStep(rn, i, prevIndex, rep) ==
  IF i > Len(rn)
  THEN rep
  ELSE LET r == rn[i]
           mixed == IF i > 1 /\ r.signer # rn[1].signer
                    THEN {<<"mixed-signer", i>>} ELSE {}
           rep1 == [rep EXCEPT !.problems = @ \cup mixed]
       IN IF ~IsChained(r)
          THEN ChainStep(rn, i + 1, prevIndex,
                         [rep1 EXCEPT !.problems = @ \cup {<<"unchained", i>>}])
          ELSE LET seq == r.body.chain.seq
                   seqProb ==
                     IF prevIndex = 0
                     THEN IF seq = 0 /\ r.body.chain.prev # Genesis
                          THEN {<<"broken-prev", seq>>} ELSE {}
                     ELSE LET expected == rn[prevIndex].body.chain.seq + 1
                              linkProb == IF r.body.chain.prev # ChainHash(rn[prevIndex])
                                          THEN {<<"broken-prev", seq>>} ELSE {}
                          IN linkProb
                             \cup (IF seq = expected THEN {}
                                   ELSE IF seq = rn[prevIndex].body.chain.seq
                                   THEN {<<"repeated-seq", seq>>}
                                   ELSE IF seq > expected
                                   THEN {<<"missing-seq", expected, seq>>}
                                   ELSE {<<"out-of-order-seq", expected, seq>>})
                   after ==
                     IF prevIndex = 0
                     THEN IF seq = 0 THEN NoAfter ELSE seq - 1
                     ELSE rn[prevIndex].body.chain.seq
                   gap == [after |-> after, seq |-> seq, refused |-> r.body.chain.refused]
                   rep2 == [rep1 EXCEPT !.problems = @ \cup seqProb,
                                        !.total = @ + r.body.chain.refused]
                   rep3 == IF r.body.chain.refused > 0
                          THEN [rep2 EXCEPT !.gaps = Append(@, gap)]
                          ELSE rep2
               IN ChainStep(rn, i + 1, i, rep3)

ChainVerify(rn) ==
  LET rep0 == [problems |-> {}, gaps |-> <<>>, total |-> 0]
  IN ChainStep(rn, 1, 0, rep0)

ChainedSub(rn) == SelectSeq(rn, LAMBDA r : IsChained(r))

RECURSIVE GapsFrom(_, _)
GapsFrom(sub, i) ==
  IF i > Len(sub)
  THEN <<>>
  ELSE LET after == IF i = 1
                    THEN IF sub[1].body.chain.seq = 0 THEN NoAfter ELSE sub[1].body.chain.seq - 1
                    ELSE sub[i - 1].body.chain.seq
           rest == GapsFrom(sub, i + 1)
       IN IF sub[i].body.chain.refused > 0
          THEN <<[after |-> after, seq |-> sub[i].body.chain.seq,
                  refused |-> sub[i].body.chain.refused]>> \o rest
          ELSE rest

DeclarativeGaps(rn) == GapsFrom(ChainedSub(rn), 1)

RECURSIVE SumRefusedFrom(_, _)
SumRefusedFrom(sub, i) ==
  IF i > Len(sub) THEN 0 ELSE sub[i].body.chain.refused + SumRefusedFrom(sub, i + 1)

DeclarativeTotal(rn) == SumRefusedFrom(ChainedSub(rn), 1)

CheckReceipt ==
  /\ mode = "receipt"
  /\ hasPresented
  /\ verdict' = Verify(chain, presented, disclosure, policy)
  /\ UNCHANGED <<chain, mode, hasPresented, presented, disclosure, policy, run,
                 hasReport, report>>

CheckChain ==
  /\ mode = "chain"
  /\ hasReport' = TRUE
  /\ report' = ChainVerify(run)
  /\ UNCHANGED <<chain, mode, hasPresented, presented, disclosure, policy, verdict, run>>

Next ==
  \/ \E k \in Signers : Capture(k)
  \/ StartChecking
  \/ ToChain
  \/ ToReceipt
  \/ \E q \in Pool(chain) : Pick(q)
  \/ EditVersion
  \/ EditSigner
  \/ EditSig
  \/ EditStatus
  \/ EditFlags
  \/ EditSplit
  \/ EditKind
  \/ EditCommitment
  \/ EditSeq
  \/ EditPrev
  \/ EditRefused
  \/ EditKeys
  \/ Disclose
  \/ SetPolicy
  \/ CheckReceipt
  \/ \E q \in RunPool(chain) : RunAppend(q)
  \/ RunDrop
  \/ RunReset
  \/ CheckChain

Spec == Init /\ [][Next]_vars

------------------------------------------------------------------------------
(* Invariants (docs/verification.md says what each is and what is assumed)   *)
------------------------------------------------------------------------------

PartSpace == [kind : KindsAll, commitment : CommitmentsAll(chain)]

ReceiptShape(r) ==
  /\ r.version \in VersionsAll
  /\ r.signer \in Signers
  /\ r.sig \in PoolSigs(chain) \cup {garbageSig}
  /\ r.body.keys \subseteq 1..6
  /\ r.body.split \in Splits
  /\ r.body.capture \in Captures
  /\ \A i \in 1..Len(r.body.parts) : r.body.parts[i] \in PartSpace
  /\ r.body.chain \in [present : BOOLEAN, seq : 0..(MaxChained + 1),
                       prev : Prevs(chain), refused : 0..(MaxChained + 1)]

DisclosureSpace == [present : BOOLEAN, index : 0..4, kind : KindsAll,
                    salt : AllSalts, content : AllContents]
Verdicts == {"none", "valid", "version", "signer", "signature", "body", "field",
             "disclosure", "proof"}
GapSpace == [after : 0..(MaxChained + 1), seq : 0..(MaxChained + 1), refused : 0..(MaxChained + 1)]
Problems ==
  {<<"mixed-signer", i>> : i \in 1..MaxRun}
  \cup {<<"unchained", i>> : i \in 1..MaxRun}
  \cup {<<"repeated-seq", s>> : s \in 0..(MaxChained + 1)}
  \cup {<<"broken-prev", s>> : s \in 0..(MaxChained + 1)}
  \cup {<<"missing-seq", e, f>> : e, f \in 0..(MaxChained + 1)}
  \cup {<<"out-of-order-seq", e, f>> : e, f \in 0..(MaxChained + 1)}

TypeMode ==
  /\ mode \in {"build", "receipt", "chain"}
  /\ hasPresented \in BOOLEAN
  /\ policy \in BOOLEAN
  /\ verdict \in Verdicts
  /\ hasReport \in BOOLEAN

TypeChain ==
  /\ \A k \in Signers : Len(chain[k]) <= MaxChained
  /\ \A k \in Signers : \A i \in 1..Len(chain[k]) : ReceiptShape(chain[k][i])

TypePresented == ReceiptShape(presented)

TypeDisclosure == disclosure \in DisclosureSpace

TypeRun ==
  /\ Len(run) <= MaxRun
  /\ \A i \in 1..Len(run) : ReceiptShape(run[i])

TypeReport ==
  /\ report.problems \subseteq Problems
  /\ \A i \in 1..Len(report.gaps) : report.gaps[i] \in GapSpace
  /\ report.total \in Nat

TypeOK == TypeMode /\ TypeChain /\ TypePresented /\ TypeDisclosure /\ TypeRun /\ TypeReport

\* An accepted receipt is one the signer made, over exactly these bytes: no
\* edit of a field, the body or the signature is ever accepted.
AcceptedIsSigned ==
  verdict = "valid" =>
    \E q \in Pool(chain) :
      /\ q.sig = presented.sig
      /\ q.signer = presented.signer
      /\ q.version = presented.version
      /\ q.body = presented.body

\* An accepted receipt names a version this verifier implements (rule 4).
AcceptedVersion ==
  verdict = "valid" => presented.version \in ImplementedVersions

\* An accepted receipt has exactly its version's fields and types (rule 6).
AcceptedShape ==
  verdict = "valid" => BodyShape(presented)

\* An accepted receipt's fields are all in range (rule 7).
AcceptedFields ==
  verdict = "valid" => FieldsInRange(presented)

\* An accepted disclosure hashes to the commitment at its index (rule 8).
AcceptedDisclosure ==
  verdict = "valid" /\ disclosure.present => DisclosureOK(presented, disclosure)

\* An accepted disclosure reveals exactly what the signed commitment bound:
\* nothing replaced, no fabricated content, no part shown at another index.
AcceptedDisclosureBound ==
  verdict = "valid" /\ disclosure.present =>
    /\ disclosure.index \in 0..(Len(presented.body.parts) - 1)
    /\ LET p == presented.body.parts[disclosure.index + 1]
       IN /\ disclosure.kind = KOf(p.commitment)
          /\ disclosure.salt = SaltOf(p.commitment)
          /\ disclosure.content = ContentOf(p.commitment)

\* The commitment a disclosure matched was in the signed body before it was
\* hidden (the hidden part's content is not needed to verify the receipt).
AcceptedDisclosureWasCommitted ==
  verdict = "valid" /\ disclosure.present =>
    \E q \in Pool(chain) :
      \E i \in 1..Len(q.body.parts) :
        /\ presented.body = q.body
        /\ disclosure.index = i - 1
        /\ q.body.parts[i].kind = disclosure.kind
        /\ q.body.parts[i].commitment =
             Commitment(disclosure.kind, disclosure.index, disclosure.salt, disclosure.content)

\* A caller that requires a provider proof gets no pass from a v1, v2 or v3
\* receipt (rule 9; the proof is this model's abstract placeholder).
PolicyRejectsUnproven ==
  verdict # "none" => (policy => verdict # "valid")

\* A verdict is about the receipt presented now: an edit or a new policy
\* clears it, so a rejection or acceptance is never carried to other bytes.
VerdictIsAboutPresented ==
  verdict # "none" =>
    /\ hasPresented
    /\ verdict = Verify(chain, presented, disclosure, policy)

\* Every verdict is a pass or the name of a rule: never a partial pass.
RejectionNamesARule ==
  verdict # "none" => verdict \in Verdicts \ {"none"}

\* The signature is checked before the body is decoded (rule 5 before 6 to 9).
SignatureBeforeBody ==
  verdict \in {"body", "field", "disclosure", "proof"} => SignatureOK(chain, presented)

\* An honest receipt with no disclosure verifies, and so does one with any of
\* its true disclosures: the verifier is not rejecting everything. Hidden
\* parts do not stop verification.
HonestReceiptsVerify ==
  \A q \in Chained(chain) \cup {V1Receipt} : Verify(chain, q, NoDisclosure, FALSE) = "valid"

HiddenPartsAreNotNeeded ==
  \A q \in Chained(chain) \cup {V1Receipt} :
    \A i \in 1..Len(q.body.parts) :
      Verify(chain, q, Witness(q, i), FALSE) = "valid"

\* The API key in the exchange never reaches a signed receipt byte: the
\* capture a receipt carries has exactly its six fields and none is the key
\* (the other fields are not text, so text cannot equal them).
NoCredential(r) ==
  /\ DOMAIN r.body.capture = {"method", "path", "status", "started_ns", "elapsed_ns", "flags"}
  /\ r.body.capture.method # apiKey
  /\ r.body.capture.path # apiKey
  /\ r.signer # apiKey

NoCredentialInSignedBytes ==
  \A q \in Pool(chain) \cup RangeOf(run) \cup {presented} : NoCredential(q)

\* The report's chain answer is the declarative one: a run is valid exactly
\* when it is a chain (same signer, chained, contiguous seq, linked prev, the
\* genesis rule, windows allowed). So a dropped, duplicated, reordered or
\* mixed-signer run is never accepted.
ChainMatchesDeclarative ==
  hasReport => (report.problems = {} <=> IsChain(run))

\* Every recorded refusal is reported, after the right seq, and summed; and no
\* gap is reported that no receipt recorded. Gaps never invalidate a chain.
ChainGapsAreRecorded ==
  hasReport =>
    /\ report.gaps = DeclarativeGaps(run)
    /\ report.total = DeclarativeTotal(run)

=============================================================================
