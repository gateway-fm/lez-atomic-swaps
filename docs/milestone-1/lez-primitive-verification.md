# LEZ primitive verification

Status: complete; pinned lightweight and native sequencer lanes pass —
2026-07-11 on the source-trace commit, 2026-09-09 on the LEZ v0.2.0 product pin
with the validity-window reproducers. The reproducers and their runner were
removed with the port to LEZ v0.4.1; what changed there is in
[On LEZ v0.4.1](#on-lez-v041)

```mermaid
flowchart TB
    Pin["Pin LEZ dev commit"] --> Trace["Source-trace RPC, mempool, builder, state"]
    Trace --> Unit["Run upstream BIP-340 + validity unit vectors"]
    Unit --> Sequencer["Standalone reproducer crate on the LEZ v0.2.0 crates"]
    Sequencer --> Admission["Mempool-admit / block-reject reproducer"]
    Sequencer --> Window["Queued-then-expired and window-boundary reproducers"]
    Sequencer --> Bytes["Transaction equality from mempool to block"]
    Unit --> Canonical["BIP-340 invalid/non-canonical vectors"]
    Admission --> Answer["Public protocol semantics"]
    Window --> Answer
    Bytes --> Answer
    Canonical --> Answer
    Answer --> Required["Pinned required CI"]
    Answer --> Current["Scheduled current-dev compatibility lane"]
```

## Pinned source

Repository: `logos-blockchain/logos-execution-zone`

Source trace (July 2026): `dev` /
`cac4921581b37e85ae25e940f3a62412cd22308e`.

Executable lanes: LEZ v0.2.0 /
`a58fbce2ff48c58b7bb5001b1a27e64b9596ee3a`, the same commit
`deploy/scripts/from-scratch.sh` builds the product from. The findings below
were re-checked on that commit; the acceptance path is unchanged.

## Findings

1. `ValidityWindow::is_valid_for` implements `from <= value < to`.
2. Both public and privacy-preserving state tests cover lower/upper boundaries.
3. Sequencer RPC authentication pushes user transactions into the mempool; it
   does not evaluate validity windows at admission.
4. Block construction validates against the new block height and timestamp and
   skips invalid transactions.
5. LEZ `Signature` contains the submitted 64-byte value. Verification parses
   those bytes as a BIP-340 `k256` signature. No normalization assignment was
   found between authenticated transaction decoding and block inclusion.

## Protocol answers

- Validity is lower-inclusive and upper-exclusive.
- Enforcement that determines inclusion occurs at block construction/validation,
  not initial RPC/mempool admission. Deadlines must include uncertain mempool
  residence and next-block timestamp/height.
- BIP-340 does not offer the ECDSA-style arbitrary `s -> -s` alternative assumed
  by the original question. The relevant invariant is exact accepted-byte
  preservation for extracting `t = s - s'`. The pinned sequencer test compares
  the complete submitted transaction, including its `[u8; 64]` signature, with
  the included transaction.

## Executable evidence

- `lee_core` guest-free tests exercise the shared validity type at its inclusive
  lower and exclusive upper bounds. The same type represents block-height and
  timestamp windows.
- `lee` public and privacy-preserving transaction tables exercise block-height
  and timestamp windows before, inside, and at both bounds. These remain in the
  optional guest-toolchain lane.
- the sequencer reproducers were a standalone crate,
  `compat/lez-v0.2-sequencer-reproducers` (removed with the port to LEZ v0.4.1),
  pinned by Cargo to the LEZ v0.2.0 crates. Nothing is patched into upstream;
  the tests start the real `sequencer_core` with its mock block publisher,
  submit through the real mempool handle, and produce blocks with the real
  builder through upstream's public API.
- one reproducer enqueues two identical signed transactions and asserts that
  the block contains exactly one transaction equal to the original, plus the
  clock transaction. This proves block-time rejection and accepted-byte
  preservation on the real builder path.
- one reproducer enqueues a stateless-valid but balance-invalid signed
  transfer, observes successful mempool admission, produces a block, and
  asserts that only the clock transaction is included. This executes the
  admission/validation split rather than trusting the source-path string checks.
- a test-only `windowed_transfer` guest moves balance through a chained call to
  the built-in authenticated-transfer program and stamps caller-chosen block
  and timestamp validity windows on its output. Five reproducers deploy it
  through the mempool and drive otherwise-valid transfers through the real
  block builder:
  - queued while valid, expired before inclusion: with one user transaction per
    block, a transfer valid only for the next block is queued behind a filler,
    misses that block, is evaluated at the following height, and is dropped
    with no balance or nonce change and nothing surfacing in a later block;
  - block-window start is inclusive: dropped one block before the start, and
    the identical bytes are included exactly at the start;
  - block-window end is exclusive: included at the last block before the end,
    dropped exactly at the end;
  - a timestamp window that closes while the transfer waits in the mempool
    expires it, asserted against the timestamp the builder stamped on the block;
  - not-yet-open and already-closed timestamp windows are dropped from the same
    block that includes an open one.
  Block heights are exact because the tests control block production.
  Timestamps come from the builder's wall clock, so the timestamp cases use
  margins rather than exact millisecond bounds.
- the embedded official BIP-340 verification vectors include invalid field
  elements and an `s` scalar equal to the curve order; the pinned verifier rejects
  them rather than accepting or rewriting them.

The scheduled/manual workflow has two isolated lanes: the pinned commit runs the
sequencer reproducers with at most two Cargo build jobs; current `dev` runs the
lightweight semantic and source-drift checks. The verifier clones upstream into
a unique temporary directory for the lightweight checks only, and never starts
Docker or binds a port; the reproducers run in-process with the mock publisher.

The pinned native lane builds `rzup` from immutable RISC Zero commit
`8eb06ab020a92dc5b63ba6dd0836d432aba6d890` with its lockfile, then installs
`r0vm` 3.0.5, matching the pinned LEZ `risc0-zkvm` dependency, and the RISC
Zero Rust toolchain for the test guest, and executes in upstream's
`RISC0_DEV_MODE=1`. The lightweight lane does not install RISC Zero.

The executable runner is `scripts/verify-lez-primitives.sh`. Source checks are
early drift diagnostics; the tests, not those string matches, are the behavioral
evidence. The sequencer lane first checks that the reproducer crate pins the
commit the script verifies, asserts every exact test name occurs in Cargo's
test listing, and then runs each with `--exact`; a zero-test filtered command
cannot report a false green. Because the reproducers deploy a guest program,
the lane compiles it with the RISC Zero Rust toolchain (`rzup install rust`)
in addition to `r0vm`.

Observed from a clean, unique checkout at the pinned commit on 2026-07-11:

- all 14 guest-free validity-window cases passed;
- the complete embedded BIP-340 verification-vector test passed;
- Cargo listed both required native sequencer tests under the `mock` feature;
- the repository-owned mempool-admit/block-reject reproducer ran exactly once
  and passed; and
- upstream's transaction replay/equality test ran exactly once and passed.

Observed on 2026-09-09 from `scripts/verify-lez-primitives.sh` with
`LEZ_VERIFY_SEQUENCER=1` against LEZ v0.2.0 (`a58fbce2`), on macOS arm64 with
`r0vm` 3.0.5 and the RISC Zero Rust toolchain 1.97.0:

- all 14 guest-free validity-window cases and the BIP-340 vector test passed on
  a fresh upstream checkout;
- the reproducer crate's pinned `lez_commit` matched the verified commit;
- Cargo listed all seven reproducers by exact name; and
- each reproducer ran exactly once with `--exact` and passed.

The July native run used `r0vm` 3.0.5, `RISC0_DEV_MODE=1`,
`RISC0_SKIP_BUILD=1`, and at most two Cargo build jobs. Guest-backed validity
tests require the separate RISC Zero Rust toolchain; run them with
`LEZ_VERIFY_GUESTS=1` after `rzup install rust`. They are additional upstream
coverage, not an M1 exit dependency, and the project does not silently install
that prerequisite.

## On LEZ v0.4.1

The port to LEZ tag `v0.4.1` removed the v0.2.0 reproducers and
`scripts/verify-lez-primitives.sh` (ADR 0225). Two answers above change on
v0.4.1:

- **A transaction whose window is closed is included, not dropped.** On
  v0.4.1 a transaction whose action fails, a validity window that does not
  hold at the including block's timestamp among the causes, is included with
  a failed receipt, charged its whole gas limit, and advances its signers'
  nonces. Only a transaction whose fee reservation exceeds its declared
  maximum or its payer's balance is left out. Windows are still half-open,
  `from <= value < to`, checked against the including block's timestamp.
  The deadlines therefore still include mempool residence, and a client
  sends a transaction that needs a window only when the finalized state and
  the block time admit it
  ([ADR 0223](../architecture/0223-aggregate-signed-escrow-transactions-pay-their-own-fee.md)).
- **The signed value is bound to the chain.** A signature covers the
  message's hash keyed with the chain's zone (the hash of its channel id and
  genesis block hash) and the keys the signers rotate to; a public account's
  key rotates with every nonce.

What checks the escrow's reliance on these semantics on v0.4.1: the built
guest runs as signed transactions under LEZ's own state machine in
`lez/escrow/methods/tests/escrow_engine.rs` (among them
`the_refund_time_separates_claim_from_refund`,
`a_witnessed_claim_is_one_aggregate_signature_at_nonce_zero`,
`a_musig2_aggregate_signature_claims` and
`a_signature_for_another_zone_is_refused`), and
`lez/sidecar/tests/standalone_sequencer.rs` drives a real v0.4.1 standalone
sequencer, including a reverted claim classified by its receipt and a
transaction of another zone refused. No test on v0.4.1 compares the
submitted and the included witness bytes of a transaction, as the v0.2.0
reproducer did.
