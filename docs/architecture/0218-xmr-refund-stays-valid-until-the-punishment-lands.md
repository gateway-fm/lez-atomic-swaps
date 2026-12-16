# ADR 0218 — The XMR refund stays valid until the punishment lands

Status: Accepted, 2026-12-07. Answers issue #211. Amends
[ADR 0217](0217-xmr-taker-sells-lez-deviates-from-the-common-flow.md): its
flow, its four facts and its exception to the common flow stand; the
Taker's refund window is no longer `[R, P)`. Changes the escrow program
(ImageID `c3aee02e…`), both Nodes and the SDK's lifecycle models.
Threat-model delta: TM-0031 narrowed, see below.

```mermaid
flowchart TB
    Locked["Taker's LEZ locked (tag 13); Maker funded Monero, or never did"] --> NoClaim{"No Maker claim (tag 15) before R"}
    NoClaim --> RefundOpen["From R: the Taker's refund (tag 16) is valid, with no end"]
    NoClaim --> PunishOpen["From P: the Maker's punishment (tag 17) is valid as well"]
    RefundOpen --> Race{"Whichever lands first<br/>(both need Funded or XmrClaimAuthorized, each leaves it)"}
    PunishOpen --> Race
    Race --> Refunded["Tag 16 first: LEZ back to the Taker;<br/>its signature reveals the Taker's share; the Maker sweeps its Monero back"]
    Race --> Punished["Tag 17 first: LEZ to the Maker; the Taker's later tag 16 is refused;<br/>the Monero stays locked"]
```

## Context

Before this ADR, `RefundNativeXmr` (tag 16) was valid only in `[R, P)`
(`compat/lez-v0.2-provisional/escrow/src/lib.rs`, `refund_native_xmr`), and
from `P` an escrow neither claimed nor refunded paid only the Maker, by
`PunishNativeXmr` (tag 17), with no condition on Monero. ADR 0217 gave the
reason: "the punishment from P is what keeps a Taker that disappears from
holding the Maker's Monero locked at no cost". Issue #211 asked three
questions about that cutoff.

### 1. Why a refund cutoff as well as punishment; is there a LEZ constraint?

There is none. The rationale needs the punishment to exist from `P`; it does
not need the refund to end there:

- On LEZ tags 16 and 17 are already exclusive by state. Both are accepted
  only from `Funded` or `XmrClaimAuthorized`; tag 16 moves the escrow to
  `Refunded` and tag 17 to `Claimed`, so the second to land is refused
  whatever the clock says. The escrow test
  `xmr_native_claim_refund_and_punish_are_atomic_and_disjoint` now checks
  both orders.
- A LEZ validity window can be open-ended: tag 17 already uses `P..`, and the
  generic native refund uses `refund_at..`. Nothing in LEZ v0.2.4 or SPEL
  requires an upper bound.
- What the cutoff added was a second effect, beyond deterring an absent
  Taker: a Taker that missed `[R, P)` lost its LEZ even when the Maker never
  punished, and the stock Maker never punishes a swap it did not fund. So on
  an unfunded swap, a missed window left the LEZ in the escrow for good.

The cutoff was carried over from an early reading of the COMIT protocol,
where punishment follows the refund window; it is not in COMIT's code (below).

### 2. Can the refund stay valid until the punishment confirms?

Yes. COMIT `xmr-btc-swap` at `dc6ba84b` does exactly this: after the
cancel transaction confirms, `TxRefund` spends the cancel output with no
time lock (`swap/src/bitcoin/refund.rs`, built by
`TxCancel::build_spend_transaction` with sequence `0xFFFFFFFF`,
`cancel.rs`), and `TxPunish` spends the same output once its relative
time lock has passed (`punish.rs`, `Some(punish_timelock)`). After the
punish time lock both are valid and the chain takes whichever is mined
first; a refund that loses has still revealed the refunding party's key
share.

Here the race is on LEZ. The single sequencer orders the two transactions:

- **The refund lands first.** The escrow pays the Taker. The refund's
  completed signature reveals the Taker's share; the Maker's punishment is
  refused on chain (the escrow is `Refunded`), and the Maker sweeps its
  Monero back with that share. Both refunded: F6 holds.
- **The punishment lands first.** The escrow pays the Maker and the Taker's
  refund is refused. That refund's signature may have been seen in the
  sequencer's mempool, and with it the Taker's share, so whoever saw it can
  help the Maker get its own Monero back. The Taker had already lost the LEZ;
  the share gives the Maker nothing of the Taker's. This is the outcome
  ADR 0217 already accepted for a Taker that does not act before `P`, with
  its Monero leg no worse.

The Nodes are changed so that neither party is surprised by the race:

- The Taker Node (`crates/taker-node/src/taker_service/xmr_supervisor.rs`)
  sends tag 16 from `R` and keeps sending a refund not yet final, also past
  `P`, until it is final. Before completing or sending it, it reads the
  escrow at the sequencer tip, as before: a claim or punishment there
  (`Claimed`) holds the refund back for good, so the Taker's share is not
  handed to a Maker that already holds the LEZ. Past `P` with no claim
  authorised, the supervisor looks for the punishment, and a swap reads
  `punished` only once tag 17 is final, never on the clock alone. Until
  then a funded swap past `P` with no refund sent reads
  `xmr_refund_racing_punishment`, with the refund offered.
- The Maker actor (`crates/maker-node/src/bin/xmr-maker-actor.rs`) assumed
  that nothing moved the escrow after `P` and drove an unreconciled
  punishment again for good. It now looks for the Taker's finalized refund
  before each new attempt: a refund final first makes the punishment give
  way, and the actor sweeps its Monero back with the share tag 16 revealed.
  The workflow journal (`crates/swap-store/src/xmr_effect_workflow_journal.rs`)
  lets an unreconciled Punish branch give way once to Refund, as it already
  let an unreconciled Claim branch give way.
- The bridge protocol's finalized-facts check and the sidecar's finalized
  XMR observation accept a tag 16 in a block at or after `P`.

### 3. What happens when the Maker never funded?

Nothing of the Maker's is at stake: its actor ends `expired` and the
reference Maker never punishes a swap whose funding it did not invoke. The
Taker's refund is now valid from `R` for as long as no punishment lands, so
on such a swap it has no deadline at all against the stock Maker: the Taker
Node refunds by itself from `R`, or whenever it is next running, and the
owner can refund from `R` on any later day. A Maker running other software
can still send tag 17 from `P` on a swap it never funded (TM-0031); the
Taker keeps its LEZ by refunding first, which its Node does from `R`.

Both-claim-or-both-refund is kept on every path where a party acts in time,
exactly as before: tag 15 is valid only before `R` and tag 16 only from `R`,
so a claim and a refund never both land; tags 16 and 17 exclude each other
on the escrow. The punishment stays the one path where one party receives
and the other does not (ADR 0217, "Relation to RFP-003", F6), now reached
only when the Maker actually lands it before the Taker refunds.

## Decision

`RefundNativeXmr` (tag 16) is valid from `R` with no end; `PunishNativeXmr`
(tag 17) stays valid from `P`. The escrow ends on whichever lands first.
The Taker Node refunds from `R` until its refund is final or the escrow at
the tip shows the Maker's claim or punishment; the Maker gives way to a
refund that lands before its punishment and sweeps its Monero back. The
windows `C < R < P` in Stage A are unchanged, and so is `PublicStagenet`'s
minimum `P − R` of two hours: it is now the time the Taker has before a
Maker may start to race its refund, not the end of the refund.

## Alternatives considered

- **Keep the cutoff at `P` (ADR 0217 as it was).** No LEZ constraint
  requires it (question 1). It costs the Taker its LEZ on every swap where
  it misses `[R, P)` even when the Maker never punishes, and on an unfunded
  swap the stock Maker never does, so the LEZ stayed locked for good.
  Rejected.
- **COMIT's relative timing: a cancel tag that starts the refund, and a
  punishment a fixed time after the cancel is final.** It would add an
  escrow instruction and a transaction to every unwound swap, and the
  punish time would move with the cancel. It gives the same race once the
  punishment is open, so it changes nothing about safety that a fixed `P`
  on LEZ's own clock does not already give. Rejected.
- **No punishment: refund with no end, nothing after it.** A Taker that
  locks, lets the Maker fund and never authorises nor refunds would then
  hold the Maker's Monero locked at no cost (TM-0019); the punishment is
  what makes that cost the Taker its LEZ. Rejected.
- **Punishment only on a Maker's declaration of funding on LEZ before `R`.**
  The escrow cannot see Monero, so the declaration proves nothing: a
  cheating Maker declares for free. It would only constrain the stock Maker,
  which already never punishes an unfunded swap. Rejected.
- **Let anyone, or the Maker, submit the Taker's refund for it.** The refund
  needs the Taker's share to complete its adaptor presignature; only the
  Taker can produce it, and giving it away earlier would hand the Maker the
  Monero key. Not possible in this construction.

## Consequences

- The escrow program changes: ImageID `ca66e0dc…` becomes `c3aee02e…`
  (stripped guest ELF `45edd4bb…`, 489,020 bytes), pinned in both
  deployment manifests, the deployer, the provisional verifier, the sidecar's
  M4 facts and `market-bootstrap.sh`. Escrows created under `ca66e0dc…`
  keep the `[R, P)` window.
- On LEZ v0.4.1 the escrow handler (`lez/escrow/program/src/lib.rs`,
  `Message::RefundNativeXmr`) takes the same rule: the refund's window is
  open from R with no end, and the sidecar's finalized observation accepts a
  tag 16 from R. The v0.4.1 guest changes with it, and
  `lez/escrow/methods/guest/deployment-manifest.toml` pins the new guest.
- ADR 0217's flow keeps its four facts and its exception to the common flow;
  its sentence that the Taker's refund is "open only in `[R, P)`" is
  replaced by this ADR, and so are the departure from F5 it recorded (the
  refund now has no end; it can lose a race from `P`) and the Taker Node's
  `xmr_refund_not_final_by_punish_time` status, which is removed: a refund
  sent and not final reads `refund_in_progress` (actor phase
  `refund_in_flight`) before `P` and after it, for the Node still sends it
  and nothing needs the owner.
- The Taker Node's statuses: `xmr_refund_racing_punishment` (new, past `P`,
  refund offered; the row reads `refund_available`, not `attention_required`:
  the Node sends the refund itself, and only a final punishment ends it), `punished` only on a final tag 17 (actor phase
  `punished`), `xmr_watching_for_maker_claim` removed (past `P` after tag 14
  the refund is offered too, and the tip read keeps it back if the Maker
  claimed). The Taker CLI and the desks say that from `P` the refund races
  the punishment.
- `refund_window_closing` from `R + (P − R)/2` stays: from `P` a refund can
  lose, so the owner is warned before.
- A refund that loses the race has revealed the Taker's share to whoever saw
  it before it was refused. The Taker Node does not send once the tip shows
  the punishment; what remains is the sequencer's view of a refund sent in
  the last block before the punishment, as with every refund it sees
  (ADR 0217, "The refund and a claim the Taker cannot see").

## Threat-model delta

[TM-0031](../milestone-1/threat-model.md), the unfunded punishment, is
narrowed: a Taker loses its LEZ to a punishment on a swap the Maker never
funded only if the punishment lands before its refund, which its Node sends
from `R`; a Taker Node down through `P` no longer loses it by the clock, only
if a Maker running other software actually punishes first. No new entry.

## Evidence

Tests that fail on the parent (`09739088`) and pass with this change:
the escrow test `xmr_native_claim_refund_and_punish_are_atomic_and_disjoint`
(the refund window ended at `P`), the Taker supervisor test
`past_p_the_node_refunds_until_the_punishment_lands` (no refund was sent
past `P`), the workflow journal test
`an_unreconciled_maker_punishment_gives_way_only_to_the_refund` and the
Maker actor test `a_refund_final_first_after_p_wins_over_the_punishment`
(the punishment was driven again for good). The SDK lifecycle model has a
new path, `refunded_after_punish_time`.

The devnet scenarios `node:xmr:xmr-refund-after-punish-time:TakerSellsLez`
(the Maker's punishment held back, the Taker refunding after `P`, the Maker
sweeping back) and `node:xmr:xmr-maker-never-funds-late-refund:TakerSellsLez`
(the Taker Node down through `P` on a swap the Maker never funded, refunding
when it is back) are in the full tier. In the full regression at `c0e7fe66`
([regression-0.4.2-m4-review-2026-12-07-linux-x86_64](../evidence/regression-0.4.2-m4-review-2026-12-07-linux-x86_64/)),
both failed on their first try: the escrow and the Node's refund step
followed this ADR, but the Taker Node's view still read `attention_required`
for a refund sent and not final from `P`, which the harness takes as
terminal. `40b431bb` makes such a refund read `refund_in_progress`
(`refund_in_flight`) before and after `P`, and removes
`xmr_refund_not_final_by_punish_time` (Taker supervisor test
`a_refund_not_final_past_p_is_still_in_flight`). On it,
`xmr-maker-never-funds-late-refund` passed on its first try, and
`xmr-refund-after-punish-time` failed on its first try: a Taker Node back up
past `P` read `attention_required` (`xmr_refund_racing_punishment`) before
its first tick sent the refund. `294d103b` makes that row read
`refund_available`, the refund offered and the same reason, so that only a
final punishment ends the swap; a failing look for the Maker's claim still
needs the owner (Taker supervisor test
`past_p_with_no_refund_sent_the_row_is_refund_available_until_punished`). On
it, `xmr-refund-after-punish-time` passed on its first try: the Taker Node's
own refund past `P` landed while the Maker's punishment was held back, the
punishment gave way, and the Maker swept its Monero back. Every first try is
kept in that set.
