# Provider proofs: ways to show a provider returned a response

Research for [issue #11](https://github.com/tinkworks/reseetz/issues/11). Written 2026-12-15; every link was
accessed that day unless a row says otherwise. The project tracks fast-moving young software: re-check
versions before building on any of it. "Not verified" marks what a source did not state and I could not
confirm.

## The question

reseetz keeps a receipt for each call to a model provider (first the Anthropic Messages API). The client
signs the capture, which shows who submitted it. That does not show the provider said it: the user holds
the key and could write any response and sign it. A provider proof closes that gap. A reviewer, or mek's
server, checks offline that these response bytes came from the provider's TLS endpoint, with the API key
and any redacted parts hidden.

Needs, from `AGENTS.md`:

- The API key never leaves the machine and is never revealed by a proof.
- Redaction (selective disclosure) cannot forge: hidden parts are committed to first.
- The verifier is offline and deterministic, and takes untrusted input.
- Responses are long streams (server-sent events, SSE), and the proxy must not change them.
- Receipts are small and versioned.

The adversary is the user (or the agent) who wants to fake or edit a model response. The provider is
honest but takes no part.

## Summary

| Approach | Trust | Who runs the notary or witness | TLS 1.3 | Long SSE | License | Maturity | Cost per request |
| --- | --- | --- | --- | --- | --- | --- | --- |
| TLSNotary, MPC mode | Notary does not collude with the prover | Any party the verifier trusts: a service, or mek | Not yet; next-release priority | Chunked bodies parsed since alpha.15; no size limit stated | Apache-2.0 or MIT | Pre-1.0 (v0.1.0-beta.1, 14 Nov 2026) | 3.43 s on fiber, 13.35 s on cable; about 30 MB upload; per session (TLSNotary's figures, Beta.1 post) |
| TLSNotary, proxy mode | Network path between verifier and server is honest | The verifier | Not yet | As above | Apache-2.0 or MIT | Same, mode added in alpha.15 (21 May 2026) | 0.83 s on fiber, 1.30 s on cable (Beta.1 post) |
| Reclaim (attestor) | Attestor does not collude with the prover | Reclaim's network, or self-hosted | Yes (TLS 1.2 and 1.3) | Not verified for streams; paper reports 1200 kB responses | AGPL-3.0 (attestor-core) | Production in Reclaim's apps | 2-4 s on a phone (Reclaim); eprint summary: 1200 kB in 7.28 s; not reproduced |
| DECO | Verifier in a 3-party handshake | The verifier | Not verified | Not verified | Academic; no repository found | Paper; licensed by Chainlink per secondary sources | Not published in anything I read; not checked (paper not read) |
| Opacity | TLSNotary-style MPC plus SGX notary plus slashing | Opacity's network | Not verified | Not verified | Not verified | Network product | Not published; not checked (inherits TLSNotary's MPC cost plus enclave and on-chain steps; unmeasured) |
| zkPass | Witness (proxy) with MPC as a fallback | zkPass | Not verified | Not verified | Not verified | Production, identity focus | Not published; not checked |
| Pluto (TEE mode) | TEE hardware vendor and the notary's build | Pluto, or self-hosted | Not verified | Not verified | Apache-2.0 (web-prover) | Production; also MPC and "Origo" modes | Not published in the posts I read; TEE mode is described as low latency, no figure; not checked |
| Plain TEE attestation (own or hosted proxy) | Hardware vendor and the code measured | Anyone with a TEE | Whatever the proxy's TLS stack does | Natural: a normal streaming proxy | Varies | Mature building blocks | Near zero extra latency for one proxied request; no figure sourced; not checked |
| Provider's own signature | The provider | The provider | Not applicable | Not applicable | Not applicable | Not offered to API customers | None (nothing to measure) |

## Options in detail

### TLSNotary (MPC-TLS with a notary)

- **How it works.** The prover and a notary run the TLS handshake and record encryption jointly in
  multi-party computation, so neither holds the session keys alone. The notary signs commitments to the
  transcript and to the server identity. The prover then discloses parts of the transcript and hides
  others, and the verifier checks the rest ([intro](https://tlsnotary.org/docs/intro)).
- **Trust.** The verifier trusts the notary not to collude with the prover; requiring signatures from
  several notaries reduces that. The API key stays on the prover and a redacted part stays hidden
  (same page). The post on [proxy mode](https://tlsnotary.org/blog/2026/05/10/blog-proxy-mode/) calls MPC
  the "strongest trust model" and recommends it for adversarial provers: this is our case.
- **Who runs the notary.** Anyone; the verifier picks. For reseetz that could be mek, which already checks
  that reseetz "was in the pipe". Not verified: whether a notary can be embedded as a library in an
  existing server rather than run as a separate service (the repository does ship a verifier crate; I
  did not read it).
- **Cost.** From [Beta.1 performance](https://tlsnotary.org/blog/beta1-performance-next-steps/) (14 Nov 2026;
  1 KB request, 2 KB response; Azure 8 vCPU): MPC 13.35 s on a cable link and 3.43 s on fiber; proxy mode
  1.30 s and 0.83 s. About 30 MB of garbled-circuit material is uploaded before the handshake, so a
  5 Mbps link spends about 52 s on it ([proxy-mode post](https://tlsnotary.org/blog/2026/05/10/blog-proxy-mode/),
  [alpha.14 post](https://tlsnotary.org/blog/2026/01/19/alpha14-performance/)). The MPC handshake takes about 40
  rounds, so a 200 ms RTT gives 13.3 s (proxy 6.2 s). Browser (WASM) is slower. These are per session, and
  reseetz would need one session per model call, or a session reused for several calls (not verified
  that a session can carry many HTTP requests; not benchmarked).
- **TLS 1.3.** Not supported: the docs say "TLS 1.2 is currently supported. TLS 1.3 is on the roadmap",
  and the Beta.1 post names TLS 1.3 "the priority for the next release". None of the last four release
  notes mention it ([releases](https://github.com/tlsnotary/tlsn/releases)). The server accepts TLS 1.2, so this is
  usable as a stopgap (probe of 2026-12-15, see "Not checked").
- **Streaming.** Alpha.15 parses chunked HTTP responses into byte ranges, and Beta.1 makes session end
  clean or an error when a peer disconnects. No size limit is stated: alpha.13 says selective disclosure
  works at "the order of megabytes today", and Beta.1 says that with ciphertext commitments much larger
  data is possible when selective disclosure is not needed
  ([alpha.13 release notes](https://github.com/tlsnotary/tlsn/releases) for the first claim;
  [Beta.1 post](https://tlsnotary.org/blog/beta1-performance-next-steps/) for the second). A long SSE reply is one chunked response
  that grows over time; nothing I read says whether the prover can commit to it incrementally or
  only after it ends. Not verified.
- **License.** Apache-2.0 or MIT ([repository](https://github.com/tlsnotary/tlsn)). Same as reseetz.
- **Maturity.** Rust. 458 stars. Releases are `0.1.0` alphas and one beta. The README says to "expect bugs
  and regular major breaking changes" and that it should not be used in production. An older tool in the
  family, PageSigner, was archived after a security vulnerability
  ([intro](https://tlsnotary.org/docs/intro)). I did not find named production users.

### TLSNotary proxy mode

The verifier connects to the server and forwards the prover's encrypted traffic; no MPC. The prover later
reveals keys for the parts it opens. Trust moves from "the notary does not collude" to "the network path
between the verifier and the server is honest", and the docs call that a weaker assumption
([intro](https://tlsnotary.org/docs/intro)). The post warns that data-center verifiers may be blocked by
servers, which matters for a model API less than for a bank site. For reseetz the attack to think about
is a user who sits on the path to the provider (for example a user on a corporate network with a
TLS-intercepting proxy, or a user with a valid certificate for a provider-looking host). Not analyzed in
depth: the earlier proxy-mode announcement holds the detailed analysis and I did not read it. Cost is
far lower (see above). Same TLS 1.2 limit and license.

### Reclaim Protocol and the proxy/attestor design

- **How it works.** A proxy "attestor" sits between the user and the website, witnesses the encrypted
  request and response, and signs the pair. The user proves claims about the decrypted content with a
  zero-knowledge proof, or reveals blocks directly
  ([attestor-core](https://github.com/reclaimprotocol/attestor-core),
  [claim creation](https://github.com/reclaimprotocol/attestor-core/blob/main/docs/claim-creation.md),
  [Proxying Is Enough](https://blog.reclaimprotocol.org/posts/proxying-is-enough), May 2024).
- **Trust.** The attestor is honest and does not collude with the user. The 2024 post's analysis assumes an
  honest proxy and does not discuss a dishonest one. A 2026 paper,
  [eprint 2026/2187](https://eprint.iacr.org/2026/2187) (the PDF returned 403, so I read only search
  summaries), claims a formal (UC) security proof for a newer "Distributed-AEAD" design; not verified.
- **Who runs it.** Reclaim's network, or self-hosted.
- **Cost.** (Per attested session.) Reclaim reports 2-4 s on a phone; the eprint summary claims 1200 kB in 7.28 s and up to 25 kB
  in about 3 s on a lower-mid-range phone. Those are the authors' figures; not reproduced.
- **TLS 1.3.** Yes: the attestor's TLS library implements 1.2 and 1.3, with AES-128-GCM, AES-256-GCM and
  ChaCha20-Poly1305 (npm package `@reclaimprotocol/tls`, via search summary). Its default redaction needs
  TLS 1.3 key update, which "poor TLS 1.3 implementations" may not support.
- **Streaming.** Not verified. The eprint summary says cost scales with response size, which suggests long
  responses are possible.
- **License.** AGPL-3.0 for attestor-core. Reclaim's repository has 86 stars and an empty Releases page
  (not verified: other repositories). AGPL is incompatible with reseetz's Apache-2.0/MIT unless we only
  run it as a separate service; linking it is not an option.
- **Maturity.** Deployed in Reclaim's apps. A blog post says 889 community data sources (secondary
  source, not verified).

### DECO, Opacity, zkPass

- **DECO** is the academic protocol (Cornell; licensed to Chainlink per secondary sources) behind most
  MPC-based zkTLS. It is a three-party handshake in which the verifier takes part. I found no open
  implementation to adopt. Cost per request: not published in the summaries I read; not checked (the
  paper was not read). Not evaluated beyond secondary summaries
  ([Stanford Blockchain Review](https://review.stanfordblockchain.xyz/p/74-cryptography-research-spotlight)).
- **Opacity** builds MPC-TLS on TLSNotary, requires the notary to run in an SGX enclave, picks the notary
  at random and slashes misbehavior on-chain ([Shoal Research](https://www.shoal.gg/p/zktls-verifiable-data-composability)).
  Its token and chain are not needed for reseetz. I found no repository or license. Cost per request: not
  published in the sources I read; not checked.
- **zkPass** started as MPC and now runs a proxy witness model in production with MPC as backup; it
  targets identity data. Cost per request: not published in the sources I read; not checked (summary of [Medium](https://medium.com/zkpass/zktls-the-cornerstone-of-verifiable-internet-da8609a32754)
  and search results). No repository or license found.

All three are tied to blockchain verification or hosted networks and give nothing a self-hosted,
offline, Apache-2.0/MIT project can take on without TLSNotary or a rewrite. Not examined further.

### Pluto

Pluto's open-source `web-prover` (Rust, Apache-2.0) has client, notary and proof crates, and supports MPC,
"Origo" and TEE proof modes; the default path is a Pluto-hosted notary and JavaScript SDK
([search result for the GitHub organization](https://github.com/pluto/legacy-web-prover),
[TEE mode post](https://pluto.xyz/blog/web-proof-techniques-tee-mode), January 2025). TLS 1.3 support: not
verified. The most recent activity in what I read dates from 2025; not verified that the project is
still maintained. Cost per request: no figure in the posts I read; not checked. Its own post calls TEE mode a stop-gap for low latency while it invests in client-side
ZK proving.

### TEE-based attestation

A proxy runs inside a trusted execution environment (Intel TDX or SGX, AMD SEV-SNP, AWS Nitro Enclaves,
Google Confidential Space). It terminates TLS to the provider, so the TEE sees plaintext, and signs the
response with a key bound to a hardware attestation of the measured code. The verifier checks the
vendor's attestation chain and the code measurement
([Pluto's description](https://pluto.xyz/blog/web-proof-techniques-tee-mode)).

- **Trust.** The hardware vendor, no physical or side-channel break, and the code measured. Unlike
  TLSNotary, no cryptographic assumption protects us from the party running the host if the TEE is
  broken. Importantly, the TEE would hold the API key, which breaks the property "the API key never
  leaves the machine" unless the TEE is the user's own machine. That is the main reason it fits
  reseetz poorly as the primary design.
- **Who runs it.** Anyone; the verifier must trust the measured build (reproducible builds help).
- **Cost.** One proxied request: near-zero overhead; no figures sourced.
- **TLS 1.3 and streaming.** Both come from the proxy's ordinary TLS stack; SSE passes through as in any
  streaming proxy. This is the strongest on these two criteria.
- **License.** The pieces vary; not a single product.
- **Maturity.** Mature hardware and attestation, but the verifier must follow vendor certificate chains
  and revocation, which conflicts with "no network" unless the chain is carried in the receipt (it can
  be; not designed here).

### Provider's own attestation

As of 2026-12-15 I found no signature on Anthropic Messages API responses that a third party can verify:

- A [feature request](https://github.com/anthropics/claude-code/issues/109484) for signed API responses was
  closed as "not planned" by a stale bot on 2026-12-14 with no Anthropic comment. It also notes the
  existing thinking-block signatures are verifiable only by Anthropic and cover only thinking blocks.
- Anthropic's [provable inference post](https://www.anthropic.com/research/provable-inference) (2 Nov 2026)
  describes FlashProve, a research prototype of zkSNARK proofs that a committed model produced given
  tokens: integer model, greedy decoding, 1,024-token context, about 19 MB proofs, and the post does not
  say API customers receive anything. Anthropic's
  [roadmap updates](https://www.anthropic.com/responsible-scaling-policy/updates) say it signs its internal
  inference traffic; whether any of that is customer-verifiable is not stated. Third-party summaries say
  signing of text outputs is on all first-party production deployments; I could not confirm that
  against an Anthropic page and it is internal in any case.
- Services that sign outputs after receiving them (for example CertNode) prove only that they saw the
  output, not that the provider produced it.

If a provider signature appears it would be the best proof (small, offline, streaming-friendly, no TLS
subtleties). The receipt should leave a slot for it. Today it cannot be the plan.

## Fit with reseetz

| Need | MPC-TLS (TLSNotary) | Proxy mode | Reclaim attestor | TEE proxy | Provider signature |
| --- | --- | --- | --- | --- | --- |
| Key stays local and hidden | Yes | Yes (the verifier sees ciphertext only) | Yes | No, the TEE holds it | Yes |
| Resists a hostile user | Yes, if notary honest | Weaker: path assumption | If attestor honest | If TEE holds | Yes |
| TLS 1.3 today | No | No | Yes | Yes | n/a |
| Long SSE | Unclear | Unclear | Unclear | Yes | n/a |
| Selective disclosure for erk | Built in (commitments) | Built in | ZK or direct reveal | Signed plaintext; redaction needs our own commitments | n/a |
| License compatible | Yes | Yes | No (AGPL) | Varies | n/a |
| Offline deterministic verify | Yes | Yes | Needs a check of attestor signature; fine | Needs vendor chain in the receipt | Yes |
| Available now | Not for TLS 1.3 | Not for TLS 1.3 | Yes, with license cost | Yes | No |

## Recommendation

**Build the provider proof on TLSNotary, with mek's server (or a reseetz-run notary) as the notary, using
MPC mode as the default and proxy mode as an optional faster profile.** Put the proof in a versioned
slot of the receipt that holds a "proof kind" tag, so a provider signature, or another scheme, can be
added later without a new receipt format.

Reasons:

1. It meets the two hardest rules together: the key stays on the machine and out of the proof, and a
   hostile user cannot forge a response unless the notary colludes. The notary can be mek, which the
   platform already trusts to check that reseetz was used properly. The Reclaim attestor rates the same
   on both rules in the table above (key stays local; safe if the attestor is honest), so trust does not
   separate them. Reclaim is ruled out by its AGPL-3.0 license (the "License compatible" row), not by
   trust; it stays the first fallback.
   TLSNotary's proxy mode weakens the second rule; TEE designs break the first.
2. It matches the license (Apache-2.0 or MIT) and the language (Rust), and the verifier is a library we can
   call offline and deterministically. Selective disclosure with commitments is native, which is what
   erk integration needs (milestone 4).
3. It is an active open implementation: four releases in about 13 months (alpha.13, 15 Oct 2025;
   alpha.14, 14 Jan 2026; alpha.15, 21 May 2026; beta.1, 14 Nov 2026; dates from the
   [releases API](https://github.com/tlsnotary/tlsn/releases)), and a stated TLS 1.3 priority. A
   release roughly every four months is steady, not fast.

What this costs, stated plainly:

- **TLS 1.3 is the blocker, with a stopgap today.** Until TLSNotary ships it, we can prove only a TLS 1.2
  session. On 2026-12-15 `api.anthropic.com` accepted both TLS 1.2 and TLS 1.3 (command in "Not
  checked"), so the prover can restrict itself to 1.2 now (that downgrade is a security cost to record).
  Re-probe on the day we prototype; if 1.2 is dropped, the prototype waits for TLS 1.3 or falls back to
  a Reclaim-style design. First prototype check: whether TLSNotary supports the suite the server picked
  (ECDHE-ECDSA-AES128-GCM-SHA256).
- **Long SSE is unproven.** The prototype's first test is a multi-minute streamed reply, measuring memory,
  time and whether commitment happens only at the end. If it fails, split a call into bounded sessions
  or commit to ciphertext and disclose later.
- **Cost is high per call:** seconds in MPC mode, much more on slow links, and a 30 MB upload. Reuse a
  session across calls if the protocol allows, or offer proxy mode where the weaker assumption is
  acceptable. Do not publish any of these numbers as reseetz's own; they are TLSNotary's, on its
  harness. Measure ours and put them in [docs/benchmarks.md](../benchmarks.md).
- **Maturity risk.** Breaking changes are expected before 1.0; pin a version and wrap it behind a reseetz
  trait so a change touches one crate.

Fallbacks, in order: (1) a Reclaim-style attestor if TLS 1.3 never arrives in TLSNotary (check the AGPL
fit, or write our own proxy attestor from the published design); (2) a TEE proxy run by the user's own
organization, if the key-custody problem can be answered; (3) provider signatures when offered.

## Not checked

- Cipher suites and certificate types beyond one probe. On 2026-12-15, with OpenSSL 3.0.2,
  `openssl s_client -connect api.anthropic.com:443 -servername api.anthropic.com -tls1_2` negotiated
  TLSv1.2 (ECDHE-ECDSA-AES128-GCM-SHA256) and the same command with `-tls1_3` negotiated TLSv1.3
  (TLS_AES_256_GCM_SHA384); no API key was used. Both versions are accepted today and a client can
  force 1.2. Not checked: other networks, whether this stays so, and whether TLSNotary accepts that suite.
- Whether TLSNotary can carry more than one HTTP request per session, and its memory use and limits for
  a 5-minute SSE stream.
- TLSNotary's security audits, named production users, and the proxy-mode security analysis.
- Whether the TLSNotary notary and verifier can be embedded as libraries in mek's server.
- Pluto, Opacity, zkPass: TLS 1.3, streaming, licenses and current maintenance. DECO: any open implementation.
- Reclaim: current releases, SSE behavior, and whether the 2026 paper's design is the shipped one (the PDF
  returned 403).
- Any cost figure for a TEE proxy, and cloud TEE attestation-chain sizes.
- Reproduction of any benchmark above. All are the projects' own figures, on their hardware.
- Legal and terms-of-service questions: whether Anthropic permits proving sessions from a third-party
  notary, or objects to the extra connections.
- Dates for pages in a different year from the rest are given where I saw them; several secondary articles
  (exchange blogs, aggregators) were used only for orientation, and a claim of a joint
  Anthropic and OpenAI hardware-attestation announcement found in one of them has no support elsewhere.
