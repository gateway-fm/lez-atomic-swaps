# ADR 0223 — An aggregate-signed escrow transaction is signed by the aggregate account alone, which pays its fee from a budget moved at funding

Status: Accepted, 2026-12-01. Changes how the witnessed claim of the BTC pair
([ADR 0030](0030-finalized-lez-funding-before-claim.md)) and the claim and
refund of the XMR pair
([ADR 0217](0217-xmr-taker-sells-lez-deviates-from-the-common-flow.md)) are
built on LEZ v0.4.1. The swap flows do not change.

```mermaid
sequenceDiagram
    participant D as Depositor
    participant E as Escrow account
    participant A as Aggregate account
    participant C as Claimant
    Note over D,C: before either chain locks: both parties sign the exact claim message with the aggregate key
    D->>E: FundNative (amount)
    D->>A: fee budget, in the same transaction
    Note over C: learns the completed signature (adaptor secret)
    C->>E: claim, signed by A alone at nonce 0, fee paid by A
    E->>C: amount
```

## Context

The BTC pair's LEZ claim and the XMR pair's LEZ claim and refund are
authorised by an aggregate BIP-340 key: both parties sign the exact
transaction message before either chain locks, and completing the signature
later reveals the secret that settles the other chain.

On LEZ v0.2 that message had one signer, the aggregate account, and cost
nothing. LEZ v0.4.1 changes three things:

- Every transaction declares a fee, and the payer must be one of its signers.
- The value a signer signs covers every signer's nonce and the key each
  signer rotates to.
- A transaction whose action fails is included, charged its whole gas limit,
  and advances its signers' nonces.

A second signer that pays the fee would have to be named, with its nonce,
in bytes fixed before the locks. The Maker runs several swaps from one
account ([ADR 0219](0219-one-gate-for-the-maker-accounts-lez-transactions.md));
its nonce at claim time is not known then.

## Decision

1. **The aggregate account is the transaction's only signer and its fee
   payer.** The message names `nonces = {aggregate account: 0}`, a fee
   declaration paid by the aggregate account (`ESCROW_GAS_LIMIT`, no tip,
   `max_fee = WITNESSED_FEE_BUDGET`), the escrow account's and the aggregate
   account's admission evidence, and the aggregate key as the key the account
   rotates to. Its bytes, and so the value both parties sign, are fixed by
   the agreement: the value is the message's hash keyed with the chain's zone
   (the hash of its channel id and genesis block hash, both in the agreement)
   and the aggregate key's commitment.
2. **Funding pays the budget.** `FundNative` moves, with the escrowed amount
   and from the depositor, `WITNESSED_FEE_BUDGET` to each aggregate account
   of the escrow: one for a witnessed escrow, two (claim and refund) for an
   XMR escrow. The budget is the `max_fee` of the one transaction the account
   signs, so the transaction is affordable at any base fee up to the declared
   ceiling. The budgets are in the escrow's state; an observer accepts a
   funding only if they are exactly the constant.
3. **The budget is a constant, not a term.** `WITNESSED_FEE_BUDGET` =
   (`ESCROW_GAS_LIMIT` + a bound on the transaction's size) × the price
   ceiling = 6,531,072 units. No agreement or profile changes.
4. **An aggregate-signed transaction is never sent to find out.** Included
   and reverted, it burns nonce 0, and the signature both parties made is for
   nonce 0 only: that ending is gone for good. A client sends one only after
   it has read, at a finalized block, the state the transaction needs and
   seen that the block time leaves the window.

## Why it is safe

- Only the aggregate key spends from the aggregate account, and the only
  message it ever signs is the agreed one. The budget cannot be taken by
  either party alone.
- The claimant needs no LEZ of its own to claim: the fee is on the aggregate
  account when the escrow is funded, in the same transaction.
- A funding that cannot pay a budget fails as a whole.
- A claim that reaches the chain after the refund time reverts, as it was
  never included on v0.2; the refund path is untouched by it.

## Alternatives rejected

- *The claimant co-signs and pays.* The claimant's nonce and next key would be
  inside bytes signed before the locks.
- *The claimant tops the aggregate account up before claiming.* One more
  transaction of a role account in the most time-critical step, and a party
  buying LEZ would need LEZ first.
- *A negotiated budget.* A new term in every agreement, for a number that
  follows from two constants.

## Consequences

- A swap with an aggregate-signed ending costs its depositor one budget per
  aggregate account on top of the amount. What the fee does not use stays on
  the aggregate account: no key can sign for it again. At the minimum base
  fee of 8 per unit a witnessed claim's 21,122 executor cycles and its bytes
  come to under 200,000 of the 6,531,072 units.
- If the base fee stays above the price ceiling (eight times the minimum)
  for a whole claim window, the claim cannot be included; the swap then ends
  by its refunds.
- A hashlock claim (ZEC) is signed by the claimant, who pays its fee: a
  party claiming LEZ under a hashlock needs a LEZ balance for one fee.

## Verification

- `funding_pays_each_aggregate_accounts_fee_budget_from_the_depositor`,
  `the_witnessed_fee_budget_is_the_declared_max_fee`
  (`lez/escrow/program/src/tests.rs`).
- `a_witnessed_claim_is_one_aggregate_signature_at_nonce_zero`,
  `a_musig2_aggregate_signature_claims`,
  `an_xmr_escrow_claims_only_after_the_partial_and_refunds_from_the_refund_time`,
  `every_escrow_message_fits_the_declared_gas_limit`
  (`lez/escrow/methods/tests/escrow_engine.rs`).
