# LEZ/BTC architecture and atomic flow

These diagrams describe the bilateral Bitcoin milestone and the private-local
M3+ product stack on `main`. The construction is a conditional atomic
swap across two independent ledgers; it is not a single cross-chain
transaction.

## Running product stack

Each party runs one Basecamp holding its desk, its LEZ signer and its Node: the
desk starts the role's LEZ wallet in Basecamp's `lez_core` and has Basecamp's
`lez_swap_node` serve that wallet's signer socket and launch and supervise the
Node. The desk drives that Node, and the Nodes settle the swap
themselves (ADR 0213): the Taker Node reserves the lot with the Maker Node over
its owner-local Chat socket, plans its Bitcoin funding from its own Core
wallet, prepares its LEZ claim through a per-swap sidecar, runs the adaptor
signing ceremony and activates its actor; each Node then drives its own actor
against the standing chains. Nothing outside the two Nodes and their wallets
holds swap authority; no service holds the host Docker socket. The LEZ devnet
is one more Basecamp, whose LEZ Network desk starts `blockchain_module` and
`lez_indexer_module`, plus the sequencer as a plain service.

```mermaid
flowchart LR
    subgraph MAKER_BC["Maker's Basecamp (maker-node, VNC :5901)"]
        MAKER_UI["LEZ Maker desk\nMunich Vault 01"]
        MAKER_W["lez_core + lez_swap_node\nwallet · signer socket · supervisor"]
        MAKER["lez-maker-node\noffers · Chat server · actor supervisor"]
    end
    subgraph TAKER_BC["Taker's Basecamp (taker-node, VNC :5902)"]
        TAKER_UI["LEZ Taker desk\nZurich Wallet 01"]
        TAKER_W["lez_core + lez_swap_node\nwallet · signer socket · supervisor"]
        TAKER["lez-taker-node\ndiscovery · take · lock · claim · observer"]
    end

    MAKER_UI -->|"owner-only Unix socket"| MAKER
    TAKER_UI -->|"owner-only Unix socket"| TAKER
    MAKER_UI --> MAKER_W
    TAKER_UI --> TAKER_W
    MAKER_W -->|"launch, restart"| MAKER
    TAKER_W -->|"launch, restart"| TAKER

    MAKER -->|"signed offer files"| DELIVERY["Delivery directory"]
    DELIVERY --> TAKER
    TAKER -->|"reserve · ceremony · propose/complete"| MAKER

    MAKER --> MAKER_ACTOR["lez-btc-maker-actor\n+ per-swap LEZ sidecar"]
    TAKER --> TAKER_ACTOR["lez-btc-taker-actor (in-process)\n+ per-swap LEZ sidecar"]

    MAKER_ACTOR --> BTC["Bitcoin Core 31.1 regtest\nP2TR / MuSig2 adaptor path"]
    MAKER_ACTOR --> LEZ["LEZ v0.4.1 devnet\nBedrock node, sequencer, indexer\nRisc0 escrow program"]
    TAKER_ACTOR --> BTC
    TAKER_ACTOR --> LEZ

    MAKER_ACTOR -.->|"LEZ signatures"| MAKER_W
    TAKER_ACTOR -.->|"LEZ signatures"| TAKER_W

    BTC --> BTC_EXPLORER["Bitcoin explorer :3002\n(profile explorers)"]
    LEZ --> LEZ_EXPLORER["LEZ explorer :3003\n+ exported swap evidence\n(profile explorers)"]
    TAKER -.->|"export-node-evidence.py"| LEZ_EXPLORER
```

Delivery (offer publication) and Chat (reservation, negotiation, ceremony) run
here as a shared directory and a shared Unix socket between the two Node
containers; the Logos relay gateways are packaged but not on this local path.
Once the agreement and recovery material are persisted, settlement no longer
depends on either transport.

## Generic two-leg construction

The role order does not change when the economic direction reverses:

1. The **Taker** funds the first leg, with the later refund deadline.
2. After confirmation, the **Maker** funds the second leg, with the earlier
   refund deadline.
3. The **Taker** claims the second leg by adapting its exact verified
   pre-signature with `t`.
4. The **Maker** combines the canonical final signature with its retained exact
   pre-signature, applies the adaptor scheme's nonce-parity convention,
   requires `tG = T`, and claims the first leg while it remains claimable.

Conceptually, completion uses `s = s′ + εt mod q`, where
`ε ∈ {+1, −1}` is fixed by adapted-nonce parity. Extraction applies the
matching sign and nonce relation, then accepts the result only if `tG = T`;
production code uses the verified `Adapt`/`Ext` operations rather than an
unconditional `t = s − s′` shortcut.

| Direction | First lock, later refund | Second lock, earlier refund | Revealing claim | Follow-up claim |
|---|---|---|---|---|
| Taker sells BTC | BTC by Taker | LEZ by Maker | LEZ by Taker | BTC by Maker |
| Taker sells LEZ | LEZ by Taker | BTC by Maker | BTC by Taker | LEZ by Maker |

## Successful settlement

```mermaid
sequenceDiagram
    participant T as Taker
    participant M as Maker
    participant A as First-leg chain
    participant B as Second-leg chain

    Note over T,M: Persist the countersigned agreement, both verified claim pre-signatures, exact lock plans, and both agreement-bound recovery paths before value is at risk
    T->>A: Fund first leg
    A-->>M: Exact lock reaches required finality
    M->>B: Fund second leg
    B-->>T: Exact lock reaches required finality
    T->>B: Publish claim with adapted final signature
    B-->>M: Exact final signature becomes canonical
    M->>M: Combine with retained pre-signature, parity-aware extract, require tG=T
    A-->>M: Fresh check: exact first lock remains unspent and claimable
    M->>A: Publish follow-up claim using t
    Note over T,M: Both principals transferred, fees reconcile separately
```

For the BTC-for-LEZ run shown in the proposal video, the five public effects
are the Bitcoin first lock, LEZ escrow initialization, LEZ Maker funding, the
Taker's revealing LEZ claim, and the Maker's Bitcoin follow-up claim.

## Abort and refund cases

```mermaid
flowchart TD
    START["Agreement ready"] --> FIRST{"Canonical first lock exists?"}
    FIRST -->|"No"| EXIT["Abort: no funds exposed"]
    FIRST -->|"Yes"| SECOND{"Canonical second lock exists?"}

    SECOND -->|"No or uncertain"| CUTOFF{"Signed Maker-lock cutoff passed?"}
    CUTOFF -->|"No"| RECONCILE["Wait or reconcile; no refund authority"]
    CUTOFF -->|"Yes"| ABSENCE{"Two fresh matching absence reads at stable tips?"}
    ABSENCE -->|"No"| RECONCILE
    ABSENCE -->|"Yes"| FIRST_ONLY{"First lock canonical, unspent, and refund-eligible?"}
    FIRST_ONLY -->|"No"| RECONCILE
    FIRST_ONLY -->|"Yes"| REFUND_ONLY["Taker refunds first leg"]

    SECOND -->|"Yes"| REVEAL{"Canonical revealing claim exists?"}
    REVEAL -->|"No or uncertain"| EARLY{"Second leg affirmatively refund-eligible?"}
    EARLY -->|"No"| RECONCILE
    EARLY -->|"Yes"| REFUND_SECOND["Maker refunds second leg"]
    REFUND_SECOND --> LATER{"Exact earlier refund canonical and later bound reached?"}
    LATER -->|"No"| RECONCILE
    LATER -->|"Yes"| FIRST_REFUND{"First lock canonical, unspent, and refund-eligible?"}
    FIRST_REFUND -->|"No"| RECONCILE
    FIRST_REFUND -->|"Yes"| REFUND_FIRST["Taker refunds first leg"]

    REVEAL -->|"Yes"| EXTRACT["Combine exact signatures; parity-aware extract; require tG=T"]
    EXTRACT --> CLAIMABLE{"Exact first lock remains unspent and claimable?"}
    CLAIMABLE -->|"No"| RECONCILE
    CLAIMABLE -->|"Yes"| CLAIM_FIRST["Maker publishes follow-up claim before later boundary"]
```

Pending, ambiguous, moving-tip, or late-present second locks lead to
reconciliation, not first-lock refund. The timeout rule is **maker-funded leg
earlier, taker-funded leg later**. It is not “LEZ always earlier”: when the
Taker sells LEZ, Bitcoin is the Maker-funded second leg and therefore has the
earlier refund path.

## What atomicity means here

Under the protocol assumptions, the construction couples the outcomes:

- Before reveal, abandoning the swap leads to the ordered recovery path when
  the required authorized actors or survivor processes execute each eligible
  transition.
- A canonical revealing claim plus the Maker's retained exact pre-signature
  provides the witness needed for the other claim without further Taker
  cooperation.
- Exact agreement binding, chain identity checks, transaction-byte checks,
  monotonic revisions, and at-most-once effect journaling reject stale,
  malformed, or replayed transitions.

The guarantee remains conditional on operational liveness and ledger
assumptions:

- `t` remains role-private only until the revealing transaction is published.
  A holder of the related pre-signature can extract it from a pending or later
  reorganized signature, so both locks must be canonical before publication
  and the Maker must wait for exact canonical reveal evidence before acting.
  Private keys and secret nonces remain secret; public nonces, commitments,
  partials, and verified pre-signatures are exchanged during setup.
- Both roles need durable agreement/recovery state and usable chain access.
- A fresh Maker-controlled process with the Maker's role-local state and signer
  journals must prove the remaining leg is still claimable and obtain
  follow-up inclusion before the later refund boundary.
- Fee policy and the deadline margin must remain sufficient under congestion.
- Confirmation thresholds assume no deeper reorganization than the selected
  finality policy.

This is the M3 engineering-security argument, not a formal proof of the exact
two-party MuSig2 adaptor composition; independent cryptographic review remains
an M7 gate. LEZ claims end at the exclusive `refund_at` boundary and refunds
begin there inclusively. Bitcoin differs: its Taproot key-path claim does not
expire, so after CSV maturity claim and refund compete for the same outpoint.
Miner ordering decides that boundary race; the protocol's normal safety window
does not promise fairness once it has expired.

See [ADR 0050](architecture/0050-map-btc-adaptor-construction-to-security-properties.md)
for the construction-to-property mapping and
[ADR 0213](architecture/0213-nodes-own-the-btc-lifecycle.md) for how the two
Nodes run the lifecycle today; `deploy/README.md` walks through a swap by hand.
