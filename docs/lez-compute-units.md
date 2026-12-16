# LEZ compute units: initialise, fund, claim and refund (RFP Performance 01)

Measured against **LEZ v0.4.1** (`logos-blockchain/logos-execution-zone`, tag
`v0.4.1`, commit `34782113`) on the escrow guest that
`lez/escrow/methods/guest/deployment-manifest.toml` pinned then (image id
`d0cebc70…fcc8d`, binary SHA-256 `483498f6…0042`), on 2026-12-04, x86_64
Linux, at commit `3ea85b20`.

The manifest now pins `220c6cd8…8bac7` (binary SHA-256 `a107de57…028a`):
[ADR 0218](architecture/0218-xmr-refund-stays-valid-until-the-punishment-lands.md)
opened the window of `RefundNativeXmr` (tag 16) from R with no end, the one
change to the handler. The figures below are those of `d0cebc70…fcc8d`.

The guest measured first, on 2026-12-01, was `c9f70441…a27d`. `e03fde7f`
re-pinned it after `905d096f` moved `pin-project-lite` to 0.2.19 in the
guest's lockfile (it reaches the guest through `tracing`). The handler's code
did not change, and on `d0cebc70…fcc8d` every message below costs the same
number of cycles as on `c9f70441…a27d`.

## The unit

LEZ executes a program in a RISC Zero zkVM and meters it in **executor
cycles**. On v0.4.1 that count is also what a transaction pays for: the
execution fee is `min(cycles, gas_limit) × base_fee_exec`, and the storage fee
is the transaction's borsh size in bytes × `base_fee_stor`. Both base fees
start at 8 units and move with block fullness. The native token and the
program loader run as host code: a native transfer is metered at 0 cycles,
and the loader at one cycle per byte of loader state it reads.

Cycles are a deterministic function of the program, its state and its message.

## Every escrow message

Cycles of the whole transaction as the sequencer meters it
(`ValidatedStateDiff::from_public_transaction_with_cycle_budget`): the escrow
handler plus the native transfers it sends, which add nothing.

| Pair | Operation | Message (borsh tag) | Executor cycles |
|---|---|---|---:|
| ZEC | Initialise | `InitializeNative` (0) | 16,315 |
| every | Fund | `FundNative` (2) | 20,743 |
| ZEC | Claim | `ClaimNative` (3) | 25,521 |
| BTC, ZEC | Refund | `RefundNative` (5) | 19,617 |
| BTC | Initialise | `InitializeNativeWitnessed` (1) | 36,763 |
| BTC | Claim | `ClaimNativeWitnessed` (4) | 21,122 |
| XMR | Initialise | `InitializeNativeXmr` (6) | 62,102 |
| XMR | Authorise the claim | `AuthorizeNativeXmrClaim` (7) | 33,963 |
| XMR | Claim | `ClaimNativeXmr` (8) | 26,013 |
| XMR | Refund | `RefundNativeXmr` (9) | 26,352 |
| XMR | Punish | `PunishNativeXmr` (10) | 26,013 |

A lock is two transactions, initialise then fund: 37,058 cycles for ZEC,
57,506 for BTC, 82,845 for XMR. The initialisations differ by the account ids
they derive from aggregate keys (one for BTC, two for XMR): each derivation is
two SHA-256 hashes in the guest.

Clients declare `ESCROW_GAS_LIMIT` = 100,000 for every escrow transaction. The
test that prints the table fails if any message exceeds it. A transaction
that reverts is charged its whole gas limit, so the limit is kept near the
largest measured cost and not at the 10,000,000 a block allows.

The same operations on LEZ v0.2.4 cost 316,000 to 442,000 cycles. The v0.2
program decoded and re-encoded every account it was handed and went through
the SPEL framework; the v0.4.1 handler decodes one state.

## Deployment

The deployment of the guest pinned then (`d0cebc70…fcc8d`) on a new chain of the
Docker devnet (v0.4.1 sequencer with Bedrock), at commit `3ea85b20` on
2026-12-04, base fees at their minimum of 8, by `lez-escrow-deployer deploy`
in the market bootstrap (the deployer's own report,
`market/bootstrap/deployment.json`):

| Transaction | Gas (execution) | Gas (storage, bytes) | Fee paid, units |
|---|---:|---:|---:|
| `WriteSegment`, last 48 KiB | 0 | 48,845 | 390,760 |
| `WriteSegment`, 96 KiB | 48,126 | 99,028 | 1,177,232 |
| `WriteSegment`, 96 KiB | 98,342 | 99,028 | 1,578,960 |
| `CreateHeader`, immutable | 244,810 | 720 | 1,964,240 |

That guest's user ELF is 244,728 bytes (`220c6cd8…8bac7`'s is 244,560), so three segments. Deploying the
escrow cost 5,111,192 units in four transactions: the same figures as the
first measurement, of guest `c9f70441…a27d` on a v0.4.1 sequencer run locally
with mocked Bedrock (`sequencer_service` built with the `standalone` feature).

The same deployer on the devnet chain made on 2026-12-03, an hour earlier,
paid 48,812 bytes and 390,496 units for the first transaction (5,110,928 in
all) and the same for the other three. Why that transaction was 33 bytes
shorter there was not investigated.

## How to reproduce

```sh
cd lez/escrow/methods
cargo test --test escrow_engine every_escrow_message -- --nocapture
```

The test builds the guest in the digest-pinned RISC Zero builder image, runs
each message as a signed transaction through LEZ's state machine and prints
the table. `the_built_guest_is_the_pinned_program` in the same crate fails if
the guest is not the one the manifest pins, so the figures are tied to that
image id. The deployment figures come from the deployer's own report; see
`lez/escrow/README.md`.

## What was not measured

No public LEZ network runs v0.4.1 with this program deployed, and none was
used: the cycle counts are from LEZ's state machine at the tag, and the fees
from a local sequencer at the minimum base fee. On a network whose blocks are
full the base fees are higher; the cycle and byte counts are the same.
