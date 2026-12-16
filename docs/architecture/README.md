# Architecture decision log

ADRs are append-only. Superseded decisions remain here and link to their
replacement. Every new ADR records its threat-model delta or states that none
applies; the [threat model](../milestone-1/threat-model.md) is re-validated at
each milestone gate.

```mermaid
flowchart TB
    Scope["0001 Scope"] --> Ports["0002 Ports/adapters"]
    Ports --> Persistence["0003 Persistence"]
    Ports --> Zcash["0004 Zcash stack"]
    Ports --> Docker["0005 Isolated E2E"]
    Scope --> LEZ["0006 LEZ semantics"]
    Ports --> RPC["0007 Maker RPC"]
    Scope --> Direction["0008 Bidirectional ordering"]
    Direction --> Bitcoin["0009 Bitcoin refund"]
    Direction --> Deadlines["0010 Typed deadlines"]
    LEZ --> Deadlines
    Deadlines --> Recovery["0011 Recovery triggers"]
    LEZ --> Custody["0012 Escrow custody"]
    Ports --> SDK["0013 SDK layering"]
    Persistence --> SDK
    Persistence --> RPC
```

| ADR | Decision | Status |
|---|---|---|
| [0001](0001-authoritative-scope.md) | Live RFP plus accepted issue #112 define BTC/XMR/ZEC scope | Accepted |
| [0002](0002-ports-and-adapters.md) | Explicit protocol core with ports/adapters around external systems | Accepted |
| [0003](0003-sqlite-persistence.md) | SQLite/`rusqlite` persistence behind a repository port | Accepted, crash validation pending |
| [0004](0004-zcash-stack.md) | Zebra plus local canonical transaction construction; selective Zallet use | Accepted |
| [0005](0005-docker-isolation.md) | Per-run Compose project, networks, volumes, and ephemeral ports | Accepted |
| [0006](0006-lez-upstream-semantics.md) | Pin LEZ behavior and verify source assumptions executablely | Accepted |
| [0007](0007-maker-local-rpc.md) | Authenticated local JSON-RPC with a transport-hardening gate | Accepted, production transport pending |
| [0008](0008-bidirectional-role-ordering.md) | Separate product direction from reviewed pair funding capability | Accepted; XMR is LEZ-first only; ZEC claim/refund order superseded by [0216](0216-zec-taker-reveals-first-in-both-directions.md) |
| [0009](0009-bitcoin-refund-path.md) | Taproot key-path cooperative claim with script-path CSV refund | Accepted, M3 validation pending |
| [0010](0010-typed-cross-chain-deadlines.md) | Typed consensus clocks plus conservative cross-chain safety bounds | Accepted for deadline legs; XMR superseded by 0011 |
| [0011](0011-event-gated-recovery.md) | Recovery uses typed deadlines or canonical events; XMR has no native timelock | Accepted and represented in core/RPC/CLI |
| [0012](0012-lez-escrow-custody.md) | Split metadata PDA from native vault or required custom-token ATA | Superseded by ADR 0221 (LEZ v0.4.1) |
| [0013](0013-sdk-layering.md) | Deterministic common core plus complete per-pair async facades | Accepted for Logos review |

## Submission series

This focused branch also carries the decision ranges needed to review the M3
Bitcoin implementation and M6 Basecamp surface. Numbers between the ranges
belong to milestones outside this package and are intentionally not reproduced
here.

| Range | Focus |
|---|---|
| [0029](0029-m3-bitcoin-local-poc-entry.md)–[0052](0052-bind-private-demo-videos-to-actual-node-evidence.md) | M3 Bitcoin entry, exact lock/claim evidence, adaptor security properties, recovery, replay, concurrency, and demo evidence |
| [0128](0128-enter-m6-through-current-basecamp-qml.md)–[0147](0147-isolate-basecamp-role-packages-over-owner-services.md) | M6 role services, terminal actions/refunds, Basecamp toolchain pinning, and isolated packages |
| [0210](0210-route-role-agreement-chat-over-logos-chat.md)–[0211](0211-discover-offers-over-logos-delivery.md) | App-lifetime Logos Chat negotiation and signed Delivery offer discovery |
| [0212](0212-version-runtime-components.md) | Checked runtime profiles, symmetric public names, and least-privilege demo launch |
| [0213](0213-nodes-own-the-btc-lifecycle.md) | The Maker and Taker Nodes own the whole BTC↔LEZ lifecycle; no runner on the user path |
| [0214](0214-third-party-owner-api.md) | Third-party maker/taker API boundary and revision-guarded publication |
| [0215](0215-publish-prebuilt-images-and-basecamp-packages.md) | Prebuilt arm64 stack images, the release bundle with `start.sh`, and the Basecamp apps as Logos catalog modules |
| [0216](0216-zec-taker-reveals-first-in-both-directions.md) | ZEC follows the common flow: the Taker holds the preimage and claims the Maker-funded leg first in both directions; supersedes ADR 0008's ZEC order |
| [0217](0217-xmr-taker-sells-lez-deviates-from-the-common-flow.md) | XMR `TakerSellsLez` keeps the COMIT order (the Taker authorises, the Maker claims LEZ first) as the one exception to the common flow; XMR offers no `TakerSellsForeign`; its refund window amended by [0218](0218-xmr-refund-stays-valid-until-the-punishment-lands.md) |
| [0218](0218-xmr-refund-stays-valid-until-the-punishment-lands.md) | The XMR refund (tag 16) is valid from R with no end and races the punishment (tag 17) from P; whichever lands first ends the escrow |
| [0219](0219-one-gate-for-the-maker-accounts-lez-transactions.md) | One gate for every LEZ transaction of the Maker's account: follow-up claims first and never behind a lock, locks one at a time, a submitted claim's hold bounded, the capacity as the queue bound |
| [0220](0220-an-unfunded-zec-swap-gives-its-place-up.md) | An accepted ZEC `TakerSellsLez` swap whose Taker has not locked gives its place up after the Taker-lock window; a late lock is funded only while a place is free |
| [0221](0221-one-escrow-actor-per-swap-with-its-custody.md) | LEZ v0.4.1: one escrow actor per swap on the program-derived account of the program address and the swap id, with the native custody on the same account; funding is one transaction with the depositor's lent grant; the program is identified by an immutable header of the pinned image id (replaces ADR 0012) |
| [0222](0222-hand-written-escrow-messages-and-encoders.md) | The escrow's interface is a hand-written borsh message enum in one crate that every consumer uses; SPEL, the IDL and the generated client are removed |
| [0223](0223-aggregate-signed-escrow-transactions-pay-their-own-fee.md) | An aggregate-signed claim or refund is signed by the aggregate account alone at nonce 0 and pays its own fee from a constant budget that funding moves from the depositor; it is never sent speculatively |
| [0224](0224-devnet-accounts-are-funded-at-genesis.md) | Devnet accounts are funded by genesis `supply_account` actions from their initial keys; the vault claim is removed everywhere; funding a role on a public network is the operator's bridge deposit |
| [0225](0225-all-three-pairs-move-to-lez-v0-4-together.md) | BTC, ZEC and XMR move to LEZ v0.4.1 in one change with the claim-authority families unchanged; the escrow holds native LEZ only; the v0.1.2 and v0.2.0 lanes are removed |
| [0226](0226-the-wallet-signs-a-transaction-message.md) | The role's wallet signs a LEZ transaction message whose only signer is the role account and recomputes the signed value itself; it no longer signs a caller's hash. The patched `lez_core` is still carried and any same-user process can still reach the signer (issue #197) |
| [0227](0227-the-desks-run-on-basecamp-0-4-with-module-backends.md) | The four desks run on Basecamp 0.4.0 (protocol 0.9.0); each desk's backend is the core module `<desk>_backend` built by the module builder Basecamp 0.4.0 builds its apps with (`c1572d8f`), not a ui-host backend |
| [0228](0228-packages-are-installed-as-basecamp-0-4-verifies-them.md) | The images install each package as Basecamp 0.4.0's package manager does and verifies: variant files, `assets/`, the manifest as packaged and the variant name; the bare-name dependency rewrite for Basecamp 0.2.0 is removed |
| [0229](0229-the-devnet-publishes-nothing-to-the-chat-contact-registry.md) | Every Basecamp of the devnet names a loopback Chat contact registry nothing listens on, so chat_module 0.4.0 publishes nothing outside the devnet; Chat init fails, the direct transport does not use Chat, and the Logos transport is not run on LEZ v0.4.1 |
| [0230](0230-the-logos-transport-uses-a-devnet-contact-registry.md) | The Logos transport's Basecamps use a contact registry of the devnet's own (`chat-registry`, a store; the clients verify what they read), so its three regression tests run on LEZ v0.4.1; the direct transport keeps ADR 0229's loopback address |
| [0231](0231-resend-an-exact-lez-claim-that-did-not-land.md) | A BTC swap's exact LEZ claim still absent after a failed or ambiguous send is sent again as the same bytes, the revealing claim only inside its claim window; amends the no-rearm rule of ADRs 0033 and 0036 for that one effect (issue #174) |

The [system architecture](system-architecture.md) and
[deployment/RPC map](deployment-components-and-rpcs.md) are the detailed M3
references; the deployment map's first section is the current PR #120 stack
(LEZ network, signers and Nodes in Basecamp). The
[Logos-native packaging note](logos-native-packaging.md) records what the
official Logos tools do with these packages outside Compose. The shorter [M3+ product diagrams](../diagrams.md) show only the
LEZ/BTC stack exercised by this submission.
