# ADR 0224 — Devnet accounts are funded at genesis; the vault claim is removed

Status: Accepted, 2026-12-01. Issue #107, question 4.

```mermaid
flowchart LR
    Secret["32-byte account secret"] --> Key["initial key<br/>(key type + commitment)"]
    Secret --> Id["account id"]
    Key --> Genesis["devnet genesis<br/>supply_account action"]
    Genesis --> Balance["native balance of the account<br/>before the first block"]
```

## Context

On LEZ v0.2 a devnet account got its LEZ in two steps: the genesis credited a
vault account derived from the owner, and the owner claimed it with a
transaction to the vault program. The sidecar planned and journaled that
claim, the bridge protocol had an operation for it, and the wallet tools
image a script.

LEZ v0.4.1 has no vault, faucet or pinata program. A local chain mints only
at genesis: a `supply_account` action credits a public account named by its
initial key. On a public network funds enter by a bridge deposit from the
Bedrock chain, which no component of this project makes.

Every transaction on v0.4.1 pays a fee, so an account that only deploys,
signs a heartbeat or claims needs a balance too.

## Decision

1. The devnet's genesis lists a `supply_account` action for every account
   that sends a transaction: the Maker and the Taker of every lane, the
   wallets, the heartbeat sender and the escrow's deployer. Each is named by
   the initial key of its secret
   (`lee::signature::initial_key`, 33 bytes: the key type and the key
   commitment).
2. The vault claim is removed everywhere: the sidecar's planner and effect
   journal for it, its tools, the bridge protocol's operation, the wallet
   tools image's script and the bootstrap step.
3. An identity is a 32-byte account secret. Its account id and its initial
   key are derived from it; the identity tool prints both, so the genesis can
   be written before the chain exists.
4. Funding a role on a public LEZ network is the operator's: a bridge deposit
   to the role's account. The Nodes start from an account that holds LEZ and
   do not acquire it.

## Alternatives rejected

- *A funding account that transfers to each role after the chain starts.*
  One more transaction per account and a bootstrap that must wait for each,
  for balances the genesis can state.
- *A faucet program of our own.* A program to write, deploy and trust, used
  only by a devnet that can write its own genesis.

## Consequences

- A devnet account's balance is in the genesis; a chain that was started
  without an account cannot fund it later except by a transfer from one that
  has funds.
- The devnet's balances are far larger than on v0.2 (10^12 units per
  account): a reverted transaction costs its whole gas limit, and a witnessed
  escrow moves a fee budget of 6,531,072 units
  ([ADR 0223](0223-aggregate-signed-escrow-transactions-pay-their-own-fee.md)).
- No run of this project has funded an account on a public LEZ v0.4 network.
