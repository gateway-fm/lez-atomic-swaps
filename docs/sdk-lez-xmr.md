# The LEZ/XMR SDK

`lez-xmr-swap-sdk` ([`crates/xmr-swap-sdk`](../crates/xmr-swap-sdk)) is the
Monero pair's protocol layer: the countersigned two-stage agreement, the two
adaptor-session descriptors, the cross-curve DLEQ proof, the shared Monero
address and the recovery of the Monero spend key from both shares. It does no
I/O: it reads no chain, holds no wallet and sends nothing. The Nodes' Monero
actors and effect tools ([`crates/xmr-reference-actor`](../crates/xmr-reference-actor))
build on its types and do the chain work; the Monero RPC boundary is
[`crates/xmr-monero-adapter`](../crates/xmr-monero-adapter).

The protocol it serves, and why it is secp256k1 adaptor signatures plus a
cross-curve DLEQ and not "Ed25519 adaptor signatures", is in
[protocol-design.md](milestone-1/protocol-design.md#xmrlez). One direction
only: the Taker sells LEZ and locks first. The Nodes run it under the
`AcceleratedRegtest` or the `PublicStagenet` profile; on Monero Stagenet
they completed, refunded and punished a swap on 2026-11-21, and the SDK and the
adapter alone ran the Monero leg of the completed swap of
`xmr-reference-actor`'s `examples/full-lifecycle.rs`, with the LEZ escrow
modelled ([Stagenet guide](monero-stagenet-guide.md)). The crate's
[README](../crates/xmr-swap-sdk/README.md) gives the lifecycle and the
recovery cases in short. The crate's own documentation says it "does not claim production
cryptographic acceptance"; the construction has had no third-party review.

Its order departs from the common flow of BTC and ZEC (the Taker authorises, the Maker claims LEZ first); [ADR 0217](architecture/0217-xmr-taker-sells-lez-deviates-from-the-common-flow.md) records that exception.

## What it gives

Paths are under `crates/xmr-swap-sdk/src/`. The named tests are unit tests in
the same file unless stated otherwise; they run in CI under
`cargo test --locked --workspace --all-targets`.

| Area | Public API | Where | Proven by |
| --- | --- | --- | --- |
| Stage A, the agreement | `XmrAgreementBodyV1`, `ValidatedXmrAgreementBodyV1::from_unsigned_wire`, `XmrAgreementV1::from_wire`, `XmrAgreementRecordV1`, `XmrWindowsV1`, `XmrNamedProfileV1`, `XmrSwapDirectionV1` | `agreement_v1.rs` | `unsigned_stage_a_wire_is_the_checked_signed_prefix_and_fails_closed`, `unsigned_stage_a_is_semantically_validated_before_role_signatures_are_attached`, `agreement_mutations_fail_closed_at_their_exact_boundary` |
| The two adaptor sessions | `XmrAgreementV1::{claim_session_descriptor, refund_session_descriptor, claim_partial_context_binding, commit_taker_claim_partial}`, `XmrAdaptorSessionDescriptorV1`, `XmrSessionTranscriptV1` | `agreement_v1.rs` | `adaptor_session_descriptors_reconstruct_exact_contexts_and_fail_closed` |
| Stage B, the activation | `ValidatedXmrActivationBodyV1::from_unsigned_wire`, `XmrActivatedAgreementV1`, `XmrActivationRecordV1` | `agreement_v1.rs` | `unsigned_stage_b_requires_validated_stage_a_and_view_key_before_countersigning`, `unsigned_stage_b_wire_is_the_checked_signed_prefix_and_fails_closed`, `stage_b_activation_and_private_view_key_mutations_fail_closed` |
| The LEZ lock check | `XmrLezInitializePlanV1`, `XmrLezLockCandidateV1`, `XmrValidatedLezLockCandidateV1` | `agreement_v1.rs` | `canonical_stage_b_activation_enables_lez_init_and_candidate_validation`, `lez_lock_candidate_checks_exact_terms_finality_and_funding_cutoff` |
| Cross-curve DLEQ | `CrossCurveScalar::{generate, from_monero_little_endian, adaptor_scalar_big_endian, monero_public_key}`, `CrossCurveDleqProofV1::{prove, verify, verify_scalar, to_wire_bytes, from_wire_bytes}` | `cross_curve.rs` | [`tests/cross_curve_vectors.rs`](../crates/xmr-swap-sdk/tests/cross_curve_vectors.rs): `dleq_vectors_reproduce_and_verify_from_fixed_bytes`, `tampered_proof_and_commitment_are_rejected`, `wrong_point_on_either_curve_is_rejected`, `truncated_and_over_long_encodings_are_rejected`, `trailing_proof_bytes_are_rejected`, `non_minimal_inner_proof_encoding_is_rejected`, `alternate_generators_are_the_published_nums_points`, `proofs_interoperate_with_the_eigenwallet_parameters`, `archived_xmr_btc_swap_basepoint_parameters_are_refused` |
| Shared address and key-share recovery | `MoneroPrivateViewKey`, `MoneroSharedAddressV1::{derive, derive_from_public_view_key}`, `ReconstructedMoneroSpendKey::reconstruct`, `MoneroAddressNetworkV1` | `shared_spend.rs` | `claim_and_signed_refund_reveal_orders_reconstruct_the_same_spend_key`, `unrelated_extracted_or_retained_share_cannot_open_the_funded_address`; `tests/cross_curve_vectors.rs`: `recovery_vector_reconstructs_the_same_key_on_both_paths`, `share_that_does_not_match_is_rejected` |
| Recovery without the adaptor journal | `XmrActivatedAgreementV1::{recover_claim_spend_key, recover_refund_spend_key}` | `agreement_v1.rs` | `a_role_without_its_journal_recovers_the_spend_key_from_public_data`; [`tests/full_lifecycle.rs`](../crates/xmr-swap-sdk/tests/full_lifecycle.rs): `a_taker_without_its_session_state_recovers_the_original_key_after_the_claim`, `a_maker_without_its_session_state_recovers_the_original_key_after_the_refund`, `a_refund_after_an_unanswered_authorisation_recovers_the_original_key`, `a_punished_swap_reveals_no_share_and_no_key_can_be_recovered` |
| A lifecycle facade | `XmrPairSdk`, `ActiveXmrSwap`, `XmrRoleActorPort`, `XmrNegotiationEnvelopeV1`, `XmrLifecyclePhaseV1` | `sdk.rs` | `lifecycle_transition_graph_accepts_claim_refund_and_exact_replay`, `negotiation_envelope_rejects_empty_trailing_and_unknown_schema`; see [the facade](#the-facade-on-the-actor-layer) |

### The agreement stages

- **Stage A** is one canonical body both roles sign with BIP-340: the
  direction, the named profile, both role packets (agreement, claim-session and
  refund-session keys, the Monero share point and its DLEQ proof), the Monero
  amount, the shared address, the LEZ terms, the three windows (funding cutoff
  C, refund R, punish P) and the exact LEZ messages of the claim, the refund
  and the punish. `from_unsigned_wire` validates an unsigned body before either
  signature is attached; `from_wire` accepts only the canonical dual-signed
  bytes (it re-encodes and compares).
- **The sessions.** The claim session's adaptor point is the Maker's share
  point, the refund session's the Taker's; both session ids derive from the
  agreement commitment, so no random id travels. The Taker's claim partial is
  committed (`commit_taker_claim_partial`), not sent: it is published on LEZ
  later. The SDK says so itself: this "proves consistency at publication, not
  pre-funding validity to the Maker"; there is no verifiable encryption of the
  partial.
- **Stage B** commits Stage A's commitment, both sessions' transcripts, the
  Maker's partials, both refund partials, the commitment to the Taker's claim
  partial and the refund pre-signature; validating it takes the per-swap
  private view key and refuses one that is not the agreement's.
- **The LEZ lock check** validates a finalized LEZ escrow against the
  activated terms, its finality and the funding cutoff before the Maker may
  fund Monero.

### The DLEQ proof and key-share recovery

A share is a `CrossCurveScalar`: nonzero, below 2^252, so one integer is
canonical on secp256k1 and on Ed25519 without reduction. `prove` creates and
self-verifies a proof that the secp256k1 point (the adaptor point) and the
Ed25519 point (the Monero public spend share) have the same discrete
logarithm; `verify` rejects malformed or torsion points, trailing proof bytes,
proof bytes that do not re-encode identically and a changed transcript
commitment. A proof exists only verified (`prove` and
`from_wire_bytes` both verify it), so `MoneroSharedAddressV1::derive` does not
verify the two proofs again; it adds their Ed25519 shares into the address's
spend key.
`ReconstructedMoneroSpendKey::reconstruct` takes the scalar extracted from a
completed LEZ adaptor signature (big-endian, as `musig2` gives it), checks it
opens both points of the revealing role's proof, adds the retained share and
checks the result opens the agreed address. The same call serves both orders:
the Taker with the Maker's proof after a LEZ claim, the Maker with the Taker's
after a LEZ refund.

The files under [`tests/vectors/`](../crates/xmr-swap-sdk/tests/vectors) are
**self-generated regression vectors**: deterministic inputs run once through
the pinned `sigma_fun`, `musig2` and `monero` crates. They pin today's bytes;
nobody else publishes vectors for this proof.

Conformance with COMIT is shown for the parameters only
([`tests/cross_curve_vectors.rs`](../crates/xmr-swap-sdk/tests/cross_curve_vectors.rs),
whose header gives the sources):

- `comit-network/cross-curve-dleq`, COMIT's archived proof of concept, proves
  the same statement (one scalar below 2^252 behind the two public keys on the
  standard basepoints) with a different proof, so no proof verifies across
  the two. It is unlicensed and git-only, which `deny.toml` refuses, so it is
  not built here. Its two Pedersen generators are the ones used here:
  `alternate_generators_are_the_published_nums_points` derives them from their
  definitions (BIP-341's NUMS point on secp256k1, Monero's `H` on Ed25519).
  Run outside the repository against this SDK, it gives the same generators
  and the same two public keys for the same scalar, and no proof of either
  library verifies under the other; what was run, and why that replaces the
  vector conformance rfp#124 asks for (COMIT publishes no vectors), is
  erratum [GW-M4-001](proposal-acceptance-errata.md).
- `eigenwallet/core`, the community fork that continues COMIT's archived
  `xmr-btc-swap`, uses `sigma_fun`'s proof with the same two
  generators and the same transcript, on `sigma_fun` 0.7.0, whose proof code
  differs from 0.9.0 only in imports and type signatures.
  `proofs_interoperate_with_the_eigenwallet_parameters` rebuilds its proof
  system with 0.9.0: it accepts the vectors' proofs and makes the same proof
  bytes from the same inputs. That is one library with one set of
  parameters, not a second implementation; their messages carry the proof
  struct in their own encoding, not this SDK's envelope.
- The archived `xmr-btc-swap` passed the standard basepoints instead;
  `archived_xmr_btc_swap_basepoint_parameters_are_refused` shows its proofs
  are refused here and ours there.

The proof's Fiat-Shamir challenge covers the whole statement (both public
keys, both generators, all 252 commitment pairs) under `sigma_fun`'s protocol
name; this SDK's domain string is in the envelope's transcript commitment, not
in the challenge.

### What `verify` checks

| Check | Where |
| --- | --- |
| The scalar is nonzero and below 2^252, so below both group orders | the prover: `CrossCurveScalar`; the verifier: exactly 252 bit commitments, each to 0 or 2^i (`sigma_fun`), and a non-identity secp256k1 key |
| The secp256k1 key is on the curve and not the identity (cofactor 1, so no subgroup check) | `musig2` and `secp256kfun` decoding |
| The Ed25519 key is on the curve, not the identity and torsion-free | `verify`, and again in `sigma_fun` |
| The challenge binds both keys, both generators and every commitment | `sigma_fun`'s Fiat-Shamir transcript, tagged with its protocol name |
| One encoding per proof | the bound, no trailing bytes, the proof and the envelope each re-encoded and compared, fixed key widths |
| The envelope's commitment, with this SDK's domain string | `verify` recomputes it |

Two things are not checked, for reasons rather than by tests: the commitment
points inside the proof are not checked for torsion (the claimed Ed25519 key
is, and a torsion part in a commitment does not change the prime-order
relation the proof shows), and an Ed25519 key is not re-compressed to check
its encoding (only points with y below 19 have a second encoding, and nobody
knows a discrete logarithm for one).

### Wire limits

| Constant | Bound |
| --- | --- |
| `MAX_XMR_AGREEMENT_WIRE_BYTES` | 270 KiB, the dual-signed Stage A |
| `MAX_XMR_UNSIGNED_STAGE_A_WIRE_BYTES` | that less 128 bytes (the two signatures and framing) |
| `MAX_XMR_ACTIVATION_WIRE_BYTES` | 2 KiB, the dual-signed Stage B |
| `MAX_XMR_UNSIGNED_STAGE_B_WIRE_BYTES` | that less 128 bytes |
| a DLEQ proof | 128 KiB of proof bytes, 128 KiB + 256 bytes as a wire envelope (`cross_curve.rs`); 129 KiB inside an agreement |

The agreement and activation decoders refuse input over their bound, unknown
schema versions and any bytes that do not re-encode identically; the DLEQ
envelope also refuses empty input, trailing proof bytes and proof bytes that
do not re-encode identically (`postcard` alone accepts a non-minimal length). The Chat contracts that carry these bytes
(`crates/node-common/src/chat_contracts.rs`) bound them again as Base64: role
packets at 270 KiB, ceremony packets at 8 KiB.

## The full-lifecycle example

[`examples/full-lifecycle.rs`](../crates/xmr-swap-sdk/examples/full-lifecycle.rs)
walks four swaps through the whole lifecycle for both roles, offline, on this
crate's public API and `lez-adaptor-signature`'s adaptor sessions:

```sh
cargo run -p lez-xmr-swap-sdk --example full-lifecycle
```

| Swap | What happens | Information lost, and what still works |
| --- | --- | --- |
| 1, completed | Stage A, both sessions, Stage B, tag 13, the Maker's lock check before C (a lock final after C refused), the Monero funding and the Taker's check of it with its view key; tag 14 (another partial refused), tag 15, the Taker's sweep | The Maker restarts after tag 14 without its adaptor journal and claims from Stage B and the published partial with its share. The Taker rebuilds the key from its journal, restarts without it, and rebuilds the same key with `recover_claim_spend_key` |
| 2, refunded | No claim; tag 16 before R and tag 17 before P refused; tag 16 from R; tag 17 after it refused; the Maker's sweep back | The Taker loses its journal before tag 14: its withheld claim partial is gone, it cannot authorise, and it refunds from Stage B's refund presignature and its share. The Maker rebuilds the key from its journal, restarts without it, and rebuilds the same key with `recover_refund_spend_key` |
| 3, refunded after tag 14 | Tag 14, no tag 15 before R (the Maker's tag 15 at R refused), tag 16 from `XmrClaimAuthorized` | The Maker, restarted without its journal, rebuilds the key with `recover_refund_spend_key` |
| 4, punished | The Taker silent through P; a tag 17 by the Taker refused; tag 17 by the Maker from P lands first, and the Taker's tag 16 after it is refused | Neither role can rebuild the key: no tag 15 or 16 reveals a share, and the Monero stays at the shared address |

After each recovery the SDK refuses another own share, a partial Stage B does
not commit to and the other session's signature, and a second sweep of the
output is refused. The keys, shares, DLEQ proofs, Stage A, both `MuSig2`
adaptor sessions (the Taker's claim partial withheld and only committed in
Stage B), Stage B, the signatures, the share extraction and the recovery are
real. The LEZ escrow is modelled in memory with the guest's states, the
`fast` profile's windows on a model LEZ clock, the tag-14 commitment check and
the BIP-340 check of tags 15 and 16 under the swap's aggregate keys; the
Monero output is modelled as an output at the shared address that only the
key of its public spend key sweeps. Chat is a function call. Keys follow a
fixed seed; the `MuSig2` nonces come from the operating system. It prints
public values only.

[`tests/full_lifecycle.rs`](../crates/xmr-swap-sdk/tests/full_lifecycle.rs)
runs the same swaps (the shared code is `tests/support/lifecycle.rs`), and
one more, `refunded_after_punish_time`: the Taker silent through P refunds
after it with no punishment landed, the Maker's tag 17 after that refund is
refused, and the Maker sweeps its Monero back (the refund is valid from R
with no end and races the punishment from P,
[ADR 0218](architecture/0218-xmr-refund-stays-valid-until-the-punishment-lands.md)). It
asserts each outcome: the escrow state, who received the LEZ and who swept
the Monero, every refusal, and that every rebuilt key, from the journal and
after the restart, equals the shared address's private spend key computed
from both shares. CI runs the tests in the workspace run and the example in
the `rust` job.

## The actor layer's full-lifecycle example

[`crates/xmr-reference-actor/examples/full-lifecycle.rs`](../crates/xmr-reference-actor/examples/full-lifecycle.rs)
walks two swaps through the whole lifecycle for both roles in one process, on
the types the Nodes run (this SDK, `xmr-reference-actor`,
`lez-adaptor-role-runner` and `lez-xmr-monero-adapter`). It lives in
`xmr-reference-actor` because that crate already holds every one of them.

| Stage | What the example does |
| --- | --- |
| Offer and negotiation | Each role makes its share, DLEQ proof and (the Taker) the view key from a seed; both proofs are verified; Stage A is composed by each role, compared byte for byte and countersigned. Chat is a function call |
| Escrow creation | Both MuSig2 adaptor sessions (rounds R3 to R6) run on the role runner's seats with each role's SQLite adaptor journal, the Taker's claim partial withheld (asserted absent from every byte sent) and committed in Stage B; tag 13 locks the LEZ; the lock candidate passes `validate_lez_lock_candidate` before C |
| Monero lock | The shared address is funded from the lane's funding wallet, ten blocks are mined, and the Taker's view-only wallet checks the exact output with `MoneroOutputVerifier` |
| Claim (swap 1) | Tag 14 publishes the Taker's partial, checked against its commitment; the Maker completes tag 15 with its share; the Taker extracts the Maker's share and sweeps the Monero with `ReconstructedMoneroSpendKey`. Ends `Completed` |
| Refund (swap 2) | The Taker completes tag 16 with its share from R; the Maker extracts the Taker's share and sweeps its Monero back. Ends `Refunded` |
| Partial information loss | Before it recovers, the recovering role drops its session state and deletes its adaptor journal, keeping only its share, the view key and the Stage A and Stage B bytes. From those and the public escrow, through `recover_claim_spend_key` (Stage B's Maker partial and nonces plus the tag-14 partial, then tag 15) or `recover_refund_spend_key` (Stage B's refund pre-signature and tag 16), it extracts the other share and rebuilds the spend key; that key is the one that sweeps |

The escrow also refuses a wrong tag-14 partial, tag 16 before R and after
the claim, and tag 17 before P and after the refund.

The Monero leg is live, against the devnet's Monero regtest (lane 1 by
default). The LEZ escrow is modelled in memory: the sidecars run inside the
Node containers and are not reachable from the host. The model enforces the
guest's states, windows (the `fast` profile, on a model LEZ clock), the tag-14
commitment check and the BIP-340 check of tags 15 and 16 under the swap's
aggregate keys; LEZ accounts, program ids and message hashes are fixed
stand-ins.

```sh
(cd deploy && LEZ_MONERO=1 bash scripts/up.sh)
python3 deploy/scripts/monero-lane.py fund --role maker   # once on a new stack
cargo run -p xmr-reference-actor --example full-lifecycle
```

The example's header lists its environment (endpoints, the Digest login
directory, the funding wallet, the seed); `LEZ_XMR_EXAMPLE_MONERO=off` runs it
without Monero and says so at each Monero step. Keys and addresses follow the
seed; the MuSig2 nonces do not, so Stage B and the signatures differ between
runs. It prints public values only. CI runs it in the `rust` job with
`LEZ_XMR_EXAMPLE_MONERO=off`: both swaps to the end, the Monero funding,
check and sweep skipped; the live Monero leg needs the devnet's funded
regtest. Its run on Monero Stagenet of 2026-11-21 is in the
[Stagenet guide](monero-stagenet-guide.md#the-sdk-examples-run-of-2026-11-21).

Recovery after the adaptor journal is lost goes through the public API:
`XmrActivatedAgreementV1::recover_claim_spend_key` for the Taker after the
claim (Stage B's Maker partial and nonces plus the partial tag 14 published,
checked against Stage B's commitment, then the share tag 15 reveals) and
`recover_refund_spend_key` for the Maker after the refund (Stage B's refund
pre-signature and tag 16). What the example still does by hand: the actor's
own Stage A and Stage B composition takes no seeded keys, so the example
builds both stages on the public SDK types the way `reserve.rs` and
`ceremony.rs` do.

## The DLEQ example

[`examples/dleq-spike.rs`](../crates/xmr-swap-sdk/examples/dleq-spike.rs)
uses only public API: two parties' shares (fixed scalars 1 and 2), a DLEQ
proof for each, both verified, the shared regtest address from both proofs and
a view key, and the claim-order recovery of the spend key from the Maker's
extracted share and the Taker's retained one. It asserts the two public keys
of the scalar 1 (the secp256k1 and Ed25519 base points) and prints public
values only (`private_key_bytes_emitted=false`):

```sh
cargo run --locked -p lez-xmr-swap-sdk --example dleq-spike
```

It needs no feature flag and no network. CI runs it in the `rust` job. The refund order, and an
unrelated share being refused, are the unit tests named in the table above.

## The facade on the actor layer

`XmrPairSdk` composes Delivery, Chat and an `XmrRoleActorPort` and hands back
an `ActiveXmrSwap` whose `advance`, `claim` and `refund` delegate every effect
to the actor port. The actor layer implements that port:
[`XmrReferenceRoleActor`](../crates/xmr-reference-actor/src/lifecycle_port.rs)
in `xmr-reference-actor` works on the role roots the take-time rounds R1 to
R6 leave behind, one per swap. `activate` requires the negotiated Stage A and
Stage B to be the role root's own bytes and validates Stage B with the role's
view key; the actor keeps the swap's lifecycle record (`lifecycle.json` in
the role root, replaced atomically, each effect's intent recorded before the
effect) and computes every signature and key itself: the Taker's tag-14
partial (from its adaptor journal, the one thing only the journal holds until
tag 14 publishes it) and its tag-16 signature from Stage B and its share, the
Maker's tag-15 signature from Stage B and the published partial, and the
Monero spend key with `recover_claim_spend_key` or `recover_refund_spend_key`.
After tag 14 it reads no adaptor journal. Reading the LEZ escrow, sending
tags 13 to 17 and the Monero funding, check and sweep go through the narrow
`XmrLifecycleChainsV1` trait; the actor makes every protocol check on what the
chains return. A Monero funding that was started and not recorded is not made
again by the actor: it stops with an error that says so. A sweep that was
started and not recorded (a crash, or the wallet-rpc's answer lost) is
reconciled as the Taker Node's is, through the chains'
`reconcile_monero_sweep` and the adapter's `SweepReconciliation::decide`: the
attempt's wallet file is restored or reopened with the rebuilt key and
`monerod` reports the shared output's key image. Spent in a block: that spend
is the sweep, and it is recorded. In the pool: the actor sends nothing and the
phase stays; the next `advance` looks again. Unspent: the sweep is sent again
from a fresh wallet file (`sweep_monero`'s `attempt`), at most five times
(`MAX_SHARED_SWEEP_RESENDS`); past that the actor sends nothing more, says so,
and still records a spend that a later reconciliation finds (a sweep made by
hand, as in [Recovering the Monero](#recovering-the-monero)). The record keeps
`monero_sweep_attempts` and `monero_sweep_resends`.

The lifecycle the facade checks, phase by phase. Each transition adds one to
the revision; `validate_successor` in `sdk.rs` refuses any other.

| Phase | Revision | Next phase, and what moves it |
| --- | --- | --- |
| `Activated` | 0 | `LezLocked`: tag 13 final (the Taker sends it before C) |
| `LezLocked` | 1 | `BothLocked`: the Maker's Monero funded and checked. `RefundAuthorized`: from R, the Taker's tag 16. `PunishAuthorized`: a tag 17 landed |
| `BothLocked` | 2 | `ClaimAuthorized`: tag 14 final. `RefundAuthorized`: from R, tag 16. `PunishAuthorized`: from P, the Maker's tag 17 |
| `ClaimAuthorized` | 3 | `Completed`: tag 15 before R, then the Taker's sweep. `RefundAuthorized`: from R with no tag 15, the Taker's tag 16 (`refund()` or `advance()`; `claim()` then fails, the claim being over), or the Maker seeing it final. `PunishAuthorized`: from P, the Maker's tag 17, or the Taker seeing it final |
| `RefundAuthorized` | 2 to 5 | `Refunded`: tag 16 final, and the Maker's sweep back. `PunishAuthorized`: tag 17 landed first, so tag 16 is refused |
| `PunishAuthorized` | 2 to 5 | `Punished`: tag 17 final. `RefundAuthorized`: tag 16 landed first, so tag 17 is refused and the Maker sweeps its Monero back |
| `Completed` | 4 | none |
| `Refunded`, `Punished` | 3 to 6 | none |

This follows [ADR 0218](architecture/0218-xmr-refund-stays-valid-until-the-punishment-lands.md):
the Taker's tag 16 is valid from R until a punishment lands, in `Funded` and in
`XmrClaimAuthorized`; the Maker's tag 17 is valid from P; whichever lands first
ends the swap, and each role's actor gives way to it. Between R and P a Maker
in `ClaimAuthorized` sends nothing: its tag 15 can no longer land, and the
punishment is not valid yet. `refund()` before R changes nothing, and
`claim()` never moves into the refund or punishment branch.

[`examples/lifecycle-wiring.rs`](../crates/xmr-reference-actor/examples/lifecycle-wiring.rs)
in `xmr-reference-actor` runs the facade end to end for both roles: a
completed and a refunded swap through `publish_offer`, `discover_offers`,
`negotiate`, `activate`, `resume`, `advance`, `claim` and `refund`. Its Chat
runs R1 to R6 between two role roots on the actor layer's own functions; each
recovering role restarts with a new actor, resumes from the identity the
application kept, and has its adaptor journal deleted before it recovers:

```sh
LEZ_XMR_EXAMPLE_MONERO=off cargo run --locked -p xmr-reference-actor --example lifecycle-wiring
```

It runs on two kinds of chains, chosen with `LEZ_XMR_EXAMPLE_CHAINS`:

- `devnet`: each role's actor runs on
  [`XmrNodeChainsV1`](../crates/xmr-reference-actor/src/lifecycle_chains.rs),
  the production implementation of `XmrLifecycleChainsV1` in
  `xmr-reference-actor`. It is built from the components the Nodes run. For
  LEZ, each swap gets its own sidecar (`lez-v02-bridge-poc`), which the
  backend starts in the swap's state directory and signs with the role's key.
  Tag 13 goes through `prepare_native_xmr_escrow_v3`, tag 14 through the
  sidecar's claim-authorization route, and tags 15, 16 and 17 are prepared,
  completed with the actor's signature and submitted. Each submission waits
  until its exact transaction is final. The escrow's state, the published
  claim partial and the tag-15 and tag-16 signatures come from the sidecar's
  finalized classifier, scanned from the LEZ height recorded when the swap was
  taken (`register_swap`). The time is the finalized LEZ clock. For Monero,
  the backend uses the role's monerod and wallet-rpc from its role config,
  under the role's wallet-rpc lock. The Maker funds the shared address, the
  Taker finds and checks the output with a view-only wallet
  (`MoneroOutputVerifier` decides), and either role sweeps with the rebuilt
  key. Stage A comes from the `lez-v02-xmr-stage-a-plan` program on the
  chain's runtime. The refunded swap waits for its refund time `R` on the
  chain's clock, 12 minutes on the devnet's `fast` profile. Each restart in
  the example also replaces the role's chains, so the swap's sidecar stops
  and starts again on its durable state. Run it against a devnet started
  with `LEZ_MONERO=1`:

  ```sh
  LEZ_XMR_EXAMPLE_CHAINS=devnet \
    LEZ_XMR_SIDECAR_PROGRAM=/path/to/lez-v02-bridge-poc \
    cargo run --locked -p xmr-reference-actor --example lifecycle-wiring
  ```

  It reads the chain's identity, the escrow program and each role's LEZ key
  and account from `deploy/runtime` (`LEZ_XMR_EXAMPLE_RUNTIME`), the
  sequencer and indexer from `LEZ_SEQUENCER_URL` and `LEZ_INDEXER_URL`
  (default `127.0.0.1:3040` and `127.0.0.1:8779`), the planner from
  `LEZ_XMR_STAGE_A_PLANNER` (default: beside the sidecar), and the Monero
  endpoints as the full-lifecycle example does. `LEZ_XMR_EXAMPLE_SWAPS=claim`
  or `refund` runs one of the two swaps. The devnet regression runs both, as
  `node:xmr:sdk-wiring-claim` and `node:xmr:sdk-wiring-refund`
  (`scripts/node-e2e.py`).
- `model` (the default): the LEZ escrow and its clock are the in-memory
  model `examples/support/model_escrow.rs`, the one
  [the actor layer's full-lifecycle example](#the-actor-layers-full-lifecycle-example)
  uses, and the Stage-A planner composes from fixed LEZ facts
  (`examples/support/take.rs`). Its Monero leg is the devnet's regtest with
  `LEZ_XMR_EXAMPLE_MONERO=live` (the default), or off. CI runs this mode
  with the Monero leg off, in seconds, as a smoke test.

Delivery and Chat are function calls in both modes.
[`tests/lifecycle_port.rs`](../crates/xmr-reference-actor/tests/lifecycle_port.rs)
asserts both outcomes, restarts and replays, the recovery without the
journal, a Taker that lost its journal before tag 14 refunding from R, and
that another role's root or another take's Stage B is refused.

### The Nodes and the facade

The Nodes and the facade share the same components: the take-time rounds
and both ceremonies in `xmr-reference-actor`, the agreement, DLEQ and
recovery types above, the per-swap LEZ sidecar, and the Monero adapter
(`lez-xmr-monero-adapter`). `XmrNodeChainsV1` is the chain backend over those
components. The Nodes do not call `XmrPairSdk` yet: the Maker Node runs its
Monero actor and effect tools directly, and the Taker Node runs its
in-process supervisor (`xmr_supervisor.rs`). Moving both Nodes onto
`XmrPairSdk`, with `XmrReferenceRoleActor` on `XmrNodeChainsV1` as each Node's
actor, is planned for release 0.5.

## How the Nodes use it

| Step | SDK | Caller |
| --- | --- | --- |
| Per-swap role material: keys, share, DLEQ proof, view key | `CrossCurveScalar::generate`, `CrossCurveDleqProofV1::prove`, `MoneroPrivateViewKey::generate` | `provision_role_root`, `crates/xmr-reference-actor/src/lib.rs` |
| Stage A composed and checked at take time | `ValidatedXmrAgreementBodyV1::from_unsigned_wire`, `XmrAgreementV1::from_wire` | `reserve_xmr_maker_role`, `check_xmr_taker_role`, `crates/xmr-reference-actor/src/reserve.rs` |
| Both MuSig2 sessions and Stage B | the session descriptors, `ValidatedXmrActivationBodyV1`, `XmrActivatedAgreementV1` | `crates/xmr-reference-actor/src/ceremony.rs` |
| The Maker's Monero funding of the shared address: attempted again only after a failure that proves nothing was sent; a transfer that may have reached monerod (its answer lost, or an error wallet2 can raise after it submitted) is in doubt and never sent again, and the Maker's observer finds it at the shared address | `XmrAgreementV1::shared_address`, `MoneroPrivateViewKey` (the observer's view-only wallet) | `send_maker_funding`, `crates/xmr-reference-actor/src/monero_funding.rs`; `scripts/run-monero-funding-fault-e2e.sh` |
| The Taker's sweep after the Maker's LEZ claim, without reading the adaptor journal once the claim partial is known: the partial from the journal while it is readable, else from tag 14's finalized facts on LEZ | `XmrActivatedAgreementV1::recover_claim_spend_key` | `maker_claim_key`, `claim_partial`, `crates/taker-node/src/taker_service/xmr_supervisor.rs` |
| A Taker sweep in doubt, reconciled by the shared output's key image before anything is sent again | `recover_claim_spend_key`; the adapter's `MoneroRegtestWalletEffects::reconcile_shared_sweep` | `reconcile_sweep_step`, `crates/taker-node/src/taker_service/xmr_supervisor.rs` |
| The Maker's sweep back after the Taker's refund, without the adaptor journal; one in doubt reconciled by the shared output's key image and sent again at most five times | `XmrActivatedAgreementV1::recover_refund_spend_key`; the adapter's `reconcile_shared_sweep` and `SweepReconciliation::decide` | `sweep_reconciled`, `crates/xmr-reference-actor/src/bin/xmr-reference-monero-refund.rs` |
| An operator's recovery of either role's Monero by hand | `recover_claim_spend_key`, `recover_refund_spend_key` | `xmr-reference-actor recover-monero`, `crates/xmr-reference-actor/src/recover.rs` |
| The Taker's LEZ refund (tag 16): the refund pre-signature completed with the Taker's share, sent by the Taker Node by itself from R by finalized LEZ time and again until it is final or the Maker's punishment (tag 17) lands first, P being no cutoff (ADR 0218), never while the Maker's claim is at the sequencer tip | `XmrAgreementV1::refund_session_descriptor`, `CrossCurveScalar::adaptor_scalar_big_endian` | `refund_signature`, `refund_step`, `crates/taker-node/src/taker_service/xmr_supervisor.rs` |

## Recovering the Monero

The Nodes rebuild the Monero spend key with the SDK's journal-free recovery,
and `xmr-reference-actor recover-monero` does the same by hand. The adaptor
journal (`adaptor.sqlite3`) is needed only until the Taker's tag 14 is final:
before that it holds the Taker's withheld claim partial (lost then, the Taker
cannot authorise the claim and refunds with tag 16, which needs only its share
and Stage B).

The operator's steps, for each role and each loss (the journal, a wallet
file, a sweep in doubt, all the Node's files for the swap), are in the
[recovery runbook](runbooks/xmr-recovery.md).

### What to retain

Paths are under the Node's swap directory `<swaps root>/<swap>/`.

| Role | Needed for journal-free recovery | Where the LEZ signature is |
| --- | --- | --- |
| Taker | `xmr/manifest.json`, `xmr/xmr-share.key`, `xmr/monero-view.key`, `xmr/taker-packet.json`, `xmr/stage-a.wire`, `xmr/stage-b.wire`; for the Node to go on driving the swap also `xmr-swap.json` and `xmr-taker-progress.json` with the Node's own state | `xmr-taker-progress.json`: `maker_claim.signature` (the Maker's tag 15) and `published_claim_partial` (tag 14), which the Node records; without the journal the Node reads the partial from tag 14's finalized facts on LEZ |
| Maker | `xmr/manifest.json`, `xmr/xmr-share.key`, `xmr/monero-view.key`, `xmr/stage-a.wire`, `xmr/stage-b.wire` | `xmr-effect/evidence/finalized-refund-signature.json` (the Taker's tag 16), written when the Maker Node ingests the refund |

`xmr-share.key` and `monero-view.key` are secrets: back them up as the role
wallet's keys are. Everything else in the table is public or derived from
public data.

### What the Nodes do by themselves

- **Taker, journal lost after tag 14.** The sweep rebuilds the key from the
  files above and the recorded tag-15 signature; the claim partial comes from
  the journal while it is readable, else from LEZ, and is recorded in
  `xmr-taker-progress.json`. Nothing reads or makes the journal again.
- **Taker, sweep in doubt** (`attention_required`, `xmr_claim_sweep_in_doubt`:
  the sweep was started and its outcome not recorded: a crash, or the
  wallet-rpc's answer lost). After 15 s the Node rebuilds the key, restores
  the attempt's wallet file `xmr-<swap>-claim-<attempt>` from it on the role's
  wallet-rpc, or reopens it if the sweep got that far (a crash after the
  in-doubt flag was saved and before the file was made is handled the same
  way), and asks `monerod` (`/is_key_image_spent`) for the shared output's key
  image. Spent in a block: that is the sweep (after tag 15 only the Taker holds
  the key); it is recorded and confirmed as usual. In the pool: the Node mines
  it on Regtest and looks again. Unspent: nothing is pending, and the sweep is
  sent again from a fresh wallet file, at most five times; past that the row
  stays in doubt and the Node sends nothing more. A reconciliation that fails
  (monerod down) sends nothing and is made again after a back-off that
  doubles up to 15 minutes. `status_detail` says which case the row is in.
- **Maker, refund sweep in doubt.** The refund sweep worker
  (`xmr-reference-monero-refund`) records each send in
  `xmr-effect/evidence/monero-refund-sweep-attempts.json` before it makes it.
  A send whose answer is lost, or a run the Node drives again after a crash
  (its submission evidence reserved and empty), is reconciled as the Taker's
  is, with the attempt's wallet file `m7_refund_<run>` (`_<attempt>` from the
  second): spent in a block, that spend is written as the submission
  evidence and nothing is sent; in the pool, the worker mines it on Regtest
  and looks again, and elsewhere leaves it to the next run; unspent, it sends
  again from a fresh wallet file, at most five times across runs. Past that
  it sends nothing and fails with a message that points here.
- **Maker, journal lost.** After activation the Maker needs nothing the
  journal holds: Stage B carries the refund pre-signature, its claim partial
  and both nonces. The actor loads without the journal once it and every
  SQLite file beside it are gone (one that is there is still validated in
  full), ingests the Taker's tag-16 signature against Stage B's refund
  pre-signature, completes its own tag 15 from Stage B and the partial tag 14
  published, and the refund sweep worker rebuilds the key from Stage B and
  tag 16. `tests/maker_xmr_tag17_supervisor.rs` in `lez-maker-node` deletes
  the journal and requires the Node's refund sweep, sent once and then
  reconciled.

### Recovering by hand

`recover-monero` reads the retained files and, where the command line gives
no LEZ signature, the swap's finalized tags 14, 15 and 16 on LEZ, and prints
a JSON report with public values: the shared address, the rebuilt public spend key and whether it
opens the address, the output's state and any sweep. It never prints a private
key. Build it with `cargo build --locked -p xmr-reference-actor --bin
xmr-reference-actor`. The examples use the Taker; for the Maker give `maker`,
its role root, `--lez-signature-packet
<swap>/xmr-effect/evidence/finalized-refund-signature.json` (or
`--lez-signature <hex>`), no claim partial, and `--wallet-password-file` for
the new wallet file. Without those files, `--lez-sidecar-record
<swaps root>/<any swap>/sidecar.json` reads LEZ through a running sidecar of
the role's Node, and `--lez-node-config <state>/btc/btc-role.json` through
one the tool starts from the Node's configuration for the run; tags are
classified by the terms Stage A and Stage B fix, from `--lez-scan-from`
(default 1) to the finalized tip. Both role packages carry the tool.

1. Rebuild and check the key, with no RPC:

   ```sh
   S=<swaps root>/<swap>
   xmr-reference-actor recover-monero taker --private-root "$S/xmr" \
     --lez-signature "$(jq -r .maker_claim.signature "$S/xmr-taker-progress.json")" \
     --published-claim-partial "$(jq -r .published_claim_partial "$S/xmr-taker-progress.json")"
   ```

   `key_opens_shared_address` must be `true`.

2. Reconcile the shared output, sending nothing. Use the attempt's wallet
   name from `status_detail` (`xmr-<swap>-claim-<attempt>`): the tool reopens
   it if it exists and restores it from the rebuilt key if it does not (the
   crash before the wallet file was made). For the Taker the wallet password
   defaults to the one the Node derives from its share. Hold the role's
   wallet-rpc lock, so that the Node does not switch the wallet meanwhile:

   ```sh
   xmr-reference-actor recover-monero taker --private-root "$S/xmr" \
     --lez-signature ... --published-claim-partial ... --mode status \
     --monerod-url http://127.0.0.1:18081/ --monerod-login-file <daemon.login> \
     --wallet-rpc-url http://127.0.0.1:18083/ --wallet-rpc-login-file <wallet.login> \
     --role-wallet taker --wallet-name xmr-<swap>-claim-<attempt> \
     --wallet-lock-file <state>/monero-rpc/wallet.lock
   ```

   `monero.state` is one of `spent` (the sweep's transaction and amount: wait
   for its confirmations in the role wallet, nothing more to do),
   `spend_pending` (a sweep is in the pool: wait and run `status` again),
   `unspent` (nothing is pending) or `output_not_found` (the wallet sees no
   confirmed output of the swap's amount: check the daemon is synchronized and
   the restore height, `--restore-height`, is below the funding).

3. Only when `status` says `unspent`, sweep, with a **new** `--wallet-name`
   (for example `xmr-<swap>-claim-manual-1`), so that no wallet file with a
   failed transaction is reused:

   ```sh
   xmr-reference-actor recover-monero taker ... --mode sweep --wallet-name xmr-<swap>-claim-manual-1 ...
   ```

   `sweep` reconciles again first and sends only if the output is still
   unspent with nothing in the pool; on Regtest it mines the confirmations.
   If the command fails after sending, run `status` with the same
   `--wallet-name` before anything else. Two sweeps of the one output cannot
   both confirm (they spend the same key image), and each pays the role
   wallet.

Tests: the Node's
reconciliation and resend, the Maker refund worker's
(`tests/tag16_process.rs`, the worker as a process against fake wallet-rpc
and monerod origins), the facade actor's (`tests/lifecycle_port.rs`, with
faults injected into the model chains) and `recover-monero` (reading tags
14, 15 and 16 through a fake sidecar, and the sidecar it starts) are tested
against fakes and in-process role roots. On the devnet, both Nodes: the
journals deleted mid-swap on the claim path and the Maker's on the refund
path, the Taker Node stopped in its sweep before and after the send, and
`recover-monero` from the role root alone reading LEZ
([evidence](evidence/xmr-recovery-devnet-2026-12-16/)).

## Scope

The SDK is a pure library and makes no claim about chains. What ran end to end
is the Nodes on the Docker devnet ([deploy/README.md](../deploy/README.md#monero-lez_monero1),
[traceability](requirements-traceability.md) F3); limits that belong to the
construction (no review, no third-party vectors, no verifiable encryption of
the Taker's claim partial, the view key sent to the Maker over Chat, the punish
branch) are stated in [protocol-design.md](milestone-1/protocol-design.md#xmrlez).
