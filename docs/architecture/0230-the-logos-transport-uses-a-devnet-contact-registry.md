# ADR 0230 — The Logos transport uses a contact registry of the devnet's own

Status: Accepted, 2026-12-02. Amends [ADR 0229](0229-the-devnet-publishes-nothing-to-the-chat-contact-registry.md)
point 4.

```mermaid
flowchart LR
    M["Maker Basecamp<br/>chat_module 0.4.0"] -- "POST/GET /v1/account, /v0/keypackage" --> R["&lt;lane&gt;-chat-registry:7400<br/>scripts/chat-registry.py (store)"]
    T["Taker Basecamp<br/>chat_module 0.4.0"] -- "POST/GET" --> R
    M <-- "Delivery, private cluster" --> T
```

## Context

ADR 0229 pointed every Basecamp of the devnet at a contact registry nothing
listens on, so chat_module 0.4.0's `init()` fails and the Logos transport
(offers over Delivery, a take's rounds over Chat) cannot run. The devnet
regression's three `ui:*:logos-happy` tests use that transport. All three
passed on the 0.5.0 product
([regression-0.5.0-2026-11-27-linux-x86_64](../evidence/regression-0.5.0-2026-11-27-linux-x86_64/)).
On LEZ v0.4.1 the first one failed in the regression preflight: "the Maker's
Delivery node did not start". The owner ruled that the three tests stay in
`regress.sh full`: either the transport is made to work on the devnet or the
failure is recorded.

The registry is three HTTP calls (logos-chat `25f062ab`, the revision
chat_module 0.4.0 pins: `extensions/components/src/http_auth_client.rs`,
`contact_registry/store.rs`):

- `POST /v1/account/<addr>` with the account's signed log, `GET` it back
  (404 when none);
- `POST /v0/keypackage` with `{device_id, payload, signature}`, and
  `GET /v0/keypackage/<device_id>` answering `{payload, signature}`.

The client verifies everything it reads: an account log against the address
it asked for (`AccountRecord::new`), a key package's signature against the
device key it asked for (`ContactRegistry::retrieve`).

## Decision

1. `deploy/scripts/chat-registry.py` serves those three calls: it keeps the
   last account log and key package posted for each address and device, in
   memory, refuses what does not have the client's shape, and checks no
   signature.
2. `compose.yaml` runs it as the `chat-registry` service, profile `logos`,
   container `<lane prefix>-chat-registry` on the stack network, read-only,
   no published port. It runs in the Maker image because that image has
   python3; it mounts only the script.
3. `compose.logos.yaml` points both role Basecamps at
   `http://<lane prefix>-chat-registry:7400`. `ui-e2e.sh` starts the registry,
   healthy, before it recreates the Basecamps on the Logos transport;
   `down.sh` and `lanes.sh` stop it with the rest.
4. The direct transport is unchanged: its Basecamps keep the loopback address
   of ADR 0229, and Chat's `init()` still fails there.
5. `deploy/tests/test_chat_registry.py` fails if a deploy file names any
   registry other than loopback or this one, if the Logos transport stops
   naming it, or if the service gains a published port or loses its profile.
   `test_chat_registry_service.py` tests the store.

## Alternatives rejected

- **Logos's public registry.** It is a write outside the devnet; the owner's
  rule for this devnet forbids it (ADR 0229).
- **Drop the three tests from `regress.sh full`.** The owner refused it: they
  ran on the 0.5.0 product, and leaving them out would hide a regression.
- **`RegistryPublishMode::Delivery`.** The library can publish key packages
  over Delivery, but reads stay on HTTP, and chat_module 0.4.0 hard-codes the
  HTTP mode: it would need a patched module.
- **A registry that verifies signatures.** It would need the account-log
  codec in Python or a Rust service with its own build. The clients already
  refuse anything not signed by the key they asked for, so on a private
  devnet whose only writers are its two Basecamps it would refuse nothing
  more.

## Consequences

- The Logos transport runs on the LEZ v0.4.1 devnet again, against this
  registry, not Logos's. The registry's behaviour on write (what it refuses,
  whether it keeps older logs, rate limits) is not Logos's; a run on it does
  not show that the public registry accepts what the desks publish.
- The registry holds nothing across a restart. A Basecamp publishes its
  account and key package at each `init()`, so a restarted registry is
  refilled when the Basecamps restart, not before.
