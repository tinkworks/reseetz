# Verification

Which checker to aim at which kind of bug, and where it runs so that it costs no runner slot.
Formal tools pay for themselves in a Rust workspace only when they are aimed narrowly: one design,
one lock-free protocol, one piece of arithmetic on untrusted input. Aimed at a whole crate, they
either don't finish or need a proof project nobody maintains.

## The ladder

| Tool | Aim it at | Example here | Pull requests | Nightly |
| --- | --- | --- | --- | --- |
| Unit, property and model tests (tear) | every parser, codec and state machine | `props`/`model` modules ([development.md](development.md#property-and-model-tests)) | every Rust change, fixed seed | 50,000 cases, random seed |
| Fuzzing (`cargo fuzz`) | parsers of network input | `fuzz/` ([fuzzing.md](fuzzing.md)) | 30 s per target, when a fuzzed parser changes | 10 min per target <!-- strip:fuzz --> |
| TLA+ (TLC) | a design with several actors and crash exits, before its code | [`JobLease.tla`](verification/JobLease.tla): reseetz-jobs' claim, rescue and finish; [`ReceiptProtocol.tla`](verification/ReceiptProtocol.tla): receipts, disclosure and the chain | safety config, when a spec changes | every config, liveness included |
| loom | a lock-free protocol's atomic steps, in one dependency-free module | `reseetz_core::quota`: `reseetz loadgen`'s request budget | when that module changes | every loom test |

Climb only as far as the bug needs. Tests and fuzzing cover what can be run; TLC covers a design
that has no code yet; loom covers interleavings no test run will hit; Kani covers every value of a
few bytes where a test samples some.

### Measured elsewhere

The table that set this placement comes from a spike in another project, kaeawc/simee (#2792,
#2793 and a comment on #2285), on 2026-12-08, on an Apple M3 Max. These are that project's
results, not this repository's (their timings are in those issues):

| Tool | Target | Result |
| --- | --- | --- |
| TLA+ (TLC 1.8.0) | a lease/lock/release design, before its code existed | 2 design gaps found, 1 rule shown load-bearing |
| loom 0.7 | a shared-memory seqlock, its exact orderings | passes; both removed-fence regressions caught |
| Kani 0.68 | a targeted harness on a header decoder's arithmetic | a real u64 overflow found |
| Kani | a whole-decoder harness (32 symbolic bytes, `String` errors, `format!`) | did not finish |

Time the examples here and put the result in [benchmarks.md](benchmarks.md).

## Placement

No check gets a per-PR job of its own. Each is a step inside a job that already runs, gated on the
paths it checks (`scripts/ci/verdict.sh plan` prints `tla`, `loom` and `rust` and `scripts/ci/verdict.sh kani` the Kani crates, all from `ci-verdict.toml`), and the
slow configurations run in the nightly `Properties` workflow's `formal` job:

| Check | Step in | Runs on a PR when | Pushes to main | Nightly (`properties.yml`) |
| --- | --- | --- | --- | --- |
| TLC, `<Spec>.cfg` | `ci.yml` `static` | `docs/verification/`, `scripts/verify.sh`, `ci.yml` or the tool pins change | yes | every `*.cfg` |
| loom | `ci.yml` `cross` | a file with `cfg(loom)` tests, its crate's manifest, the lockfile, `scripts/verify.sh` or `ci.yml` changes | yes | yes |
| Kani | `ci.yml` `lint` | never | a source file of a crate with `cfg(kani)` harnesses changes: that crate's harnesses | every harness |

The same commands run locally. A missing tool prints what was skipped (CI passes `--require`):

```bash
scripts/verify.sh tla                # TLC on each <Spec>.cfg (needs java; fetches the pinned jar)
scripts/verify.sh tla-all            # every config, liveness included
scripts/verify.sh loom               # each crate's loom_tests, under --cfg loom
scripts/verify.sh kani [crate...]    # Kani harnesses (default: every crate with one)
EVENT=pull_request scripts/ci/verdict.sh plan --check rust --check tla --check loom  # which of them this checkout's change touches
scripts/ci/verdict.sh kani   # the Kani crates (a PR runs no Kani)
```

There is no pre-push hook in this repository yet; run the line for what you changed.

## TLA+: designs before code

A design with several actors that can crash, retry or time out has interleavings no test run
covers. Write a small spec of the design before the code, let TLC check every interleaving of a
small model in seconds, and settle the design while it is
still cheap to change.

[`docs/verification/JobLease.tla`](verification/JobLease.tla) models reseetz-jobs: one job row,
competing workers that claim it (`fetch`), finish it (`complete`, `fail`, `snooze`) or crash, and
the rescuer that makes a running row available again. It models the code as it is; time is left
out, because without a heartbeat a live worker can always be slower than `rescue_after`. The specs
sit under `docs/` because they are design documents: a spec change runs TLC and none of the Rust
jobs.

| Config | Checks | Runs |
| --- | --- | --- |
| [`JobLease.cfg`](verification/JobLease.cfg) | a runnable row has an attempt left, a running row was claimed, `completed` and `discarded` are final | PRs |
| [`JobLease.liveness.cfg`](verification/JobLease.liveness.cfg) | every job finishes when handlers complete or fail (one that snoozes forever may) | nightly |
| [`JobLease.fenced.cfg`](verification/JobLease.fenced.cfg) | the fix for the known gap below | nightly |

Conventions: `<Spec>.cfg` is the safety config PRs run and stays at seconds; `<Spec>.<name>.cfg`
runs nightly. Bound an unbounded model with a `CONSTRAINT`, and spell out the final state (`Quiet`
in `JobLease.tla`) so that TLC's deadlock check still flags any other stuck state. Check that a
property has teeth: drop the fairness it relies on, or the guard it protects, and watch it fail
(without `WF_vars(Rescue)`, a crashed worker's job never finishes).

TLC is pinned to the 1.7.4 release (`ci/tools.txt`, checksum in `ci/tools.sha256`): the TLA+
project's `v1.8.0` download is a pre-release rebuilt every day, so it can't be checksummed.

### The known gap

`complete`, `fail` and `snooze` update a row `WHERE id = $1 AND state = 'running'`. After a
rescue and a new claim, the row is running again, so a worker still holding the old run decides
the new one. TLC finds it in four steps: worker A claims the job, the rescuer makes it available,
worker B claims it, and A's `complete` marks it completed while B still runs it. A stale `fail`
can discard B's run or make the job available beside it, and a stale `snooze` refunds B's attempt.

`OnlyTheCurrentRunDecides` states the rule; uncomment it in `JobLease.cfg` to see the trace.
`JobLease.fenced.cfg` checks the fix before it is written: with the guard also matching the attempt
the worker was handed (`Fence = "attempt"`, `AND attempt = $2`), TLC finds no stale outcome in its
model (three workers, up to ten claims), though `snooze` makes attempt numbers repeat; no new
column would be needed. reseetz-jobs does not have that fence yet; the spec records the gap rather than
failing a check on it.

### The receipt protocol

[`docs/verification/ReceiptProtocol.tla`](verification/ReceiptProtocol.tla) models the stable part of
the receipt protocol ([receipt.md](receipt.md), versions 1 to 3): a signer captures an exchange and
signs a receipt, chained receipts carry `seq`, `prev` and `refused`, a part is disclosed by its salt
and content, and a verifier checks one receipt or a run. An attacker edits what is presented: a
field, the body, the version, the signature, a commitment, or a disclosure (hidden, content, salt,
kind or index replaced, moved to another index, fabricated), and drops, duplicates, reorders or
withholds receipts of a run.

| Config | Checks | Runs |
| --- | --- | --- |
| [`ReceiptProtocol.cfg`](verification/ReceiptProtocol.cfg) | an accepted receipt was signed over exactly its bytes; accepted disclosures and chains are exactly what was committed; a required proof is never passed; the chain report and recorded gaps are the declarative ones | PRs |

**Proven** (the TLA+ invariants TLC checks): `AcceptedIsSigned`, `AcceptedVersion`,
`AcceptedShape` and `AcceptedFields` (an accepted receipt is one the signer made, over exactly its
bytes, with an implemented version and its fields in range); `AcceptedDisclosure`,
`AcceptedDisclosureBound` and `AcceptedDisclosureWasCommitted` (an accepted disclosure is exactly
the witness the signed commitment bound, at its index), and `HiddenPartsAreNotNeeded` (a hidden part
does not stop verification); `PolicyRejectsUnproven` (a required provider proof is never passed);
`VerdictIsAboutPresented`, `RejectionNamesARule` and `SignatureBeforeBody` (no stale or partial pass,
and the signature is checked before the body); `ChainMatchesDeclarative` and `ChainGapsAreRecorded`
(a run is accepted exactly when it is a chain -- same signer, chained receipts, contiguous `seq`,
linked `prev`, the genesis rule, windows allowed -- and each recorded refusal is reported after the
right `seq`); `NoCredentialInSignedBytes` (the API key never reaches a signed byte); `TypeOK`. Check
that the model has teeth: remove the signature-over-these-bytes check and `AcceptedIsSigned` fails;
remove the `prev` link check and `ChainMatchesDeclarative` fails.

**Tested** (the Rust side, and the fuzzers): the receipt crate's tests
`replace_content_salt_and_kind_fail_verification`,
`reorder_moved_and_swapped_disclosures_fail_verification`,
`swapping_disclosures_of_identical_content_parts_fails`,
`hide_omitted_disclosure_parses_but_a_fabricated_claim_fails`,
`hide_edited_body_with_reused_signature_fails_parse`, `redacted_copy_breaks_chain_link`,
`any_single_bit_change_fails_parse`, and `chain_verification_reports_a_dropped_receipt_as_missing`,
`chain_verification_reports_swapped_receipts_as_out_of_order`,
`chain_verification_reports_a_replayed_receipt_as_repeated`,
`chain_verification_reports_a_refused_gap_without_invalidating`,
`chain_verification_reports_a_mixed_signer`,
`chain_verification_reports_an_unchained_v1_receipt_in_a_run` and
`chain_verification_reports_a_wrong_genesis_prev`; the server's
`rejections_the_spec_lists_for_the_encoding` and `rejections_the_spec_lists_for_the_fields`
([receipt_examples.rs](../crates/reseetz-server/tests/receipt_examples.rs)); the fuzz targets
`receipt_parse` and `receipt_verify` ([fuzzing.md](fuzzing.md)).

**Assumed** (not proven): SHA-256 and Ed25519 are abstracted as deterministic injective tuples, so
collision resistance, one-wayness and unforgeability are assumed -- the attacker copies a signature
but never makes one. The chain relation is tied to the code by the receipt crate's `model` module
properties: `chain_matches_declarative` (over arbitrary real signed runs, the report accepts exactly
`IsChain`, with the real link), `chain_gaps_are_recorded` (the report's gaps and total are
`DeclarativeGaps` and `DeclarativeTotal`), `honest_runs_are_chains` (the relation is not vacuous) and
`dropped_duplicated_reordered_runs_are_not_chains`. What remains untied: the model's `ChainHash` is
the `<<signer, seq>>` identity while the code links with SHA-256 of the whole receipt (collision
resistance assumed), the model's abstract crypto and finite bounds, and the receipt-acceptance
relation (the model's `Verify`), which the #19 properties and the golden examples tie rather than a
model test. The provider proof is a placeholder: no v1 to v3 receipt has one (`HasProof` is
false), so only rule 9's rejection is checked; its internals are out of scope until #15 and #51. The
verifier is offline and deterministic by construction (it reads the receipt and the disclosure, no
clock, no network). The model is finite: two signers, three chained receipts each, at most two parts,
runs of at most three receipts, one edit of a presented receipt, and disclosures from the committed
witnesses plus four mutations each. The CBOR profile and the size limits are modeled as typed
values and bounds, not at the byte level (the examples and fuzz targets cover the parser). The
writer's snapshot sampling of the capture store's `refused` total is not modeled; the verifier's
reporting of the signed `refused` field is. Out of the model, as [threat-model.md](threat-model.md)
lists them: starting a new key or chain, bypassing the proxy, and forging before signing.

### The trust story, argued (was #29)

Two claims carry the receipt's trust. No Lean project states them (a separate proof project in
another language, maintained beside the code, is under "Not worth it here" above); they are argued
here from the model, the code tests and the fuzzers.

**Claim 1: a redacted receipt verifies only if each hidden part was committed before hiding.**
A part's commitment is `SHA-256("reseetz-part-v1" 0 || cbor([kind, index, salt, content]))`, and it
sits inside the signed body. A verifier checks the signature before it decodes the body
(`SignatureBeforeBody` in the TLA+ model; in code, `Receipt::parse`'s order, pinned by
`bad_signature_fails_before_the_field_rules`). So the commitment list is exactly what the signer
signed, and a disclosed part is accepted only when the verifier recomputes that hash from
`(kind, index, salt, content)` and it equals the signed commitment at that index
(`AcceptedDisclosureWasCommitted` in the model; `check_disclosed` in code). Hiding a part (sending
no disclosure for it) changes nothing the verifier reads from the receipt, so the receipt still
verifies (`HiddenPartsAreNotNeeded`) and the hidden part stays bound by its commitment. A redaction
that changes content, salt, kind or index, moves a disclosure, or fabricates one for an omitted part
fails: the #19 properties (`replace_content_salt_and_kind_fail_verification`,
`reorder_moved_and_swapped_disclosures_fail_verification`,
`swapping_disclosures_of_identical_content_parts_fails`,
`hide_omitted_disclosure_parses_but_a_fabricated_claim_fails`) and the fuzz target
`receipt_verify`. The argument rests on SHA-256 collision resistance (a different witness cannot
hash to the same commitment) and on the signature covering the commitment list.

**Claim 2: a verifier accepts only receipts whose signed bytes are unchanged.**
The signature is over `"reseetz-receipt\0" || cbor(version) || body`, and the verifier returns
`valid` only for a receipt whose signature verifies over exactly those bytes
(`AcceptedIsSigned`, with `VerdictIsAboutPresented`). Any changed byte fails: the golden flip sweep
(`flipping_any_byte_of_the_first_example_is_rejected`), the property
`any_single_bit_change_fails_parse`, the #19 body-edit properties, and the fuzz target
`receipt_parse` (a parsed receipt re-encodes and re-parses equal, so the accepted bytes are
canonical). The chain report adds no acceptance of its own: it is tied to the model's declarative
`IsChain` by the `model` module properties above. The argument rests on Ed25519 unforgeability: the
attacker may reuse a signature but never make one.

**Assumptions the two arguments share**: SHA-256 collision resistance and one-wayness, Ed25519
unforgeability, and that the verifier's signer trust is policy (a valid signature by an unknown key
proves only that key signed). The provider proof is out of scope until #15 and #51; no v1 to v3
receipt carries one, and a caller requiring it rejects them (rule 9).

## loom: lock-free protocols

Code that shares state through atomics, not a lock or a channel, is correct only under every
interleaving and every reordering the memory model allows. loom runs a test under each of them.

The pattern avoids a workspace-wide shim:

- The protocol's few atomic steps live in one module with no other dependencies, in a crate with
  few dependencies. `reseetz_core::quota` holds `reseetz loadgen`'s request budget: a stop flag and a ticket
  counter that hands out exactly `--requests` tickets across all workers.
- The module takes its atomics from `loom` under `cfg(all(loom, test))` and from `std` otherwise.
  loom is a `[target.'cfg(loom)'.dev-dependencies]` entry, so ordinary builds never compile it.
- Its tests sit in a `loom_tests` module under `#[cfg(all(test, loom))]`.
  `RUSTFLAGS="--cfg loom"` changes every unit's flags, so it rebuilds the whole dependency tree of
  the crate under test (`scripts/verify.sh loom` uses `target/loom`, so the main build is kept):
  in `reseetz-core` that is serde, base64 and loom's own tree.

`quota`'s loom tests check that workers share exactly the budget and that a stop racing them never
overspends. `a_check_then_act_quota_is_caught` runs loom on the broken version, a load and a store
in place of `fetch_add`, and expects the failure: proof that the model would catch that regression.

`cargo deny` does not see loom's dependencies: `cfg(loom)` is no target's cfg, so the policy's
target list prunes them. Its Windows-only subtree (`generator`) would bring a second `windows-link`;
loom only ever runs on Linux here.

## Kani: arithmetic on untrusted input

Sizes, offsets and values from the network, files or the CLI go through checked math
(AGENTS.md). Kani proves, for every value of the bytes under test, that the math neither overflows
nor refuses valid input. The harness rule: build a valid input, or call the small function that
does the arithmetic, and make only the fields under test symbolic. Never push a whole symbolic
buffer through a parser and its UTF-8 checks, allocations and `format!` paths: it does not finish.
Here, a harness with just two symbolic bytes inside a four-byte host, run through
`percent_decode`, did not finish here: the solver ran out of memory.


`cfg(kani)` and `cfg(loom)` are declared in the workspace's `unexpected_cfgs` check, so clippy
stays clean.

Install Kani at the pinned version; `cargo kani setup` downloads its own nightly toolchain and
solver bundle:

```bash
cargo install --locked "kani-verifier@$(scripts/ci/tools.sh version kani-verifier)" && cargo kani setup
```

## Not worth it here

- **Lean 4**: a separate proof project, in another language, that nobody maintains beside the code.
- **Verus, Creusot, Prusti**: each needs its own toolchain or accepts only a subset of Rust, and
  Prusti has gone stale.
- **Miri where the `unsafe` is FFI or mmap**: it can't execute foreign calls. Miri stays on the
  boundary crates whose `unsafe` it can run ([unsafe-boundaries.md](unsafe-boundaries.md)).
