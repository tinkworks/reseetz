# Threat model

What a receipt and a provider proof must show, and against whom. Every claim below names the test or
design choice that stops the attack, or the issue that will. A claim with neither is not made.

A **receipt** is the user's key (made by #3) signing one captured exchange at capture time (#4; the format is
`docs/receipt.md`, proposed in #46). A **provider proof** shows that the response bytes came from the
provider's TLS server, made without the provider's help (#13 to #15). The survey of #11
(`docs/research/provider-proofs.md`, proposed in #41) recommends TLSNotary-style MPC-TLS: the prover
(the reseetz proxy) and a notary run the TLS session jointly, so neither holds the session keys alone,
and the notary signs commitments to the transcript and the server's identity.

Status: the proxy and the capture store exist. Receipts, signing, proofs and the verifier do not. A
line marked "not yet" is a requirement on the work that issue tracks, not a property of today's code.

## What is claimed

1. **Capture is faithful.** The capture holds the method, path and both bodies exactly as the agent
   and the provider exchanged them, and the proxy changed nothing in flight. It holds no header and no
   query string (`capture.rs`, module comment), so those are not in any receipt.
2. **A signed receipt was not changed.** Any change to a signed byte fails verification, and the
   signer is whoever holds the key named in the receipt.
3. **With a provider proof, the response came from the provider.** The proven bytes came from a TLS
   server holding a certificate for the provider's host, they are the bytes the receipt commits to,
   and neither the API key nor a redacted part can be read from the proof.
4. **A verifier never passes what it cannot check.** Unknown version, unknown field, missing proof
   when one is required: each is a failure.
5. **A gap from a full store is not silent.** An exchange the proxy handled but the store refused is
   counted where the next reader of the captures sees it. Three kinds of gap are not counted today: an
   exchange whose upstream never answers although the agent sent its request whole (the proxy
   returns 502 and records nothing), an exchange the agent cut before the upstream client read any of
   its request (the connect or the TLS handshake was still pending; nothing is recorded), and, once
   #46 lands, a capture its writer refuses because the format cannot encode it. #50 is asked to count
   all three. Two more are not counted yet. A hang-up cancels the provider's request: an agent that
   leaves while its request waits for an answer (a FIN or an RST, an HTTP/2 stream reset) drops the
   upstream request, so the provider sees the connection or stream close, and nothing is captured. A
   half-closed agent's request is not forwarded: `half_close` is off, so an HTTP/1 agent that sends a
   whole request and then half-closes is read as having hung up, gets an empty reply, and nothing is
   captured (#68, #50).

### What is and is not captured when an exchange is cut

The capture copies each body as it passes, up to `MAX_BODY_BYTES` per body, and stores each exchange
at most once. Every capture goes to the store by the same path (`ExchangeShared::store` in
`capture.rs`), whole or cut; there is no redaction or encryption step in the proxy today, so none is
skipped for a cut one.

| Exchange | Captured | Tests (`tests/proxy.rs`) |
|---|---|---|
| Whole request, whole response | Both bodies, the status, `truncated` unset | `a_complete_exchange_is_captured_unchanged` |
| A body past `MAX_BODY_BYTES` | Its first `MAX_BODY_BYTES` bytes, `truncated` set | `a_response_past_the_capture_limit_is_flagged_and_keeps_exactly_the_limit`, `a_request_past_the_capture_limit_is_flagged_and_keeps_exactly_the_limit` |
| Response cut or short | The response bytes that passed, `truncated` set | `a_response_cut_mid_stream_is_flagged_and_keeps_what_passed`, `a_response_shorter_than_its_content_length_is_flagged` |
| Request cut, the provider answers before it ends (the cut comes after the response ends, or while it is still streaming) | The request bytes received by the time the response ended or was dropped, the response bytes that passed, `truncated` set | `a_request_cut_mid_body_is_flagged`; after the response starts: `an_http1_agent_cut_after_the_response_starts_keeps_the_prefix_and_the_answer` (HTTP/1.1 agent stops sending or hangs up), `an_h2_agent_cut_after_the_response_starts_keeps_the_prefix_and_what_passed` (HTTP/2 agent hangs up, resets its stream, or ends it short of its `content-length`), each against an HTTP/2 and an HTTP/1.1 upstream |
| Request cut, no answer, after the upstream client started reading the body: an HTTP/1.1 agent stops sending or hangs up; an HTTP/2 agent hangs up, resets its stream, or ends it short of its `content-length` | The request bytes received, no response body, status `NO_RESPONSE` (0), `truncated` set | `a_cut_request_the_provider_never_answers_is_captured_with_its_prefix` (HTTP/1.1 agent), `an_h2_agent_cut_before_the_upstream_answers_is_captured_with_its_prefix` (HTTP/2 agent), each against an HTTP/2 and an HTTP/1.1 upstream; with no body byte received, any read attempt counts, so the prefix is empty: `a_request_cut_before_one_body_byte_arrived_is_captured_empty`, `an_h2_agent_cut_before_one_body_byte_arrived_is_captured_empty` (only the second fails if a read must return bytes to count: an HTTP/1.1 agent's cut fails the body, which needs no read to count) |
| No answer, and the upstream client never read the request body (its TCP connect or TLS handshake was still pending when the agent left or the request failed), whether the agent cut the body or sent it whole | Nothing, as before #58: no byte of the request passed, and a capture could not tell a cut body from a whole one | `an_http1_agent_that_leaves_before_the_upstream_reads_its_body_is_not_captured` (whole body or a prefix, then a hang-up or a half-close, against a black-holed and a silent-TLS upstream), `an_h2_agent_cut_before_the_upstream_reads_its_body_is_not_captured` (hang-up, reset, short end, against a silent-TLS upstream) |
| Whole request, the agent hangs up while it waits for the answer (FIN or RST; an HTTP/2 agent may also reset its stream) | Nothing: the upstream request is cancelled, and the provider sees its connection or stream close | `an_http1_agent_that_hangs_up_while_its_request_waits_cancels_the_provider_request` (FIN and RST, against an HTTP/2 and an HTTP/1.1 upstream), `an_h2_agent_that_leaves_while_its_request_waits_cancels_the_provider_request` (FIN and stream reset, likewise) |
| Whole HTTP/1 request, then the agent half-closes (sends nothing more, keeps reading) | Nothing: the proxy cannot tell a half-close from a hang-up (`half_close` is off, #68), so the request is not forwarded, the agent gets an empty reply, and it is not counted yet (#50) | `an_http1_agent_that_half_closes_after_a_whole_request_gets_an_empty_reply_and_nothing_is_captured` |
| Whole request, no answer (upstream unreachable or the request failed) | Nothing: no provider said anything and the agent did nothing a capture could show | `an_unanswered_exchange_is_not_captured` (HTTP/1.1 and HTTP/2 agents) |

A request counts as cut when its body fails, or when it is dropped short of its end after the
upstream client started reading it and the agent went away (the server dropped `forward`): an
HTTP/1.1 upstream client drops the body without reading it to the error, so the failure alone would
miss an HTTP/2 agent's cut. A body whose end passed is never counted as cut, nor one the upstream
client dropped after the upstream request failed, nor one it never started reading: an HTTP/1.1
body is not known to be whole until it is read, so a body the agent sent whole and then left would
otherwise be stored as an empty cut.

Not captured in any case: headers, the query string, request bytes that arrive after the response
ended (the capture is already stored), and an exchange still waiting: a provider that never answers
an agent that keeps its connection open holds the exchange as long as it did before #58, with no
timeout added and nothing stored. A capture with status `NO_RESPONSE` cannot be written as a v1
receipt (status `100..=599`, docs/receipt.md), so once a writer exists it refuses it like any other
capture the format cannot encode (#46, #50). The unit tests in `capture.rs` check that whichever side
finishes first, a cut exchange is stored once
(`a_cut_request_never_answered_is_stored_once_whichever_side_finishes_first`,
`a_request_dropped_short_after_the_agent_went_away_is_stored_once_as_cut`,
`a_request_the_upstream_never_read_is_not_cut_by_the_agent_going_away`,
`an_answer_before_the_request_ends_keeps_its_prefix_and_a_later_cut_stores_nothing_more`,
`a_request_dropped_short_after_the_response_started_keeps_its_prefix_with_the_answer`), and that a
body whose end passed is not cut by its drop (`a_request_whose_end_passed_is_never_cut_by_its_drop`).

## Assets and trust

| What | Where | Who must not get it |
| --- | --- | --- |
| API key | the agent's request headers, the proxy's memory | everyone but the provider; never in a capture, log, receipt or proof |
| User's signing key | a key file readable only by its owner, in a directory only they can write (`docs/signing-key.md`) | everyone but the user |
| Captured bodies and per-part salts | the user's machine | whoever the user does not disclose them to |
| The notary's signing key | the notary (a verifier allowlists which notaries it trusts, #15) | the user |

Trusted, and stated so the trust can be checked: the verifier's own code and its list of trusted
user keys and notaries; the set of TLS roots the verifier fixes; SHA-256 and Ed25519; for a provider
proof, that the notary does not collude with the user
([the notary](#a-notary-that-colludes-with-the-user)).

## Attackers

### A user who forges or alters a response

**Can do.** The user holds the signing key and runs the proxy. They can edit a capture before signing,
patch the proxy, sign bytes no provider ever sent, or edit a receipt after signing.

**Claimed.** A receipt alone shows only "the holder of this key signed these bytes"; it does not stop a
user who forges before signing, and does not claim to. Editing after signing is stopped. Forging what
the provider said is stopped only by a provider proof.

**Stopped by.**

- Editing after signing: the signature covers the body, and the body holds a salted, domain-separated
  commitment to each part (receipt spec, "signature" and "part.commitment"). Tests in #46:
  `a_receipt_that_is_not_exactly_the_example_is_rejected` (flipping any bit of the example fails),
  `a_disclosed_part_matches_its_commitment_and_a_changed_one_does_not`. #4's "done when" adds the
  capture-to-signature test; #26 adds property tests.
- Forging before signing: the provider proof. The user does not hold the TLS session keys during the
  session, so they cannot produce authenticated response bytes the server did not send. Not yet: #13
  (one response), #14 (streamed), and the binding of proof to receipt, #51.
- Pairing a real proof with an edited receipt, or with another exchange's receipt: the proven bytes
  must match the receipt's commitments and the proof must be inside the signed body. Not yet: #51.

### A user who alters a request, or its timing

**Can do.** Show a different prompt than the one sent; claim the exchange happened earlier or later,
or took longer, than it did.

**Claimed.** The request body is committed in the receipt like the response (whole bodies as part
kinds 1 and 2, or, in a v3 receipt, as the system prompt, message, tool call and tool result parts
3 to 6). With a provider proof, the sent bytes are proven too, since the TLS transcript has both
directions. Time is the signer's claim until a notary attests it.

**Stopped by.**

- The request: the same signature and commitments as the response; with a proof, the match between
  the proven sent bytes and the request commitment. Not yet: #51.
- Timing: `started_ns` and `elapsed_ns` come from the proxy's injected clock
  (`capture_timing_comes_from_the_injected_clock`), which an honest proxy reads correctly and a
  dishonest user can set to anything. The receipt spec says so ("the time is the signer's claim until
  the provider proof binds it"). Binding `started_ns` to the notary's attested session time: not yet,
  #51. `elapsed_ns` stays the signer's claim; nothing proposed proves it.

### A user who drops inconvenient exchanges

**Can do.** Delete the receipt of an exchange that looks bad, keep the rest. Or fill the capture store
so later exchanges are refused.

**Claimed.** A refusal by a full store is counted, so it is not silent inside the proxy. An exchange
whose upstream never answers a request the agent sent whole, a request an agent half-closed after
sending it whole (not forwarded, #68), and (with #46) a capture the writer refuses, are not counted
today; #50 is asked to count them. A cut request that got no answer is
captured (#58). Across receipts, a dropped chained (v2 or v3) receipt shows to a verifier given the
run (sequence and prev link); a v1 receipt stands alone. Damaging the newest receipt instead of
deleting it shows the same way: a restarted proxy skips a receipt that does not verify and the next
one carries the next sequence, so the gap stays ([receipt.md](receipt.md#restart-after-a-crash)).

**Stopped by.**

- The capture store refuses rather than drops: when a capture does not fit it keeps the old ones and
  refuses everything until the next take, so a batch is always `[held run][gap of N]` and `N` is
  `Taken::refused_after` (`crates/reseetz-server/src/capture.rs`). Tests:
  `once_refusing_the_store_stays_closed_so_the_gap_is_always_at_the_end`,
  `the_gap_is_reported_after_the_batch_it_follows`,
  `a_refusal_racing_a_take_is_counted_in_exactly_one_batch`,
  `the_count_limit_refuses_the_newest_and_keeps_the_oldest`, and
  `a_store_at_the_minimum_still_takes_the_largest_capture` (one large exchange cannot close the
  store). A refusal still reaches the agent and provider unchanged
  (`a_refused_exchange_is_not_logged_as_captured`) and logs counts only
  (`a_refusal_logs_counts_and_nothing_of_the_exchange`).
- The gap reaching a verifier, and a deleted receipt showing: v2 receipts chain by sequence
  number, the previous receipt's hash and a refusal count inside the signed body (#50), and
  `verify_chain` / `reseetz verify --chain` report a missing, repeated or reordered receipt and
  each recorded gap. Tests: `chain_verification_reports_a_dropped_receipt_as_missing`,
  `chain_verification_reports_swapped_receipts_as_out_of_order`,
  `chain_verification_reports_a_replayed_receipt_as_repeated`,
  `chain_verification_reports_a_refused_gap_without_invalidating` (receipt crate) and
  `verify_chain_reports_a_missing_receipt_and_exits_nonzero` (CLI). A v1 receipt stands alone.
- A truncated exchange is meant to be flagged, not hidden: `Capture::truncated` and receipt flag
  bit 0. Tested: #46's `truncated-exchange.hex` example covers the encoding of the flag, and
  `tests/proxy.rs` the proxy setting it: a response past the capture limit, a request past it, a
  response cut mid-stream, a response shorter than its `content-length` and a request cut mid-body
  are flagged, and a body exactly at the limit is not (#55). A request cut before an early answer
  keeps the prefix received, and a cut request the provider never answers is captured with its
  prefix and status `NO_RESPONSE` (#58; see
  [What is and is not captured](#what-is-and-is-not-captured-when-an-exchange-is-cut)).
- Not stopped even after #50: a user who starts a new chain, uses a second key, or sends requests
  without reseetz. See [What is not shown](#what-a-receipt-and-a-proof-do-not-show). A notary that
  keeps its own log per key (#15) could narrow this for proven exchanges; that is a design option, not
  a claim.

### A notary that colludes with the user

**Can do.** A notary that shares its half of the session secrets with the user, or signs a transcript
it never saw, lets the user forge a response that verifies.

**Claimed.** Nothing: the proof is exactly as strong as the notary's honesty. This is the trust
assumption of MPC-TLS, stated in the survey (#41).

**Stopped by.**

- Choice of notary (#15): the verifier, not the user, decides which notaries it accepts. A notary the
  user runs proves nothing to a reviewer. The recommended notary is mek's server, which also checks the
  receipt (#25); a reseetz-run service is the compatible open-source option.
- The notary's identity (host and public key) is a field of the receipt spec (`docs/receipt.md`, "The
  notary's identity"), and `reseetz_receipt::NotaryIdentity` encodes and parses it strictly, so a
  verifier rejects a proof from a notary it does not list
  (`a_notary_identity_round_trips_and_refuses_what_is_out_of_range`). The proof itself is #51.
- Several notaries per session reduce the risk; not planned. TLSNotary's proxy mode swaps this
  assumption for "the network path between verifier and provider is honest", which is weaker against a
  user who controls their network ([network attacker](#a-network-attacker)).

### A provider that denies having sent a response

**Can do.** Say "we never sent that".

**Claimed.** A proof shows that a TLS server holding a valid certificate for the provider's host sent
these bytes, in a session a trusted notary took part in. That is evidence against the denial, not
non-repudiation: TLS records are authenticated with keys both ends share, so the provider can answer
that the notary and the user colluded. Only a signature by the provider would remove that answer, and
no provider offers one to API customers today (survey, "Provider's own attestation").

**Stopped by.**

- The server's identity: the proof verifies the certificate chain against roots the verifier fixes,
  at the notary's attested time, and the server name must be the receipt's upstream host. Not yet:
  #51.
- A later provider signature: #41 recommends a slot for a proof kind, but #46's receipt format has
  no optional fields, and the proof ships as a new receipt version. Until #41 and #46 are settled
  this is a plan, not a property.

### A verifier (mek's server) that is lied to

**Can do.** Be handed a malformed, truncated, oversized or downgraded receipt; a receipt from an
unknown key; a receipt with no proof; a receipt for one change attached to another; a disclosure that
does not match its commitment.

**Claimed.** The verifier accepts only what it can fully check, offline, and says which rule failed.

**Stopped by.**

- The rejection list of the receipt spec ("What a verifier must reject"): a strict CBOR profile, exact
  key sets, the signature checked before the body is decoded, unknown versions rejected, a missing
  proof rejected when the caller requires one (rule 9). Tests in #46:
  `rejections_the_spec_lists_for_the_encoding`, `rejections_the_spec_lists_for_the_fields`,
  `each_example_is_the_one_encoding_of_its_capture`. Not yet: the library (#7), `reseetz verify`
  (#8), version rules and golden files (#9), fuzz targets (#10), mek's entry point (#25).
- Trust in the signer is the verifier's policy, never the receipt's: a valid signature by an unknown
  key proves nothing about who it is (receipt spec, "signer").
- A receipt moved to another change: not yet, #24.
- A disclosure that does not match: rule 8 of the spec. Redaction that tries to forge — changing a
  disclosed part's content, salt or kind, moving or swapping disclosures, omitting a part and
  claiming fabricated content, editing the signed body under the old signature, breaking a chain
  with an edited copy, or changing any single bit — fails verification: tests
  `replace_content_salt_and_kind_fail_verification`,
  `reorder_moved_and_swapped_disclosures_fail_verification`,
  `swapping_disclosures_of_identical_content_parts_fails`,
  `hide_omitted_disclosure_parses_but_a_fabricated_claim_fails`,
  `hide_edited_body_with_reused_signature_fails_parse`, `redacted_copy_breaks_chain_link` and
  `any_single_bit_change_fails_parse` (#19).

### Someone who steals the user's key

**Can do.** Sign any receipt as the user, with any `started_ns`. With an API account of their own,
they can also make real provider calls and get real proofs, because a proof shows which server
answered, not whose API key paid for it.

**Claimed.** Making the key hard to steal, and a way to stop it counting.

**Stopped by.**

- The key file is created owner-only, all or nothing (hidden temp file with `O_EXCL`, fsync, hard link
  to the final name, fsync of the directory) and never replaced. Its directory is created 0700.
  Tested: `reseetz-tls` `userkey` tests (`a_new_key_is_owner_only_and_loads_back`,
  `a_second_create_refuses_and_leaves_the_key_alone`, `a_new_key_directory_is_owner_only`,
  `a_leftover_temp_file_says_how_to_recover_and_is_never_trusted`).
- Loading refuses a key that is not ours or that group or others can access, a symlink, a key in a
  directory that is not ours or that group or others can write, and does it all on one open handle (no
  check-then-reopen gap). Tested: `a_group_or_world_readable_key_is_refused_without_being_read`,
  `a_group_or_world_writable_directory_refuses_create_and_load`, `a_symlinked_key_file_is_refused`.
- The private bytes are held in `zeroize::Zeroizing` buffers, wiped on drop, and never in an error, a
  `Debug` or a log line. Not covered: ring's own copy of the key inside `Ed25519KeyPair` during
  generation and signing, and swap or core dumps; a user whose account or root is compromised loses the
  key regardless.
- Rotation adds a new key (`docs/signing-key.md`); the spec carries the signer in each receipt, so
  rotation needs no format change.
- Revocation: not in the v1 format ("No revocation or expiry"). Not yet: #52, which proposes
  accepting a revoked key's receipt only with a notary-attested time before the revocation.

### A network attacker

**Can do.** Between the proxy and the provider: read, drop, delay, cut or replay traffic, or present
a certificate of its own. Between the agent and the proxy: the same, if the agent reaches the proxy
over a network rather than loopback. Between the prover and the notary: tamper with the MPC protocol.

**Claimed.** Between the proxy and the provider, the API key does not cross the network in the clear,
and an attacker cannot inject bytes that verify as the provider's. Between the agent and the proxy,
the key crosses a network only under TLS: see the first item below. A cut exchange is flagged
(tested, #55).

**Stopped by.**

- Plaintext between the agent and the proxy only on loopback: `proxy::router` returns a `ProxyApp`
  that only `serve_proxy` accepts (`serve` does not compile with it), and `serve_proxy` refuses a
  listener bound to a non-loopback address (`0.0.0.0` and `[::]` included) unless TLS is configured.
  The error names the address and the two fixes (`plaintext_on_a_non_loopback_address_is_refused`,
  `a_routable_address_is_refused_and_named`, `loopback_is_decided_on_the_address`). Loopback without
  TLS and a non-loopback address with TLS both start (`plaintext_on_loopback_starts`,
  `tls_on_a_non_loopback_address_starts`). The check is on the bound address, not a hostname, and has
  no override. `reseetz proxy` (#5) inherits this because it must call `serve_proxy`. Host-level
  forwarding the operator sets up (DNAT with `route_localnet`, a `socat` or `ssh -R` relay) can expose
  a loopback listener; that is outside the check.
- TLS to the provider, on rustls with `ring`. Plain `http` only to a loopback host
  (`plain_http_is_for_loopback_only`); credentials in a base URL refused
  (`userinfo_is_refused_and_never_echoed`).
- A request cannot be steered to another host:
  `an_absolute_form_uri_to_another_host_still_goes_to_the_upstream`,
  `a_host_header_naming_another_host_is_ignored`, `a_double_slash_path_is_a_path_not_a_host`,
  `an_at_sign_in_the_path_is_a_path_not_userinfo`.
- Dropping and delaying: an unanswered exchange whose request came whole is not captured, since no
  provider said anything (`an_unanswered_exchange_is_not_captured`,
  `a_silent_upstream_is_a_bad_gateway_within_the_handshake_timeout`). It is also not counted, so it
  leaves no gap a reader can see; #50 is asked to count it. A body cut mid-stream is captured with
  `truncated` set (`a_response_cut_mid_stream_is_flagged_and_keeps_what_passed`, #55), and so is a
  cut request that got no answer, with status `NO_RESPONSE`, from an HTTP/1.1 or an HTTP/2 agent
  (`a_cut_request_the_provider_never_answers_is_captured_with_its_prefix`,
  `an_h2_agent_cut_before_the_upstream_answers_is_captured_with_its_prefix`, #58).
- Injected bytes: TLS record authentication, and under MPC-TLS the notary's share of the keys.
- TLS 1.2: TLSNotary proves only TLS 1.2 sessions today, and api.anthropic.com accepts both 1.2 and
  1.3 (probe in #41). Forcing 1.2 for a proven session is a downgrade, recorded as a cost; #42 tracks
  re-probing and the cipher suite.
- The prover-notary channel: authenticated by the notary protocol itself; to be checked in #15 when the
  notary is chosen.

### A malicious upstream or a man-in-the-middle proxy

**Can do.** The upstream is configuration: `Upstream::new` takes any `https` base URL (a gateway, a
corporate proxy), and `reseetz_tls::ClientOptions` can trust extra roots or, with `Trust::Insecure`,
none. A user, or a TLS-intercepting proxy on their network, can answer in the provider's place, and a
v1 receipt does not record which host answered (`capture.rs` keeps the path only).

**Claimed.** Without a proof, nothing: a receipt shows what the proxy captured from whatever upstream
it was given. With a proof, a stand-in server fails, because it has no certificate for the provider's
host that chains to the verifier's roots.

**Stopped by.**

- The proxy passes bytes through unchanged, so it cannot itself be the man in the middle:
  `recorded_stream_passes_through_byte_for_byte_over_http1`,
  `recorded_stream_passes_through_byte_for_byte_over_h2c`,
  `error_status_headers_and_body_pass_through`,
  `hop_by_hop_headers_stop_at_the_proxy_both_ways`.
- The verifier checks the proof's certificate against its own fixed roots, never the prover's trust
  store, and requires the server name to be the receipt's upstream host and a listed provider. Not
  yet: #51 (it also records the upstream host in the receipt).

## What a receipt and a proof do not show

- **Headers and the query string.** The capture drops every header and the query
  (`capture.rs`, module comment), so a receipt does not show, for example, an `anthropic-beta` header
  or a `?beta=true` query that can change what the provider does.
- **That the model's answer was right**, safe, or what the user wanted. reseetz shows what was said.
- **Which model produced it.** The response names a model; the proof shows the provider's server sent
  that name, not which weights ran.
- **That the prompt was complete.** One exchange's request body is committed whole, but content the
  request points to by reference (an uploaded file id, server-side state) is not in it, and the agent's
  own context before the request is not shown at all.
- **That nothing was cherry-picked across sessions.** Even with chained receipts (#50), a user can run
  the same prompt many times, in several chains or under several keys, and show only the run they
  like.
- **That the user made no other requests elsewhere**: without reseetz, with another key, from another
  machine, or to another provider.
- **Anything about the user's identity beyond possession of the key.** Who holds a key is the
  verifier's policy (#3, #25). A proof does not show whose API account paid for the call.
- **Exact timing.** `started_ns` is the signer's claim until a notary binds it (#51); `elapsed_ns`
  is always the signer's claim.
- **Redaction limits.** A redacted part is hidden but not erased from the record: the spec keeps method,
  path, status, times and flags in the clear, and that a part exists, its kind and its position are
  visible. In a TLS proof the transcript's length is visible, and whether the length of a hidden range
  is too depends on the commitment scheme; #18 has to check it. Redaction is only as good as what erk
  marks (#17): [erk.md](erk.md) says which texts erk is given, which repeats of a found value are hidden too,
  and what stays possible. A receipt whose path holds a secret cannot be redacted, only withheld. That no
  output of the proxy or of a redaction holds a secret erk found is tested with generated exchanges
  (`no_output_holds_a_secret_of_a_generated_exchange`). A redacted receipt verifies only if the hidden parts were committed before hiding:
  forging by replacing, reordering or hiding a part fails verification
  (`replace_content_salt_and_kind_fail_verification`,
  `reorder_moved_and_swapped_disclosures_fail_verification`,
  `swapping_disclosures_of_identical_content_parts_fails`,
  `hide_omitted_disclosure_parses_but_a_fabricated_claim_fails`,
  `hide_edited_body_with_reused_signature_fails_parse`, `redacted_copy_breaks_chain_link`) (#19).
  Proof survival under redaction is #18.
- **That the API key was valid or the account in good standing.** An error response (for example 401
  or 429) is captured with its status like any other (`an_error_response_is_captured_with_its_status`).

## Keeping this page true

A change that adds an attacker, a claim or a stopping test updates this page in the same PR. When an
issue named here closes, its "not yet" line becomes the name of the test that closed it. The TLA+ model
of the protocol (#28) takes its invariants from `AGENTS.md`, not from this page; its attacker should be
checked against the attackers listed here.
