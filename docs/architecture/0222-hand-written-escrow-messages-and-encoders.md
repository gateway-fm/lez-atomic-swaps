# ADR 0222 — Hand-written escrow messages and encoders; SPEL is removed

Status: Accepted, 2026-12-01. Issue #107, question 3.

```mermaid
flowchart LR
    Crate["lez/escrow/program (lez-escrow)<br/>Message, EscrowState,<br/>derivations, fee constants"]
    Guest["guest lez_escrow<br/>actor_entrypoint! over the handler"]
    Sidecar["lez/sidecar<br/>transaction builders on lee types"]
    Deployer["lez-escrow-deployer"]
    Tests["engine tests under<br/>LEZ's state machine"]
    Crate --> Guest
    Crate --> Sidecar
    Crate --> Deployer
    Crate --> Tests
```

## Context

On LEZ v0.2 the escrow was a SPEL program: `#[lez_program]` generated the
entry point, the instruction encoding and an IDL, and the sidecar generated
its transaction builders from that IDL at build time (`spel-client-gen`).
SPEL has no release for the actor model of LEZ v0.4.1. A program on v0.4.1 is
one handler over a borsh message (`lee_core::actor_entrypoint!`), and a
transaction is one root call that names its actors itself.

## Decision

1. The escrow's interface is the borsh enum `lez_escrow::Message` (eleven
   variants) and the borsh struct `EscrowState`, written by hand in
   `lez/escrow/program`. The variant order is the wire encoding; variants are
   only appended.
2. The same crate builds for the host. The sidecar, the deployer and the
   tests take the message and state types, the account derivations
   (`escrow_account_id`, `witnessed_account_id`) and the fee constants from
   it. There is no IDL and no generated client.
3. Clients build transactions on LEZ's own types (`lee::public_transaction`)
   and name the declared actors, the admission evidence and the fee
   themselves.
4. The sidecar and the deployer reach the sequencer through a few JSON-RPC
   calls of their own over `lee` types. They do not depend on LEZ's `common`,
   wallet or node crates, which pull the whole node graph (libp2p, the Logos
   Blockchain crates, rapidsnark).

## Alternatives rejected

- *Wait for a SPEL that targets the actor model.* There is no date for one,
  and the interface is eleven messages.
- *Keep an IDL of our own and generate from it.* A second description of an
  interface that one Rust crate already gives every consumer in the tree.

## Consequences

- A change to the interface is a change to one crate, seen by every consumer
  at compile time. The wire tags and the state layout are pinned by tests.
- A client in another language has no IDL to generate from; it encodes borsh
  from the types' definitions.
- The dependency graphs of the escrow crates and the sidecar no longer hold
  SPEL, rapidsnark or libp2p.

## Verification

- `the_message_wire_tags_are_pinned`, `the_funded_state_encoding_is_pinned`
  (`lez/escrow/program/src/tests.rs`).
- `the_manifest_states_the_programs_surface`
  (`lez/escrow/methods/tests/deployment_manifest.rs`).
