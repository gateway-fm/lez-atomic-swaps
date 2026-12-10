# LEZ Atomic Swaps

Swap native Bitcoin and LEZ without handing settlement to a custodian, wrapped
asset, or bridge operator.

This repository contains the protocol, Rust services, local chains, Maker and
Taker Basecamp apps, and reproducible evidence for a complete BTC → LEZ swap.
It uses Taproot/MuSig2 adaptor signatures on Bitcoin, witnessed escrow on LEZ,
signed offer discovery over Logos Delivery, and private negotiation over Logos
Chat.

The same desks and Nodes also swap Zcash and LEZ (Milestone 2, accepted at
release [v0.3.6](https://github.com/gateway-fm/lez-atomic-swaps/releases/tag/v0.3.6)
on 2026-11-24, [rfp#122](https://github.com/logos-co/rfp/issues/122#issuecomment-7136329275)):
a BIP-199 hash-time-locked contract on Zcash's transparent pool against the
same LEZ escrow, on Zebra 7 regtest and the private LEZ devnet. The SDK and
its lifecycle are in [`docs/sdk-lez-zec.md`](docs/sdk-lez-zec.md), node setup
in [`docs/zcash-testnet-setup.md`](docs/zcash-testnet-setup.md).

Version 0.4.0 adds Monero and LEZ (Milestone 4), in one direction, the Taker
selling LEZ: a 2-of-2 Monero key split whose shares are revealed by MuSig2
adaptor signatures on the LEZ escrow, bound to the Monero keys by a
cross-curve DLEQ proof. It runs through both Nodes and both desks on Monero
regtest and the private LEZ devnet; the Nodes, without the desks, also
completed, refunded and punished a swap once on public Monero Stagenet with
LEZ on the devnet
([`docs/monero-stagenet-guide.md`](docs/monero-stagenet-guide.md)). The SDK is in
[`docs/sdk-lez-xmr.md`](docs/sdk-lez-xmr.md), the order and its departures
from the BTC/ZEC flow in
[ADR 0217](docs/architecture/0217-xmr-taker-sells-lez-deviates-from-the-common-flow.md),
and each deliverable with its proof in
[`docs/m4-acceptance-checklist.md`](docs/m4-acceptance-checklist.md).

Version 0.5.0 adds the operator's side (Milestone 5): the Maker daemon hosted
by Logos core or run under systemd, `lez-maker-cli` and `lez-taker-cli`
driving swaps of all three pairs, a price source that is either a local price
or a module behind a C ABI, documented behaviour while Logos Delivery or Chat
is unavailable, and fuzz targets on the swap coordinator and its store. A
Zcash swap is now agreed by the two Nodes at take time, each with its own
key, and the prepared catalog is gone. It runs on the private devnet; each
deliverable with its proof and its limits is in
[`docs/m5-acceptance-checklist.md`](docs/m5-acceptance-checklist.md).

[**Watch the 1:53 product walkthrough**](media/lez-btc-ui-swap-demo.mp4) ·
[**Open the interactive deck**](media/lez-btc-m1-m3-m6-submission.html) ·
[**Get the latest release**](https://github.com/gateway-fm/lez-atomic-swaps/releases/latest) ·
[**Read the protocol diagrams**](docs/diagrams.md)

[![Maker and Taker complete a BTC-to-LEZ swap](media/screenshots/lez-btc-m1-m3-m6-submission-cover.png)](media/lez-btc-ui-swap-demo.mp4)

> **Project status:** the private-local BTC/LEZ, ZEC/LEZ and XMR/LEZ product paths work end to end
> and are covered by real-chain, recovery, concurrency, UI, and offline tests.
> Public-network operation, production key management, and an independent
> cryptographic audit are still in progress. The tree targets LEZ v0.4.1, and
> its full devnet regression (200 tests, one host, private chains) on the escrow
> guest it pins is [regression-0.5.0-lez-0.4.1-2026-12-04-linux-x86_64](docs/evidence/regression-0.5.0-lez-0.4.1-2026-12-04-linux-x86_64/);
> the earlier milestone runs ran on LEZ v0.2.4 ([limitations](submission/LIMITATIONS.md#lez-v041)).

## What works today

| Product capability | Current implementation |
|---|---|
| Native BTC ↔ LEZ settlement | Bitcoin Core regtest plus a private LEZ v0.4.1 devnet; no wrapped asset |
| Native ZEC ↔ LEZ settlement | Zebra 7.1.0 regtest (NU7), run as `zebrad_module` in a Basecamp, plus the same LEZ devnet; a BIP-199 HTLC on Zcash's transparent pool |
| Native XMR ↔ LEZ settlement | Monero 0.18.5.1 regtest plus the same LEZ devnet; the Taker sells LEZ only; Monero is off unless the stack starts with `LEZ_MONERO=1` |
| Maker liquidity | Wallet-owned offers, inventory, withdrawal, active swaps, and history |
| Taker flow | Authenticated discovery, offer acceptance, progress, and role-owned actions |
| Network transport | Signed offer broadcasts over Logos Delivery and private per-Taker negotiation over Logos Chat |
| Atomic completion | Taproot/MuSig2 adaptor flow reveals the value needed to complete the Bitcoin leg |
| Recovery | Ordered two-lock refunds, first-lock-only recovery, durable replay, and fresh-process continuation |
| Evidence | Explorer-linked transaction identities, balance reconciliation, fees, and replay counters |

The recorded product run completes with **two Bitcoin effects, three LEZ
effects, reconciled wallet balances, and zero replay submissions**. Its
[secret-safe evidence record](docs/evidence/m3-btc-ui-run-m5arm-0825151914.json)
contains the public transaction and block identities shown in the walkthrough.

## Run the product locally

The packaged stack currently targets arm64, including Apple Silicon and arm64
Linux, and requires Docker with Compose. The scripts need bash 4.4 or newer (5.1 for `regress.sh`)
and GNU `timeout`; macOS ships bash 3.2, so on a Mac run
`brew install bash coreutils` once (the scripts say so when it is missing).

**Prebuilt (minutes):** every release ships the images and a bundle. Download
`lez-swap-stack-<tag>-arm64.tar.gz` from the
[latest release](https://github.com/gateway-fm/lez-atomic-swaps/releases/latest):

```sh
tar -xzf lez-swap-stack-v0.5.0-arm64.tar.gz && cd lez-swap-stack-v0.5.0-arm64
./scripts/start.sh               # pull images → wallet identities → chains → market bootstrap → desk suites
```

**From source (hours):** the first build compiles every pinned dependency
natively.

```sh
git clone https://github.com/gateway-fm/lez-atomic-swaps.git
cd lez-atomic-swaps/deploy
./scripts/from-scratch.sh        # first time: sources, payloads, chains, market bootstrap, desk suites
./scripts/up.sh                  # afterwards: config → images → stack → desk verification
```

Each party runs its own Basecamp: the Maker's holds the **LEZ Maker** desk,
the Taker's the **LEZ Taker** desk, and each desk starts its party's signer
and Node, so there is nothing else to start. Open them over VNC:

```sh
open vnc://127.0.0.1:5901   # the Maker's Basecamp
open vnc://127.0.0.1:5902   # the Taker's Basecamp
```

Or connect any VNC client to those ports. The default password is
`lezswap`; override it with `VNC_PASSWORD` before starting the stack. The
steps are in
[`apps/basecamp/README.md`](apps/basecamp/README.md#each-partys-desk-in-its-own-basecamp).

The module catalog that carries the two Basecamp apps belongs to the
organization:
`https://raw.githubusercontent.com/gateway-fm/logos-modules-release-base/main/logos-repo.json`.
Releases up to v0.2.5 named the same catalog under a personal account
([`docs/evidence/review-2026-09-12/README.md`](docs/evidence/review-2026-09-12/README.md));
that address keeps serving until the next release (issue #106). Nothing here
checks that the catalog carries this release's packages. Each desk depends
on its role's Node package (`lez_maker_node`, `lez_taker_node`), which
carries the Node, but the Node's configuration and identity still come from
the Compose stack, so a desk installed from a catalog does not trade on its
own ([`apps/basecamp/README.md`](apps/basecamp/README.md);
[`docs/submission-115.md`](docs/submission-115.md), limitation 1).

The local product also exposes:

| Surface | Address |
|---|---|
| Bitcoin explorer (profile `explorers`: `LEZ_EXPLORERS=1 ./scripts/up.sh`) | <http://127.0.0.1:3002> |
| LEZ explorer and evidence (profile `explorers`) | <http://127.0.0.1:3003/#/evidence> |
| LEZ indexer JSON-RPC | <http://127.0.0.1:8779> |
| Maker owner RPC | `/run/lez/maker/node.sock` inside `lez-maker-node` |
| Taker owner RPC | `/run/lez/taker/node.sock` inside `lez-taker-node` |

### Complete a swap

1. In **LEZ Maker**, publish an offer (the Maker Node signs and
   publishes it through Delivery).
2. In **LEZ Taker**, take that authenticated offer. The Taker Node
   reserves the lot, plans its Bitcoin funding, prepares its LEZ claim, runs
   the signing ceremony with the Maker Node and activates its actor.
3. Follow the lifecycle: **Taker: Lock BTC → Maker Node funds LEZ → Taker:
   Claim LEZ → Maker Node claims Bitcoin**. The Maker's two steps are its
   Node's automatic effects; the Maker desk shows their progress.
4. Publish the completed swap's proof with
   `./scripts/export-node-evidence.py` and inspect the five chain effects in
   the LEZ explorer's evidence view and in the Taker desk.

Each dashboard exposes only the action owned by that role. The standing local
chains persist between swaps, so balances and history accumulate like they do
on long-lived networks. `deploy/README.md` has a step-by-step manual test
walkthrough with the commands that show what each Node did.

Verify the running product without starting another swap:

```sh
./scripts/verify-all.sh
docker compose --env-file runtime/runtime.env ps
docker compose --env-file runtime/runtime.env logs --tail=200 \
  maker-node taker-node
```

Stop it with `./scripts/down.sh`. Add `--wipe` only when you intentionally want
to remove generated local chain and wallet state.

## How the swap becomes atomic

For the direction shown in the walkthrough, the Taker buys **1,000 LEZ** for
**0.01 BTC**:

1. The Taker locks Bitcoin into the agreed Taproot output.
2. After the Bitcoin lock is canonical, the Maker funds the LEZ escrow.
3. The Taker claims LEZ using the verified adaptor pre-signature path.
4. The canonical LEZ claim reveals the value the Maker needs to complete the
   Bitcoin signature and claim BTC—without another Taker message.

The reverse economic direction uses the same role ordering. The Taker funds the
first leg; the Maker funds the second and receives the earlier refund deadline.
If the happy path stops, the protocol uses canonical chain observations and
ordered refund windows so the second leg resolves before the first.

```mermaid
flowchart LR
    M[Maker Basecamp] --> MD[Maker daemon]
    T[Taker Basecamp] --> TS[Taker service]
    MD -- signed offers --> D[Logos Delivery]
    D -- authenticated discovery --> TS
    MD <-->|private negotiation| C[Logos Chat]
    C <-->|private negotiation| TS
    MD --> R[Durable swap state]
    TS --> R
    R --> B[Bitcoin Core]
    R --> L[LEZ v0.4.1]
    B --> E[Explorers and evidence]
    L --> E
```

Delivery and Chat move discovery and negotiation messages. Rust signatures,
role contributions, countersigned agreements, chain identities, durable
effects, and replay authority remain the protocol source of truth. Chat
sessions intentionally live only as long as their apps; accepted agreements
and settlement state survive restarts.

## Build and test

Building an independent maker policy, taker bot, or operator tool? Start with
the [maker/taker API reference](docs/api/README.md),
[extension scope proposal](docs/api/proposal.md), and
[dependency-free client example](examples/owner-api/owner_rpc.py). The nodes
provide swap mechanics; your application supplies trading policy through the
documented owner API.

Inspect the complete Rust workspace directly from a fresh checkout:

```sh
cargo metadata --locked --no-deps
./scripts/run-public-offline-e2e.sh
```

After its pinned container image and dependency cache are available, the
offline suite runs in a one-off Linux container with Docker networking disabled.
That is the supported path for Linux-only process hardening on macOS and does
not touch the long-running demo stack. The Maker and Taker Nodes build only the
BTC↔LEZ path by default; pass `--features pair-zec,pair-xmr` to compile the
other pairs' actors and tests. The cached image must match Docker's
architecture; set `LEZ_OFFLINE_RUST_IMAGE` to a cached native Rust 1.96.0 image
when using a custom image cache.

Useful focused gates:

```sh
./scripts/verify-public-repository.sh
./scripts/test-v0-1-1-release-media-contract.sh
./scripts/check-bitcoin-core-isolation.sh
npm run test:m6:basecamp:contract
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for formatting, Clippy, dependency,
licence, architecture, DCO, and security-review requirements.

## Find your way around

| Path | What lives there |
|---|---|
| [`crates/`](crates/) | Protocol types, the [LEZ/BTC swap SDK](docs/sdk-lez-btc.md), durable stores, Maker daemon, Taker service, and runners |
| [`lez/`](lez/) | The [LEZ escrow](lez/escrow/README.md) (program, guest build and deployer), the [LEZ sidecar](lez/sidecar/README.md) and the separately locked XMR release service, all on LEZ v0.4.1 |
| [`apps/basecamp/`](apps/basecamp/) | Buildable Maker and Taker Logos Basecamp packages |
| [`apps/m6-prototypes/`](apps/m6-prototypes/) | Fast, no-effects product journey prototypes |
| [`deploy/`](deploy/) | Dockerized chains, services, explorers, UI, evidence, and operator scripts |
| [`tests/`](tests/) | Local-chain, UI, transport, security, and integration tests |
| [`docs/architecture/`](docs/architecture/) | Protocol decisions, safety arguments, and operational design |
| [`docs/evidence/`](docs/evidence/) | Secret-safe records from real local runs |
| [`submission/`](submission/) | Reviewer map of M1 to M6, limitations, evidence index, reproduction guide, and release checksums |
| [`media/`](media/) | Interactive deck, PDF, walkthrough, captions, and screenshots |

Operator documents:

| Document | What it covers |
|---|---|
| [Maker installation](docs/maker-install.md) | The Maker daemon hosted by Logos core and as a systemd service, and how the two differ |
| [systemd install guide](docs/maker-systemd-install.md) | Both Nodes as hardened systemd units, step by step |
| [CLI reference](docs/cli-reference.md) | Every command of `lez-maker-cli` and `lez-taker-cli` |
| [Owner API reference](docs/api/README.md) | The JSON-RPC methods behind the CLIs and the desks |
| [Delivery and Chat outages](docs/delivery-chat-outage.md) | What each role can do while Logos Delivery or Chat is unavailable |
| [Swap coordinator](docs/swap-coordinator.md) | The state machine, its persistence, crash recovery and concurrent-swap isolation |
| [Price module guide](docs/price-module-guide.md) | Writing and running a Logos price module for the Maker |
| [M5 acceptance checklist](docs/m5-acceptance-checklist.md) | Each M5 deliverable (daemon, CLIs, coordinator, price source, outage handling, fuzz harness) with its proof and its limits |

Version 0.5.0 covers the M1 protocol foundation, the M2 ZEC/LEZ pair, the M3
BTC/LEZ vertical slice, the M4 XMR/LEZ pair (one direction, the Taker selling
LEZ, see [`docs/sdk-lez-xmr.md`](docs/sdk-lez-xmr.md)), the M5 Maker daemon,
CLIs, swap coordinator, price source and fuzz harness
([`docs/m5-acceptance-checklist.md`](docs/m5-acceptance-checklist.md)) and the
M6 Maker/Taker experience, with LEZ on private local chains. Public-network operation is not
part of it, apart from Monero Stagenet: the Nodes completed, refunded and
punished a swap there once, with LEZ on the devnet
([`docs/monero-stagenet-guide.md`](docs/monero-stagenet-guide.md)). Release
notes are on the
[release page](https://github.com/gateway-fm/lez-atomic-swaps/releases/latest).

## Contributing and security

Issues and focused pull requests are welcome. Behaviour changes should name the
affected Maker, Taker, operator, or recovery journey and include a regression
test. All commits require a [Developer Certificate of Origin](https://developercertificate.org/)
sign-off; see [CONTRIBUTING.md](CONTRIBUTING.md).

Please do not open a public issue for a suspected vulnerability. Follow the
private process in [SECURITY.md](SECURITY.md).

## License

Project-authored source and media are available under MIT OR Apache-2.0. See
[LICENSE](LICENSE), [LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE), and
[THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES).
