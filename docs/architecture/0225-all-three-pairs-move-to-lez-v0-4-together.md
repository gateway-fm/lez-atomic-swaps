# ADR 0225 — All three pairs move to LEZ v0.4.1 together; no token escrow

Status: Accepted, 2026-12-01. Issue #107, questions 1 and 5.

```mermaid
flowchart LR
    BTC["BTC: one aggregate witness"] --> Escrow["one escrow program<br/>native LEZ only"]
    ZEC["ZEC: SHA-256 preimage"] --> Escrow
    XMR["XMR: two aggregate witnesses,<br/>claim partial, punish time"] --> Escrow
    Escrow --> Chain["one LEZ v0.4.1 devnet chain"]
```

## Context

Issue #107 asked whether the port to LEZ 0.4 should carry everything at
once, or native LEZ and the witnessed BTC path first with tokens and Monero
later. Its first reading of the work, made against an unmerged branch, held
up against the `v0.4.1` tag in most points and not in one:

- Right: the escrow is rewritten as an actor; program identity, encoding,
  fees, deployment and account reads all change; SPEL does not target the
  model; the token, associated-token, vault and faucet programs are gone.
- Not so: funding, claiming and refunding did not become several messages
  each. A root call holds the grants of its transaction's signers and may
  lend them, so funding stays one transaction
  ([ADR 0221](0221-one-escrow-actor-per-swap-with-its-custody.md)).

The port targets tag `v0.4.1`, not `v0.4.0`: no Logos module release builds
against `v0.4.0` (`lez_core` 0.8.0 and `blockchain_module` 0.4.0 target
`v0.4.1`). What `v0.4.1` changes against `v0.4.0` for this project: every
signature is bound to a zone, the hash of the chain's channel id and genesis
block hash, so a signature made for one chain authorises nothing on another;
the program loader caps a program's loadable segments and memory; the
zone SDK moves to v0.2.1 and the Bedrock node to 0.4.0.

## Decision

1. BTC, ZEC and XMR move in one change. They share one escrow program, one
   sidecar and one devnet chain; a release that ran some pairs on v0.2 and
   others on v0.4 would run two LEZ chains, two escrows and two sidecars.
2. The three claim-authority families are kept as they were: a SHA-256
   preimage (ZEC), one aggregate witness (BTC), two aggregate witnesses with
   a published claim partial and a punishment time (XMR). Who locks first,
   who claims first and which refund matures first do not change for any
   pair or direction.
3. The escrow holds native LEZ only. The token instructions, the token
   routes of the bridge protocol and the token classifiers of the sidecar
   are removed: v0.4.1 has no token program to hold a token in.
4. The lanes that existed only for older LEZ models are removed and not
   ported: the v0.1.2 sidecar, escrow and standalone harness, and the v0.2.0
   sequencer reproducers. What the reproducers checked, the upstream
   semantics the escrow relies on, is checked on v0.4.1 by running the built
   guest under LEZ's own state machine
   (`lez/escrow/methods/tests/escrow_engine.rs`).

## Consequences

- No component of the tree names LEZ v0.2 or v0.1.2 as a dependency.
- A LEZ token cannot be swapped. It needs a token program on the target
  network and escrow messages for it.
- The RISC Zero pin follows LEZ v0.4.1: 3.1.0. The exemptions for the yanked
  3.0.x releases are gone (issue #184).
