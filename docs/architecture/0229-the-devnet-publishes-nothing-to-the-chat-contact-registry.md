# ADR 0229 — The devnet publishes nothing to Chat's contact registry

Status: Accepted, 2026-12-01. Point 4 amended by
[ADR 0230](0230-the-logos-transport-uses-a-devnet-contact-registry.md), 2026-12-02.

```mermaid
flowchart LR
    D["desk backend"] -- "init()" --> C["chat_module 0.4.0"]
    C -- "publish account" --> R["LOGOS_CHAT_CONTACT_REGISTRY_URL<br/>http://127.0.0.1:9 (nothing listens)"]
    C -. "default, not used" .-> P["Logos's public contact registry"]
    T["Taker desk"] -- "direct transport: offers, take" --> N["Maker Node socket"]
```

## Context

chat_module v0.4.0, the Chat release Basecamp 0.4.0's desks are built
against ([ADR 0227](0227-the-desks-run-on-basecamp-0-4-with-module-backends.md)),
publishes its account to a contact registry when `init()` runs, and fails
`init()` when the registry cannot be reached. Its default is Logos's public
registry; `LOGOS_CHAT_CONTACT_REGISTRY_URL` names another. No registry can be
run on the devnet: none is published to run.

The owner's rule for this devnet is that nothing is written outside it. The
desks' Logos Chat bridge calls `init()` whenever a desk opens.

## Decision

1. Every Basecamp of the stack names a registry nothing listens on,
   `http://127.0.0.1:9`: the basecamp-ui image sets it, and `compose.yaml`
   sets it again for the two role Basecamps. `deploy/tests/test_chat_registry.py`
   refuses any deploy file that names a registry that is not loopback, or the
   public registry's domain.
2. Chat's `init()` therefore fails on the devnet. The desk shows its Chat as
   failed ("error: chat init failed"); nothing else in the desk depends on it.
3. The **direct transport** (the default: the Taker reaches the Maker's Node
   through the shared socket) carries offers and every round of a take
   without Chat, so the devnet's Node and desk tests run on it unchanged.
4. The **Logos transport** (`compose.logos.yaml`: offers over Delivery, the
   take's rounds over Chat) needs a reachable contact registry. It is not run
   on LEZ v0.4.1. *Amended by ADR 0230:* the Logos transport names a registry
   of the devnet's own, `compose.yaml`'s `chat-registry`.

## Alternatives rejected

- **Use the public registry.** It is a write outside the devnet.
- **Skip `init()` in the direct transport.** The bridge would need a second
  mode for the same desk, and the failure is already contained: the result
  is the same with less code.
- **Run a registry of our own.** No registry service is published to run.

## Consequences

- On the devnet a desk's Chat status reads as failed. The swap flow is the
  same as before.
- The Logos transport stays unverified on LEZ v0.4.1 until a registry that may
  be written is available (submission/LIMITATIONS.md, "LEZ v0.4.1"). *Since
  ADR 0230 it runs against the devnet's own registry.*
