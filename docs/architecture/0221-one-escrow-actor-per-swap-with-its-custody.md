# ADR 0221 — One escrow actor per swap, with the custody on the same account

Status: Accepted, 2026-12-01. Replaces
[ADR 0012](0012-lez-escrow-custody.md) (escrow metadata split from asset
custody) for LEZ v0.4.1. Issue #107, question 2.

```mermaid
flowchart LR
    subgraph Account["escrow account = PDA(program address, swap id)"]
        State["escrow program's actor state<br/>terms, authority, status"]
        Balance["native token's actor state<br/>the custody"]
    end
    Depositor -->|"FundNative: native Transfer<br/>with the depositor's lent grant"| Balance
    State -->|"custody transfer under the swap-id seed"| Balance
    Balance -->|"claim"| Claimant
    Balance -->|"refund"| Depositor
```

## Context

LEZ v0.4.1 replaces the account-rewriting model of v0.2 with actors. An
account holds one state per program (`actor_states`), a handler receives one
message and sees only its own state on one account, and anything else is
asked of the program that owns it by message. The native balance is the
native token's actor state on an account; only that program writes it. A
program is addressed by the account that holds its header, not by its image
id, and there is no account "claiming" and no `program_owner`.

The v0.2 escrow kept metadata on one program-derived account and the funds on
a second, initialised through the authenticated-transfer program, read both
balances directly, and moved funds by handing account values to chained
calls. None of that exists on v0.4.1. The tag has no token, associated-token
or authenticated-transfer program.

## Decision

1. **One account per swap.** The escrow account is
   `AccountId::for_public_pda(program address, PdaSeed(swap id))`. It carries
   the escrow program's `EscrowState` and, as the native token's state on the
   same account, the custody. There is no second account.
2. **One actor does the whole transition.** Every message goes to the escrow
   actor on that account. The program sends itself nothing, so it has no
   internal message to guard.
3. **Funding is one transaction.** `FundNative` requires the grant over the
   depositor's native balance, which the depositor's signature gives the
   transaction's root call, and sends the native `Transfer` to that balance
   with the grant attached. The transfer and the status change are one
   transaction: if the transfer fails, nothing changes.
4. **Every ending is a custody transfer of the escrowed amount.** The native
   token accepts a transfer out of a program-derived account only from the
   program that holds its seed, so only this program moves the custody.
5. **"X signed" is a grant over X's actor of this program.** A claim, an
   initialisation or an XMR authorisation checks the grant over
   `(X, escrow program)`. A transaction declares that actor with signer
   authority; it does not hand the program X's balance. Only funding asks for
   the balance grant.
6. **Time locks are validity windows**, as before: claim and funding in
   `..refund_at`, refund from `refund_at`, the XMR refund from `refund_at`
   with no end (ADR 0218), punishment from `punish_at`, checked by the
   sequencer against the including block's timestamp.
7. **Native only.** The token instructions are removed.
8. **The program is identified by its header.** A program address is the
   escrow only if its loader header carries the pinned image id and is
   immutable. A mutable header lets its deployer put other code behind the
   address that holds the custody, so a counterparty refuses it.

## What the program cannot see, and what follows

- It cannot read the custody balance. It records the amount it moved in and
  pays exactly that amount out. Anything a third party credits to the escrow
  account stays there: it belongs to no party of the swap and blocks nothing.
  (On v0.2 a pre-credited custody blocked initialisation, and every ending
  swept the whole balance, TM-0032. Neither applies.)
- A native credit lands in the same transaction only if the transaction
  declares the receiving balance actor. The engine refuses a funding that
  does not declare the escrow's balance, since the transfer cannot be
  delivered. An observer still accepts "funded" only when the state says so
  **and** the account's native balance is at least the amount: both are read
  from the same account at the same finalized block.

## Alternatives rejected

- *A separate custody account, as on v0.2.* Two derivations, two admissions
  and a second actor for nothing: the account already has a slot for the
  native balance.
- *The user's own transfer followed by a notification to the escrow.* Two
  transactions for a funding, with a state in between where funds have moved
  and the escrow does not know. The lent grant makes it one.
- *Reading the balance through the native token's `ReadState` reply.* A
  second handler step and a pending phase in the state, to learn a number the
  program already knows.
- *Sweeping extra credits to the ending's recipient.* Needs the balance read
  above; the credits are not the swap's.

## Consequences

- Derivations change everywhere: the escrow account comes from the program's
  address and the swap id; the custody account is the escrow account.
- A swap's escrow under one deployment is not its escrow under another: the
  program address is part of every agreement.
- A reverted transaction is included and charged on v0.4.1 (v0.2 never
  included one). The program's refusals are therefore visible on chain as
  failed receipts; clients check state before they send.

## Verification

- The handler's rules: `lez/escrow/program/src/tests.rs` (24 tests).
- The built guest under LEZ's own state machine, with signed transactions:
  `lez/escrow/methods/tests/escrow_engine.rs`, among them
  `funding_is_atomic_with_its_transfer`,
  `only_the_escrow_program_moves_the_custody`,
  `a_third_party_credit_neither_blocks_the_swap_nor_leaves_with_it`,
  `a_funding_that_does_not_declare_the_custody_balance_is_refused`,
  `the_refund_time_separates_claim_from_refund`,
  `an_escrow_of_one_deployment_is_not_an_escrow_of_another`.
- The header check: `only_an_immutable_header_of_the_pinned_image_id_is_the_escrow`
  (`lez/escrow/deployer/src/tests.rs`).
