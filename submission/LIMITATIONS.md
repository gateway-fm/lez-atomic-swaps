# Limitations and nonclaims

This file is normative for the submission pack. Historical milestone documents
are retained as provenance and may describe the status that was true at their
checkpoint; they do not widen the current claim.

## Review status

- Logos accepted M1 at `v0.2.5`
  ([rfp#121](https://github.com/logos-co/rfp/issues/121#issuecomment-5906648947)),
  M2 at `v0.3.6`
  ([rfp#122](https://github.com/logos-co/rfp/issues/122#issuecomment-7136329275))
  and M3 at `v0.2.6`
  ([rfp#123](https://github.com/logos-co/rfp/issues/123#issuecomment-6079909704)).
  M4, submitted at `v0.4.1` ([rfp#124](https://github.com/logos-co/rfp/issues/124)),
  M5 ([rfp#125](https://github.com/logos-co/rfp/issues/125)) and M6
  ([rfp#126](https://github.com/logos-co/rfp/issues/126)) are not accepted.
  On 2026-11-30 all six issues are open; only #123 has its deliverable
  checkboxes checked.
- `Included`, `passed`, and historical repository-owner approval do not mean
  Logos has formally accepted a milestone.

## Environment and product boundary

- The effect-bearing demonstration uses Bitcoin Core 31.1 **regtest** and LEZ
  v0.2 on a **private local devnet**. It uses no public funds. The tree now
  targets LEZ v0.4.1 on the same kind of private devnet; what has run there is
  in [LEZ v0.4.1](#lez-v041).
- It does not claim public-testnet/mainnet deployment, production custody,
  production signing, liquidity, operational monitoring, or mainnet readiness.
- The current BTC mini-app route uses an owner-local demo controller with
  Docker-socket authority and fixed wallet/amount presets. That controller is
  trusted local-demo orchestration outside the intended production boundary.
- M5 (version 0.5.0: the Maker daemon, both CLIs, the swap coordinator, the
  price source, the outage handling and the fuzz harness) is mapped in
  [`docs/m5-acceptance-checklist.md`](../docs/m5-acceptance-checklist.md) and
  bounded in the [M5 boundary](#m5-boundary) below. Its full regression is
  [`regression-0.5.0-2026-11-27-linux-x86_64`](../docs/evidence/regression-0.5.0-2026-11-27-linux-x86_64/README.md).
  Logos has not accepted it.

## Source and Gateway portability

- Gateway's default `main` branch contains the complete Rust workspace, the
  LEZ escrow and sidecar (`lez/`), Basecamp source, tests, manifests, and build scripts
  at their conventional paths. A clean Gateway clone needs no source
  reconstruction or external source repository.
- Historical checkpoint tags `m1-complete.1`, `m3-complete`, and
  `m6-poc-complete` are named by commit identity but are not currently
  published on the Gateway remote.
- Cold builds may still require network access for upstream crates, Nix inputs,
  node images, or toolchains. The certified offline lane requires the documented
  caches to be populated first.
- The integrated BTC runtime path remains [`deploy/`](../deploy/); generated
  binaries, node data, Docker volumes, and private evidence roots are not source
  artifacts and are intentionally excluded.

## M3 media and evidence boundary

- The public product footage demonstrates one successful BTC→LEZ economic
  direction. The repository evidence covers the reverse direction, refunds,
  first-lock recovery, restart survival, and overlap, but those cases are not
  all shown as public execution footage.
- The public happy-path walkthrough is paired with passed actual-node refund
  and opposite-direction overlap records plus their detailed reproduction
  procedures. Those two recovery/concurrency cases are not presented as public
  execution footage.
- The committed screenshots and matching JSON belong to run
  `m5arm-0820121736`. The two older `m5arm-08180005` JSON files under
  `deploy/full-swap/` are a separate passed run with different transaction IDs.
- Secret-safe JSON records intentionally omit the bytes and role-private state
  needed for an independent third party to recompute every internal equality.
  They preserve public transaction/block identities and the asserted verifier
  outcomes.

## Cryptographic and atomicity boundary

- ADR 0050 maps the implementation to BIP-340, BIP-327, Aumayr et al., and
  Fournier one-time VES security properties. It is not a formal proof of the
  exact aggregate two-party MuSig2 adaptor composition; independent review
  remains an M7 gate.
- The proposal's requested DLC `AdaptorSignature.md` test-vector path does not
  exist. The repository supplies BIP-340/BIP-327 and swap-specific replacement
  evidence under `GW-M3-001` without claiming literal DLC-vector conformance.
- Cross-chain atomicity is conditional protocol ordering plus recovery, not one
  ACID transaction spanning both ledgers.
- Safety assumes durable role state, key secrecy, exact canonical chain
  observation, conservative deadline separation, viable fees, chain finality,
  and an authorized party able to act during each recovery window.
- After Bitcoin CSV maturity, its key-path claim and refund can be competing
  spends. Fee starvation, deep reorganization, and action at arbitrary deadline
  boundaries are not closed production claims.

## LEZ v0.4.1

The tree targets LEZ tag `v0.4.1`
([ADR 0221](../docs/architecture/0221-one-escrow-actor-per-swap-with-its-custody.md)
to [ADR 0226](../docs/architecture/0226-the-wallet-signs-a-transaction-message.md)).
The milestone runs recorded above ran on LEZ v0.2.4. On v0.4.1 the full
devnet regression has run twice: on the escrow guest the deployment manifest
pinned before ADR 0218's refund window (`d0cebc70…fcc8d`,
[regression-0.5.0-lez-0.4.1-2026-12-04-linux-x86_64](../docs/evidence/regression-0.5.0-lez-0.4.1-2026-12-04-linux-x86_64/)),
and before that, in three invocations, on the guest it replaced
(`c9f70441…a27d`,
[regression-0.5.0-lez-0.4.1-2026-12-02-linux-x86_64](../docs/evidence/regression-0.5.0-lez-0.4.1-2026-12-02-linux-x86_64/)).
Each limit below is open unless it says otherwise.

Where it runs:

- Private devnet only. No public LEZ v0.4 network has been used, and no
  transaction of this project has been sent to one; no account has been
  funded there (on a public network a role's LEZ comes from a bridge deposit
  the operator makes,
  [ADR 0224](../docs/architecture/0224-devnet-accounts-are-funded-at-genesis.md)).
- What has run on v0.4.1: the escrow's handler tests and its built guest
  under LEZ's own state machine (`lez/escrow/methods/tests/escrow_engine.rs`);
  the escrow's deployment to a v0.4.1 standalone sequencer on one host
  ([`docs/lez-compute-units.md`](../docs/lez-compute-units.md)); the
  sidecar's transaction builders and key-file signer against a v0.4.1
  standalone sequencer (`lez/sidecar/tests/standalone_sequencer.rs`:
  deployment and header check, a hashlock swap, a witnessed claim paid from
  the aggregate budget, a refund, a reverted claim and a transaction of
  another zone refused); the root workspace and Node crate tests; the
  signer patch's FFI tests; and the full devnet regression
  (`regress.sh full`, 200 tests). On `3ea85b20`, with guest `d0cebc70…fcc8d`
  deployed and checked on each chain, all 200 passed in one run, 199 on the
  first try; the first try of the other was void, the LEZ chain's finality
  having stopped, and it passed on the next chain
  ([the evidence set](../docs/evidence/regression-0.5.0-lez-0.4.1-2026-12-04-linux-x86_64/)).
  That run needed one devnet fix first: `up.sh --build` had not rebuilt the
  image that holds the escrow deployer, so the bootstrap ran the old guest's
  deployer and refused it (`8db9187f`). On the earlier guest
  ([that set](../docs/evidence/regression-0.5.0-lez-0.4.1-2026-12-02-linux-x86_64/)) every test of
  the tier passed on the code of `6b7c7a2d`: 198 in a full run on
  `a620302f` (197 on the first try; `zec-claim-collision:TakerSellsForeign`
  passed on its third, after two tries in which the race it needs did not
  happen) and the two `zec-balance-refusal` tests in a run of their own on
  `6b7c7a2d`. A first full run, on `237022a8`, passed 197 of 200: one
  scenario's check failed (`zec-survivor:TakerSellsLez`) and the
  balance-refusal pair did not run. All three causes were in the devnet
  harness and are fixed; that set records them. The regression includes
  the desks under Basecamp 0.4.0 with `lez_core` 0.8.0-sign.1, the XMR
  claim and punishment probes against the chain, and the three Logos
  transport tests. The devnet also built from nothing on `62bf3116`:
  `from-scratch.sh --swap` into an empty workspace, then one swap of each
  pair and a Logos-transport swap, each on its first try (recorded in that
  set's `PROVENANCE.md`). The host's images were not removed for that run,
  and one of them, the one with the escrow deployer, was not rebuilt by it.
- Not run on v0.4.1: any public network; a second operator or host (one
  operator ran both roles on one Linux host); a macOS host.

Basecamp and the Logos transport:

- The desks run on Basecamp 0.4.0, each desk's backend as a core module
  ([ADR 0227](../docs/architecture/0227-the-desks-run-on-basecamp-0-4-with-module-backends.md)).
- chat_module 0.4.0 publishes its account and key package to a contact
  registry when it starts, and Logos's is public. On the direct transport,
  which does not use Chat, the devnet names a loopback registry nothing
  listens on, so nothing is published and the desks' Chat fails to start
  ([ADR 0229](../docs/architecture/0229-the-devnet-publishes-nothing-to-the-chat-contact-registry.md)).
- The Logos transport (`compose.logos.yaml`: offers over Delivery, a take's
  rounds over Chat) runs against a registry of the devnet's own
  (`deploy/scripts/chat-registry.py`,
  [ADR 0230](../docs/architecture/0230-the-logos-transport-uses-a-devnet-contact-registry.md)):
  a store that checks no signature and keeps nothing across a restart; the
  Chat clients verify what they read. Its runs do not show that Logos's
  public registry accepts what the desks publish.
- Basecamp 0.4.0 can refuse a desk backend's first calls while it registers
  the backend ("token not recognized"), in the call's error or in its
  result. The desks try a refused call again every two seconds for two
  minutes (Chat's init, the Zcash node's configure and start, the LEZ
  network node's start) and then report it refused.
- Delivery 0.4.0 does not log its node's peer id. The Maker desk logs the one
  `delivery_module` reports and shows it in its Chat status; a Taker on
  another host is given it out of band, as before.

The Nodes' manual actions:

- An operator's refund request (`lez-maker-cli`) that is queued while the
  Maker's own recovery attempt is in flight, and that attempt ends the swap
  refunded, is reported as failed although the swap refunded as asked. This
  is the 0.5.0 behaviour, pinned by the swap store's tests
  (`request_during_a_lease_survives_resolution_with_the_attempts_older_clock`).
  On LEZ v0.4.1 the Maker's own refund usually completes within a minute of
  its refund time, so a request made after it is likely to read so.

- A long-running devnet chain can stop answering: after about eight hours on
  the lez04 devnet the sequencer's JSON-RPC answered nothing but its health
  check while blocks were still produced, with 1569 Bedrock inscriptions
  pending at its restart. The regression treats this as a frozen chain and
  starts a new one (deploy/README.md, "a frozen devnet"); the cause is not
  known.

Fees and reverted transactions:

- Every LEZ transaction pays a fee, and its payer must sign it. Escrow
  messages declare a gas limit of 100,000 (`ESCROW_GAS_LIMIT`) and a price
  ceiling of 64 per unit, eight times the minimum base fee of 8.
- A transaction whose action fails is included, charged its whole gas limit
  and advances its signers' nonces (on v0.2 it was never included). A
  reverted claim on the v0.4.1 standalone sequencer cost 806,384 units at
  base fee 8. The sidecar reports such a transaction as reverted and never
  sends its bytes again.
- A reverted role-signed ZEC or BTC step fails closed: the operator re-plans
  it. The Nodes do not re-plan it by themselves.
- The aggregate-signed endings (the BTC witnessed claim, the XMR claim and
  refund) are signed before either chain locks, by the aggregate account
  alone at nonce 0. A revert burns nonce 0, and that ending cannot be signed
  again; clients therefore never submit one speculatively, only after the
  finalized state and the block time admit it
  ([ADR 0223](../docs/architecture/0223-aggregate-signed-escrow-transactions-pay-their-own-fee.md)).
- Funding moves a fee budget of 6,531,072 units from the depositor to each
  aggregate account. What the one transaction does not use stays on that
  account and is lost: no key signs for it again.
- If base fees stay above eight times the minimum for a whole claim window,
  an aggregate-signed claim cannot be included; the swap then ends by its
  refunds. No base fee has been observed on a loaded network.

The escrow:

- Native LEZ only. LEZ v0.4.1 has no token program, so no LEZ token can be
  swapped, and the token escrows of earlier releases are gone
  ([ADR 0225](../docs/architecture/0225-all-three-pairs-move-to-lez-v0-4-together.md)).
- One account per swap holds the escrow's state and, as its native balance,
  the custody. The program pays out exactly the amount it recorded at
  funding; a third party's credit to an escrow account blocks nothing and
  stays on that account for good (TM-0032).
- The program is identified by its address, the account of its loader
  header, and is deployed per chain by its deployer. A counterparty accepts
  an address only if its header carries the pinned image id
  (`lez/escrow/methods/guest/deployment-manifest.toml`, `220c6cd8…8bac7`) and
  is immutable. No deployment exists outside a devnet.
- Every signature is bound to the chain's zone (the hash of its channel id
  and genesis block hash), so a signature made for one chain authorises
  nothing on another (TM-0040). The aggregate-signed digests of the BTC and
  XMR pairs are therefore chain-specific.

Dependencies:

- RISC Zero 3.1.0 follows LEZ v0.4.1. The exemptions for the yanked 3.0.x
  releases are gone (#184).
- Advisory exemptions that remain, each with its reason in the named
  `deny.toml`: RUSTSEC-2025-0055 in all four escrow graphs
  (`lez/escrow/{program,methods,methods/guest,deployer}`); RUSTSEC-2023-0071
  and RUSTSEC-2026-0387 in the escrow methods and deployer; in the sidecar
  (`lez/sidecar/deny.toml`) RUSTSEC-2023-0071, RUSTSEC-2025-0055,
  RUSTSEC-2026-0387 and RUSTSEC-2026-0620, with the dev-only license
  exception for `hex_lit`; in the root workspace (`deny.toml`)
  RUSTSEC-2026-0387 (a dev-dependency) and RUSTSEC-2026-0620; RUSTSEC-2026-0620
  also in `lez/xmr-release-service/deny.toml` and `fuzz/deny.toml`.

## Every pair: the role's LEZ signer

This applies to BTC, ZEC and XMR alike (TM-0037,
[ADR 0226](../docs/architecture/0226-the-wallet-signs-a-transaction-message.md)).

- The role's LEZ key signs through `lez_core` 0.8.0-sign.1, Gateway's
  patched build of the LEZ Core module. It signs a LEZ public transaction
  message, not a hash: it refuses bytes that are not exactly a public
  message and any message whose only signer is not the held account, takes
  the nonce from the message, derives the current and the next key and
  computes the signed value itself, in the zone of the chain it is
  connected to (`sign_public_transaction_message`). `lez_swap_node` serves
  that call on an owner-only Unix socket to the role's sidecars, which check
  every witness entry against the message they planned.
- What stays open of #197: the wallet does not know which transactions the
  role means to make. Any process of the same user that reaches the socket
  can have it sign a well-formed transaction of the role's account, a
  transfer of the account's balance included. There is no typed preview,
  purpose, approval, rate limit or audit record, and the same user can read
  the role's key file. The patch is carried until `lez_core` has a call that
  takes a transaction message.

## M2 boundary

- **RFP-003 Functionality 4, when the Taker sells LEZ.** F4 asks that the
  LEZ claim and refund precede the ZEC ones and that the ZEC refund outlive
  the LEZ refund. `TakerSellsForeign` follows it. `TakerSellsLez` does not:
  there the Taker holds the preimage and claims the Maker-funded ZEC first,
  and the Maker's Zcash refund matures before the Taker's LEZ refund. The
  contracted order would let the Maker claim the Taker's LEZ without funding
  Zcash ([ADR 0216](../docs/architecture/0216-zec-taker-reveals-first-in-both-directions.md),
  "Deviation from RFP-003 F4"; traceability row F4). The M2 acceptance
  records this order and leaves the RFP wording open.

## M4 boundary

The XMR/LEZ pair (version 0.4.0). Each limit below is open unless it says
otherwise; the deliverables and their proof are in
[`docs/m4-acceptance-checklist.md`](../docs/m4-acceptance-checklist.md).

Scope:

- Monero 0.18.5.1 **regtest** on the private LEZ devnet for the regression
  and the recordings. On public Monero **Stagenet** Nodes built from
  `f259e791` completed a swap, refunded one by the Taker Node's own refund at
  R and punished one, once, on 2026-11-26, under the `PublicStagenet` windows
  (+10 min, +2 h, +4 h), with LEZ on the devnet, the operator's own
  `monerod` synchronized at the Stagenet tip as both roles' daemon, and one
  operator on one host ([Stagenet guide](../docs/monero-stagenet-guide.md#the-node-driven-run-of-2026-11-26-on-the-self-hosted-node),
  [evidence](../docs/evidence/stagenet-0.4.0-2026-11-26/)).
  No Monero testnet or mainnet swap has run. M4 ran on LEZ v0.2.4, which
  pinned the yanked RISC Zero 3.0 (GHSA-g6qg-9j8p-7j87) under a `cargo-deny`
  exemption (#184); since the port to LEZ v0.4.1 the pin is RISC Zero 3.1.0
  and that exemption is gone ([LEZ v0.4.1](#lez-v041)). No public LEZ v0.4
  network has been used.
- One direction, the Taker sells LEZ. Native LEZ only, no tokens (F7).
- One operator ran both parties on one host for every recorded run.
- No third-party review of the construction (DLEQ and adaptor composition);
  S12 and S13 are M7.

Protocol, by design ([ADR 0217](../docs/architecture/0217-xmr-taker-sells-lez-deviates-from-the-common-flow.md),
[ADR 0218](../docs/architecture/0218-xmr-refund-stays-valid-until-the-punishment-lands.md)):

- The Taker's refund is valid from R with no end, but from P the Maker's
  punishment races it, and whichever lands first ends the escrow. A
  punishment that lands first takes the LEZ and the Monero stays locked for
  good (a departure from F6).
- TM-0031: a Maker running other software can punish from P a swap it never
  funded; the Taker loses its LEZ only if that punishment lands before its
  refund, which its Node sends from R.
- TM-0019: the Taker's claim partial is committed, not verifiably encrypted;
  a Taker that never authorises leaves the Maker's Monero to its refund.
- The escrow verifies no DLEQ proof on chain; each party verifies both proofs
  off chain before it signs.
- The Taker makes the per-swap private view key and sends it to the Maker
  over Chat; each role's own `monero-wallet-rpc` receives the full spend key
  when it sweeps.
- The single LEZ sequencer sees every refund in its mempool, and with it the
  Taker's share. An operator colluding with the Maker could include a
  backdated claim after seeing a refund; a refund it holds back until P and
  then puts after the Maker's punishment leaves the Maker the LEZ.

The escrow (TM-0032):

- On LEZ v0.2.4 the custody-credit fix held only for escrows under the fixed
  program; an escrow made under the program of v0.3.4
  (`c22d61fc…`) could be locked for good by a stranger's credit to its
  custody. The escrow of LEZ v0.4.1 never reads its balance and pays out
  exactly the recorded amount, so a credit blocks nothing; it stays on the
  escrow account ([LEZ v0.4.1](#lez-v041)).

The Maker Node:

- It checks the Monero network at take time (genesis and `get_info`), and on
  Regtest again before it funds (the mining capability needs the daemon's
  `fakechain`); on Stagenet the funding transfer itself is not preceded by
  another network check, and the topology check (synchronized, a fresh tip)
  comes when the funding is recorded.
- Its Monero RPC reads refuse a wallet with more than 4,096 available outputs
  (`MAX_AVAILABLE_OUTPUTS`): past that the Maker cannot find its output and
  stops, failing closed.
- Its funding tool makes three attempts five seconds apart; a wallet-rpc
  that answers none of them ends the swap `expired` (refunded, nothing lost).
  It attempts again only after a failure that proves nothing was sent: a
  transfer the wallet-rpc refused or did not run, or one it answered with an
  error that Monero v0.18.5.1's wallet2 raises only before it submits the
  transaction to monerod (not enough unlocked money, too few ring members, a
  wrong address and the like). Wallet2 submits before it records the
  transaction, so when monerod accepts it and its answer is lost (a closed
  connection or an HTTP 500), the wallet-rpc answers `no connection to
  daemon` and holds no record of the payment; such an error, and any other
  that can follow the submission, leaves the funding in doubt: never sent
  again, and observed at the shared address until it is found. On Regtest
  with a fault-injecting proxy between the wallet-rpc and monerod
  (`scripts/run-monero-funding-fault-e2e.sh`) the earlier classification
  paid the shared address twice when the wallet had a second unlocked
  output, and otherwise ended `expired` with the payment confirmed; with the
  current classification each of the four faulted cases ended in doubt with
  one confirmed payment, the Maker actor reading `maker_funding_in_doubt`
  ([evidence](../docs/evidence/monero-funding-fault-2026-12-07/), 6 of 6
  cases on the first try, at `2a3127ea`). A
  funding in doubt that monerod never accepted is never found: the swap
  keeps reading `maker_funding_in_doubt` (no tool closes it), the Taker
  refunds at R, and nothing of the Maker's moved.
- A funding it sent and cannot record (its daemon refused as not
  synchronized or stale, or the output missed by its view-only wallet)
  still lets it find and record the Taker's refund from R; the sweep back
  runs once the funding is recorded. A funding never recorded leaves its
  Monero at the shared address with the refund signature on LEZ, recovered
  by hand: no tool does it.
- A Maker may set the agreement's restore height up to three blocks above
  the Taker's tip; one that funds fast at that height can have the Taker's
  view-only wallet miss the output, and the swap falls back to the refund
  (griefing at the Maker's own cost, as on regtest).
- The id of its Monero refund sweep is written after the sweep is submitted;
  a crash between the two loses it, and the re-run finds no unspent output to
  sweep. Recovery is by hand.
- A manual refund (`maker_actor_refund_v1`) is queued without a check that
  it applies. Queued on a Monero swap whose actor is still watching for the
  Taker's authorisation or refund (`observe_claim_or_refund`), it becomes a
  recovery the actor refuses, as no branch is chosen yet; the request stays
  queued and is retried for good, the actor's drive does not run again, and
  the Maker can miss its claim window or the Taker's refund.
- Its swap history (`swap_history`) shows `Offered` for a Monero swap that is
  punished, expired or whose funding is in doubt: the swap phases have no
  such state, and only an active actor's phase replaces the aggregate's.

The Taker Node:

- A sweep it has started and cannot prove unsent is marked in doubt and
  reconciled on the chain by the shared output's key image before it is sent
  again (at most five times, only once the output is proven unspent with
  nothing in the pool); tested against fake wallet-rpc and monerod origins,
  not seen on the devnet. The files to keep and the steps by hand
  (`xmr-reference-actor recover-monero`) are in the
  [SDK guide](../docs/sdk-lez-xmr.md#recovering-the-monero); that tool takes
  the LEZ signature from the files the Nodes keep and does not read it from
  the chain itself.
- Its read-only Monero steps wait at most 30 s for the role's wallet-rpc and
  take at most 2 minutes; a claim sweep has no overall bound, as one cut off
  after its transfer would read as never sent. Every swap's refund runs
  before any of them.
- It records a claim sweep as in doubt before it takes the wallet lock and
  creates the sweep's wallet file; a crash in between leaves no wallet file,
  and the reconciliation restores it from the rebuilt key, finds the output
  unspent and sends the sweep.

On Monero Stagenet (the [Stagenet guide](../docs/monero-stagenet-guide.md#a-daemon-the-node-does-not-run)
and TM-0033 to TM-0036):

- The run of 2026-11-26 read the operator's own `monerod`, at the tip, as
  both roles' daemon (one daemon for two roles; two parties run two); its
  peers, and the earlier runs' daemons, were public Stagenet nodes. Each Node
  verifies its daemon's network, sync and tip age before the decisions that
  rest on it (the Maker's funding receipt; the Taker's record of the
  funding, its tag 14 and its claim sweep), and each output by its view
  key, but not that the chain is the heaviest one: a daemon that lies
  consistently is not detected, and `monero-rpc` 0.5.1 bounds no response
  body. The Maker's funding transfer and its sweeps are not preceded by the
  sync and tip-age check.
- Ten confirmations is a constant of the agreement, not sized to the value;
  a reorganisation past it after the Taker's authorisation takes the Monero
  side. No test reorganises a funded swap.
- P − R on Stagenet is two hours (`PublicStagenet`'s minimum): a Taker
  Node down for longer than that from R loses its LEZ (TM-0031).
- The role wallets have no password; the Maker's needs one unlocked output
  per swap in flight (a funding's change is locked ten blocks), and a funding
  that finds none ends the swap `expired`. Fees are the wallet-rpc's default.
- A Maker Node pins each swap's actor program: a swap taken under one build
  does not run under another, so a fix of the Maker's actor does not reach
  swaps in flight (three swaps of the run of 2026-11-21 stayed unfinished on the Maker
  side that way, their Monero at their shared addresses).
- The restore height of the Maker's wallets comes from block timestamps
  (the last block six hours before C); a chain whose timestamps lie by more
  than that leaves a wallet that misses the funding, and the swap falls back
  to the refund.

The sidecar:

- Its request store answers a repeated request from what it journaled,
  except for submissions whose caller asks again under the same request id
  only after it found the transaction absent and only inside its own window:
  the XMR tag-13 pair, tags 14 to 17, the native escrow pair and its
  re-plans, the revealing claim and its re-plans (the Maker's follow-up claim
  too) and the native refund (the ZEC path's `lez_refund`, and the BTC
  actor's witnessed LEZ refund, which takes the same sidecar slot). For
  those, an unknown outcome, or the in-flight marker a sidecar killed
  mid-submission leaves, is decided on the chain again: the exact bytes are
  looked up and, absent, sent once more (one transaction id and one nonce,
  included at most once). A journaled acceptance is decided again too for
  all of them but the tag-13 pair, whose supervisor resubmits it on every
  lock step without first finding it absent: one the sequencer admitted and
  dropped ends that swap `expired` at C, nothing locked. A definite refusal
  is still replayed, except for tags 16 and 17. On the BTC path the sidecar's
  answer to its witnessed refund changed, but the BTC actor never asks again
  after an unknown outcome, so its behaviour did not; its witnessed escrow
  and claim effects keep one attempt in the sidecar as well (its own
  journal sends each once; a lost one falls back to observation and
  recovery), and so does the reference clock transaction. Since version
  0.5.0 the completed witnessed claim is the exception: the sidecar decides
  its submission on the chain again and the actor sends it again while it is
  absent (ADR 0231, [M5 boundary](#m5-boundary)). Unit tests only;
  no devnet scenario kills a sidecar mid-submission except
  `xmr-kill-maker`'s "claim tool running" (tag 15).
- Its request store holds at most 4,096 entries (`MAX_STORE_ENTRIES`). When
  full it evicts a read, then the oldest settled submission; a store full of
  preparations and submissions in flight refuses new requests.
- Its request store's records refuse unknown fields, so a downgraded sidecar
  refuses a store written by a newer one; entries from before the eviction
  order all read as the same age, so the newest settled one may be evicted
  first (the chain refuses a replay by its nonce).

The launcher and the desks:

- The Taker's `monero_network` in its swap view comes from its role
  configuration, not from the swap's Stage A; it is only displayed, and the
  Node refuses a Stage A of another network at take time.
- The Node launcher fixes the Monero endpoints a Node reads at loopback
  ports 18081 (monerod) and 18083 (its wallet-rpc)
  (`modules/lez-role-node/node-entrypoint.sh`: the role configuration it
  writes and the loopback forwards it starts). In a container each Node has
  its own loopback, so the devnet's lanes are unaffected; outside containers
  two Nodes on one host, a Maker and a Taker or two of either, share one
  loopback: both read the same two ports, and the launcher of each would
  forward them to its own wallet-rpc, so they cannot each have a wallet-rpc
  of their own (`LEZ_XMR_WALLET_HOST` only names where the forward goes,
  not the port the Node reads). The ports are
  not configurable; running both roles' Monero wallets on one host outside
  containers is not supported.
- macOS. The darwin-arm64 role packages carry what the Linux ones carry for
  Monero: both Nodes built with `pair-xmr`, the Stage-A planner, and the
  Maker's `lez-xmr-maker-actor` and its six effect tools, and both roles'
  launchers take a Monero role there. The Maker's effect custody is weaker
  on macOS (TM-0038): its effect inputs are unlinked owner-private copies,
  not write-sealed memfds, its tools run by a checked name, not from a
  descriptor, and its release journal is reopened by path. A process of the
  Maker's own user that opened a copy for writing before it was unlinked
  can still change an effect's inputs, undetected; on Linux nothing can.
  What ran on macOS (2026-11-26, Apple silicon): both packages built, the
  Monero actor suites (`xmr-reference-actor`, `lez-xmr-release-authority`,
  `lez-swap-store`) and the Node suites with `pair-zec` and `pair-xmr`,
  among them the real tag 16, tag 17, Monero refund and Monero verify tools
  on these copies against fake RPC servers and the Maker's actor supervisor
  with fake tools; and the SDK's `full-lifecycle` example against a Monero
  regtest `monerod` and wallet-rpc in a container (funding, view-only
  verification, both sweeps with rebuilt keys). On 2026-11-27, on an
  Apple-silicon Mac, four XMR/LEZ swaps ran with one role's Node native from
  its darwin-arm64 0.4.1 package (CI-built from `2373e287`) in a `logosctl`
  session and the other role in its container from the release bundle,
  against Monero regtest: with the Maker native, a completed swap, a Taker
  refund and a punishment, the Maker's own effect tools funding and
  verifying the Monero, claiming with tag 15, sweeping the refund and
  punishing with tag 17 against a live `monerod`; with the Taker native, a
  completed swap. Each passed on its first try
  ([macos-native-0.4.1-2026-11-27](../docs/evidence/macos-native-0.4.1-2026-11-27/README.md)).
  The native role ran the official macOS `monero-wallet-rpc` 0.18.5.1,
  checked against Monero's signed hash manifest by that set's script. Not
  run on macOS: a Monero swap with both Nodes native (the fixed ports above
  allow one role's wallet-rpc per host), a Taker refund or a punishment with
  the Taker native, the other Monero scenarios and the Monero desk journeys
  with a native Node; the repository's pinned Monero release is verified
  and staged for Linux only.

The Logos transport:

- A Logos Delivery node hands a received message to its Chat module only
  for a content topic it has subscribed to, and a Maker subscribes to a new
  direct conversation's topic only after its Chat client has processed the
  Taker's invite (chat_module queues the subscription and forwards it from a
  50 ms poll loop). A Taker request that reaches the Maker's node sooner is
  dropped: the relay received it, the Chat module never saw it, and neither
  Delivery (store off) nor Chat sends it again. On the devnet this is the
  first request of a take, sent about 40 ms after the conversation is
  created; in 15 diagnostic runs on an Apple-silicon Mac it arrived 2 and
  10 ms before the Maker's subscription in the two that failed and 7 to
  552 ms after it in the 13 that passed. Both sides had their relay peer in
  every run, and message size did not matter (the failures were 7.8 KB ZEC
  requests, while 9.9 KB BTC ones passed).
- Workaround in our gateway: the Taker queues an unanswered request frame
  again, the same bytes, 1, 2, 4, 8 and 16 s after its first send, inside the
  25 s wait (`crates/node-common/src/logos_chat_gateway.rs`,
  `REQUEST_RESEND_AFTER`). The Maker's gateway answers a repeated frame from
  its in-flight set or its response cache, and the Maker daemon replays every
  Chat round by its request digest, so no round runs twice; a lost answer is
  sent again on the next resend. A take whose first request was dropped now
  goes on at the next resend that arrives after the Maker's subscription
  instead of failing: on the devnet at `5002e330`, with the Maker's Basecamp
  paused for 5 s while the Taker took, the first three copies arrived before
  the subscription and were dropped, the fourth (sent 4 s after the first)
  was answered and the swap completed; 20 runs of `ui:*:logos-happy` without
  the pause passed with no resend needed.
- What remains upstream: the race itself, in chat_module and Delivery. A
  message on a conversation topic that arrives before its subscription is
  still lost; the resend only makes the exchange recover from it. Any other
  sender of a first message on a fresh conversation topic would meet it too;
  in this project the Maker never sends first (it only answers), and the
  Taker subscribes to the conversation's topic when it creates the
  conversation, before its first request.

Found in the M4 review, outside the Monero protocol:

- A swap's LEZ sidecar keeps running, and keeps its loopback port, after the
  swap ends, on both Nodes and for every pair; a recorded port is never
  reused, so a Node takes at most as many swaps over its life as its role
  configuration's sidecar port range holds.
- Up to 0.4.x the Taker desk offered **Refund** on a Zcash swap from the
  Taker's confirmed lock on, while the Maker was still in time to fund and
  before the refund could be sent (issue #182); a refund requested then
  waited for its time, and if the Maker funded meanwhile the swap could end
  refunded on both sides where it could have completed. Version 0.5.0 offers
  Refund on a Zcash swap only once the Taker's claim window has closed and
  refuses an earlier request ([M5 boundary](#m5-boundary)), as Bitcoin and
  Monero swaps offer it only once it is the Taker's next step.
- The Docker stack's Basecamp containers default their VNC password to
  `lezswap` unless `VNC_PASSWORD` is set (`deploy/images/basecamp-ui/entrypoint.sh`,
  `deploy/compose.yaml`; the testnet overlay `deploy/compose.testnet.yaml`
  uses the same image); the VNC ports are bound to `127.0.0.1`. The systemd
  and macOS packages run no VNC.

## M5 boundary

The Maker daemon, the CLIs, the swap coordinator, the price source, the
outage handling and the fuzz harness (version 0.5.0,
[rfp#125](https://github.com/logos-co/rfp/issues/125), issue #162). Each
limit below is open unless it says otherwise; the deliverables and their
proof are in
[`docs/m5-acceptance-checklist.md`](../docs/m5-acceptance-checklist.md).

Evidence:

- The full regression
  ([`regression-0.5.0-2026-11-27-linux-x86_64`](../docs/evidence/regression-0.5.0-2026-11-27-linux-x86_64/README.md))
  is one run on one x86_64 Linux host, three lanes, with one operator as both
  parties. 199 of the 200 tests passed on their first try at `6ad741bf`.
  `zec-maker-claim-collision` failed there on its own last check and passed
  on its first try at `f98908ec`; it has that one passing run.
- No full regression of 0.5.0 has run on arm64 or on macOS.
- The systemd evidence
  ([`maker-systemd-2026-11-28`](../docs/evidence/maker-systemd-2026-11-28/README.md))
  is one run of each of four cases on debug builds from the host, not on a
  release package.
- The fuzz runs of 0.5.0
  ([`fuzz-0.5.0-2026-11-28`](../docs/evidence/fuzz-0.5.0-2026-11-28/README.md))
  are 20 minutes for each coordinator target and 5 minutes for each decoder,
  with 2 jobs on a loaded host.
- A release bundle leaves 13 of the 203 tests out: 11 need the devnet test
  hooks, which no release image carries (among them `claim-send-fails`,
  `zec-maker-claim-collision` and `zec-maker-cli-claim`), and 2 compile the
  repository's test price module.
- Private devnet only: Bitcoin Core regtest, Zebra regtest, Monero regtest
  and LEZ v0.2.4. M5 adds no public-network run of any pair. The RISC Zero
  3.0 exemption of the M4 boundary applied to that run; it is gone since
  the port to LEZ v0.4.1, whose full regression is
  [regression-0.5.0-lez-0.4.1-2026-12-04-linux-x86_64](../docs/evidence/regression-0.5.0-lez-0.4.1-2026-12-04-linux-x86_64/)
  ([LEZ v0.4.1](#lez-v041)).

The daemon and its installation:

- Under Logos core the Maker desk starts the Node when it loads and has no
  control that stops or restarts it. Its view calls `health`, `btcMarket`,
  `btcPublishOffer`, `btcWithdrawOffer`, `btcSwapAction`, `chatStatus` and
  `resetChat`; its swap list, with finished swaps under the DONE filter, is
  read from `swap_history` and `maker_actor_monitor_v1` through `btcMarket`.
  The slots `history`, `monitor`, `claim` and `refund` exist on its backend
  only, and the operator uses the CLI for a manual claim or refund
  ([`docs/maker-install.md`](../docs/maker-install.md#what-the-maker-desk-controls)).
- No swap has run on Linux under `logosctl` without a Basecamp. The headless
  evidence is the module's start, stop and status on Linux
  ([`logos-native-2026-11-11-c`](../docs/evidence/logos-native-2026-11-11-c/))
  and swaps under one `logosctl` session on macOS
  ([`darwin-native-node-2026-11-12-b`](../docs/evidence/darwin-native-node-2026-11-12-b/)),
  both from before 0.4.0.
- Under systemd, Monero is packaged for the Maker only, as an optional
  drop-in; in the VM it gave the Maker its Monero route and an offer
  published across a `kill -9`, and no Monero swap ran under the unit.
  Monero for the Taker's unit is not packaged.
  A swap in which the Taker sells ZEC has not run under the units.

The CLIs:

- `start` and `stop` of both CLIs act on the systemd unit only. Under Logos
  core the Node is stopped and started with the hold file or with
  `lez_swap_node`'s `stop_node` and `start_node`.
- The manual-claim scenario (`zec-maker-cli-claim`) holds the Node's own
  claim with a devnet test hook and shows the operator's request admitted,
  replayed, refused a second time and carried by the attempt that claims. It
  does not show a claim the Node would not have made by itself: the request
  decides when and under whose name the claim runs.
- The Maker has no Monero claim or refund to ask for; its Node runs them.
- On the stack, as the owner, the Maker's `alerts`, `acknowledge-alert`,
  `delivery-identity` and `create-swap` are not driven; they run in crate
  tests. The Taker CLI's commands that do not use the Node are not run
  against chains.
- A Zcash swap in which the Taker sells ZEC is driven through the Taker CLI
  in `zec-dynamic-happy` only.

The coordinator and the three fixes:

- Upgrading a Node with open swaps is not supported before 1.0.0 (issue
  #133): the operator drains it and installs the new release on fresh
  state. The store's schema migrations are crate-tested on older schemas the
  tests build; no test opens a store written by an earlier release, and no
  upgrade with open swaps has run on the stack.
- **#174, ADR 0231.** A claim the node accepted and the sequencer later
  dropped is not sent again by the Bitcoin actor: once accepted, the row is
  only observed. The actor does not bound a claim's first send in time; a
  Node drives the claim only while its status offers it. The revealing claim
  is resent only inside its claim window, read from the wall clock. The
  devnet scenario refuses the submission before its send; the ambiguous
  answer and the stopped process are covered by crate tests only. Every
  other effect (Bitcoin effects, LEZ funding, LEZ refunds) keeps one attempt.
- **#176, ADR 0219.** A Bitcoin LEZ lock that loses its nonce is not planned
  again: that swap expires with nothing locked by the Maker. The locks in
  flight are kept in the Node's memory, so a Node that restarts can cost the
  next transaction one re-plan. Two Nodes configured with one LEZ account,
  and the operator's own transactions from it, are not coordinated; the
  claim's re-plans cover them. The capacity under `public-testnet-v3` is
  held at 1 by a constant, because no LEZ claim has been measured on that
  network.
- **#178, ADR 0220.** The rule that an unfunded Zcash `TakerSellsLez` swap
  gives its place up after its Taker-lock window has crate tests and no
  devnet scenario. A Taker whose lock is confirmed after its window while
  the Maker is at capacity waits, and refunds at the LEZ refund time if no
  place frees; nothing tells it before it locks.
- **#175.** The check of `lez.sequencer_url` and `lez.indexer_url` against
  the route is proven by crate tests; no Node has run against the
  `official_public` origin.
- No multi-user run: a lane has one Taker identity. No store migration runs
  on the stack. No Bitcoin corruption scenario exists at the Node level. The
  adaptor nonce journal's key derives from the role's signing key, so it
  protects a copy of the state directory, not a reader of that key file.

The price source:

- The external price source is a shared object that exports this
  repository's C ABI (`crates/logos-price-c-api`), loaded by a one-shot
  worker process, selected per route and pinned by SHA-256. The Maker does
  not call a price module through Logos core.
- The only module exercised is the repository's test fixture. No real Logos
  price module exists, so no real feed is exercised; the stale quote and the
  unavailable module of the scenarios are builds of that fixture
  ([`docs/price-module-guide.md`](../docs/price-module-guide.md#10-the-boundary-and-what-does-not-exist)).

Outage handling:

- The outage scenarios cut the devnet's shared Delivery directory and Chat
  socket, not the Logos Delivery and Chat modules of
  `deploy/compose.logos.yaml`.
- The Node does not buffer a take made during an outage: it refuses it, and
  the caller replays the same request with the same request id once the
  transports are back. An offer published during an outage is stored and
  handed to Delivery after the restore.

The fuzz harness:

- The two coordinator targets drive the state machine and two swaps through
  one `SqliteSwapStore`. They do not drive the actors, the sidecar or a
  chain.
- The runs of 2026-11-28 were about 1,200 s for each coordinator target and
  300 s for each decoder, on one x86_64 host with 2 jobs. None reported a
  crash, a timeout or an out-of-memory. `xmr_reserve_wire` runs with a 20 s
  per-input timeout, because its own Stage-A seeds take about 4 s each in
  the instrumented build.
- The weekly workflow runs each of the six targets for 120 seconds.

Zcash at take time:

- The devnet's `gen-config.sh` still mints both lane-1 Zcash keys, because
  Zebra's miner address is the Maker's: on the devnet's first lane the
  generator, not each Node, creates the two Zcash keys.
- The Maker's Zcash key is also its Delivery key and its funding key.
- The public Zcash lane is converted to take time and has not run on a
  public network.

Fixed in this version and no longer a limit: the early **Refund** on a Zcash
swap (issue #182). The Zcash actor names the Taker's refund between the locks
only once the Taker's claim window has closed, the Taker Node refuses an
earlier refund request with `-32016` `taker_action_unavailable` and keeps
observing, and the desk's row carries no Refund while it waits.

## LEZ submissions and the sidecar's request journal

- The LEZ sidecar answers a repeated request from what it journaled under
  its request id, except for the submissions whose caller asks again under
  the same request id only after it found the transaction absent and only
  inside its own window: the native escrow pair and its re-plans, the
  revealing claim and its re-plans (the ZEC Maker's follow-up claim too), the
  native refund (the ZEC path's `lez_refund`, and the BTC actor's witnessed
  LEZ refund, which takes the same sidecar slot), and on the XMR path the
  tag-13 escrow pair, the Maker's tag-15 claim, the tag-16 refund and the
  tag-17 punishment. For those, an unknown outcome, or the in-flight marker a
  sidecar killed mid-submission leaves, is decided on the chain again: the
  exact bytes are looked up and, absent, sent once more (one transaction id
  and one nonce, included at most once); a journaled acceptance is decided
  again the same way, except the tag-13 pair's, which its supervisor sends
  on every lock step until it is final. A definite refusal is still replayed
  (issue #187), except for the XMR recoveries (tags 16 and 17), whose every
  outcome is decided again: a refusal of them can lift with time. The XMR
  claim authorization (tag 14) decides an unknown outcome again too.
- A submission refused as `unavailable` before its send is tried again under
  the same request id, for every submission. That covers a node lookup that
  did not answer and an I/O failure reading the sidecar's durable store while
  it classifies the submission (a reservation file or the state directory
  that cannot be opened or read). What the store holds (a corrupt, foreign,
  partial or future-schema entry, a directory or file that is not the
  sidecar's own) and bytes that do not match it stay a definite refusal.
- On the BTC path the sidecar's answer to the witnessed refund changed, but
  the BTC actor never asks again after an unknown outcome, so its behaviour
  did not; its witnessed escrow effects keep one attempt in the
  sidecar (its own journal sends each once; a lost one falls back to
  observation and recovery). So does the reference clock transaction.
- The BTC actor's exact LEZ claim is the exception since version 0.5.0
  ([ADR 0231](../docs/architecture/0231-resend-an-exact-lez-claim-that-did-not-land.md),
  issue #174): a claim whose send failed, ended ambiguously or was cut by a
  stopped process is sent again as the same bytes while the chain shows it
  absent, under the same request id, and the sidecar decides the completed
  witnessed claim's submission on the chain again. Its limits are in the
  [M5 boundary](#m5-boundary).
- The rules above were run on LEZ v0.2.4, where a transaction was either
  included and applied or absent. On LEZ v0.4.1 a third outcome exists, an
  included transaction that reverted; the sidecar classifies it by its
  receipt and treats it as final for its bytes, so "absent" means not
  included at all ([LEZ v0.4.1](#lez-v041)). The devnet scenarios that kill
  the Maker with its LEZ claim held in its sidecar
  (`node:zec:zec-kill-maker-claim:TakerSellsLez`, the claim kill points of
  `node:xmr:xmr-kill-maker:TakerSellsLez`) passed on v0.4.1 in the full
  regression ([LEZ v0.4.1](#lez-v041)).

## M6 boundary

- The signed-off HTML prototypes create no daemon, wallet, or chain effects.
- The historical M6 package certificate covers separate Maker/Taker QML
  packages and product tests. The current M3+ branch adds the effect-bearing BTC
  journey; the video does not by itself prove every historical M6 acceptance
  surface.
- ZEC shield-after-swap guidance exists in the prototype flow and the ZEC
  claim/refund certificates are layered service evidence. They are not proof
  that this BTC video demonstrates M2.
- The isolated browser certificate was produced on native amd64. The wrapper
  deliberately refuses emulation or an unsafe `--no-sandbox` fallback on
  arm64.

## Historical status language

Some imported milestone records say `closure candidate`, `tag pending`, or
describe production packages as not yet implemented. Those statements are
historical checkpoint text. Use [`MILESTONES.md`](MILESTONES.md),
[`EVIDENCE.md`](EVIDENCE.md), and [`docs/submission.md`](../docs/submission.md)
as the current reviewer map.
