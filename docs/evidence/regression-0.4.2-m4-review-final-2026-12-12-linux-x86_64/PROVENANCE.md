# Provenance: full regression at `2f27bbc0` (final head of PR #216), 2026-12-12, Linux x86_64

One operator ran both parties, Maker and Taker, on one host. Everything in this folder was
produced on that host by the Docker devnet of `deploy/`: every test of
`scripts/regress.sh full` (183: `regress.sh list full`), the Node scenarios by
`scripts/node-e2e.py` and the desk journeys by `scripts/ui-e2e.sh`. They ran three at a time on
three lanes, with the Monero regtest chain up (`LEZ_MONERO=1`) and the devnet test hooks built
in (`LEZ_TEST_HOOKS=1`).

## Source

- The invocation ran on `2f27bbc079d42e1dd4c17dc966842c3f6e7a7a4d` (`spel-zec-escrow: re-pin
  the guest built with ark-crypto-primitives 0.5.1`) on `m4-review`, the head of PR #216.
- The checkout was a detached worktree of that commit. It was clean for the image build and for
  the invocation: its `regress.log` prints "(tree dirty: 0)".

This note is committed on top of `2f27bbc0`.

## Escrow guest

`scripts/verify-lez-v02-provisional.sh` ran on this host on `2f27bbc0` on 2026-12-10 (exit 0).
It rebuilt the guest ELF from source: sha256
`45edd4bbbbb760e880a0365cbc3a28349848f831e947b3c8399e04e34478b3cd`, 489,020 bytes, ImageID
`c3aee02ee5cdaae31daf74623fe73c84a10cfdeb132d7e2e1d93854ad8673743`, the verifier's pins. That
ELF is the one `build:escrow` took (`LEZ_V02_PREBUILT_GUEST_ELF`; the step checks it against its
pinned digest).

## Images

All images are local linux/amd64 images, built on this host from `2f27bbc0`. None was pulled
from a registry, and no release was built from this commit. None was reused from an earlier
build: the earlier `m4fix-*` images were removed before this build.

- **Build.** `scripts/from-scratch.sh --workspace <workspace> --only <phase>` with `LEZ_MONERO=1
  LEZ_TEST_HOOKS=1 LEZ_TIMING_PROFILE=fast`, the stack prefix `m4fix` and port offset 2000, and
  `LEZ_WORKSPACE`, `LEZ_PROVISION`, `LEZ_MARKET_ROOT` and `LEZ_WALLET_IDENTITIES` naming that
  workspace. The phases `nix` (2026-12-10 10:03:28Z to 10:14:20Z) and `rust` ran as they are.
  The `build` phase ran step by step (`--only build:<step>`): `lez-services`, `r0vm`, `escrow`,
  `sidecar`, `indexer-module`, `wallet-module`, `zebrad-module`, `swap-node-module`,
  `role-node-modules`, `regenesis` and `identities`. Then `stage`, then each image with
  `docker compose build <service>`, one at a time. The build stopped on 2026-12-10 at
  `build:escrow` when the host's free disk reached its floor, and went on on 2026-12-12 from
  `rust` (13:24:27Z to 13:47:16Z), on the same worktree and workspace. Each phase checks what it
  already holds against the source it builds from; the escrow deployer's output was removed
  before, so `build:escrow` built the deployer from `2f27bbc0`.
- **Departures on x86_64.** `from-scratch.sh` pins some steps for arm64 only:
  - the `host` phase was not run; the host had its tools already;
  - `build:rapidsnark` refuses the x86_64 library (its digest pin is the arm64 one). It was not
    run: the provision directory held the x86_64 rapidsnark v0.0.8 libraries the sidecar's
    build contract names (release zip sha256 `59bdd709…`, checked);
  - `build:zebrad-module` built `zebrad_module.lgx` from `logos-zebrad-module` `ab43ad34`, sha256
    `08b6afdb92821117bba85ca733dcb50a978764d1a3605a1acd024055f8d74a46` (the same bytes as for
    the 2026-12-07 set), and then stopped, because x86_64 has no pin for it. That package was
    used as built; it is recorded here, not pinned;
  - `build:escrow` took the guest ELF the verifier built (above).

The ids below were read with `docker image inspect` before the run (13:52:01Z):

| image | id | created (UTC) |
|---|---|---|
| `m4fix-maker-node:local` | `sha256:c2a5ef6ed994cd3baa4baf57b253e5486cd042fbe906b638d99ced08db4319ab` | 2026-12-12 13:45 |
| `m4fix-taker-node:local` | `sha256:332e9cb53a1d6ea202b2c73dd2a250b63b6c2fc33181c7ca51aa1810a97d7667` | 2026-12-12 13:46 |
| `m4fix-wallet-module:local` | `sha256:6e68b6bdde2fb9d731101f7925b068c62bd8554f2b9f1eba0b3dad8a4bea7116` | 2026-12-12 13:46 |
| `m4fix-zebra-module:local` | `sha256:a29fe13a1d17bf8367f7ac041f98ed73627e773f0a6ae3b15256667584cf99a5` | 2026-12-12 13:45 |
| `m4fix-network-module:local` | `sha256:0c8a7621d0940b30d546ce3b331c2c9d68e21a82ef4128eea709362ba0f30abf` | 2026-12-12 13:45 |
| `m4fix-basecamp-ui:local` | `sha256:c5f92b740f6f334899aab8b8e77e10b0f1412dc6556580cba1d313b25b2756e0` | 2026-12-12 13:44 |
| `m4fix-services:local` | `sha256:1dabcc95863d0071775f019e71d433bdb66f9c5913d802b7fe4003553d55f0a3` | 2026-12-12 13:43 |
| `m4fix-monerod:local` | `sha256:7cf9b9fc09d0c09f3218849133ae60c47145e188489c8a978d632ba473fbeab4` | 2026-11-27 16:06 |
| `m4fix-btc-miner:local` | `sha256:721b8cd9c1cab683c6e2ae440a037d246103a21562e038aa8ba103fd05feb2a1` | 2026-11-27 16:03 |
| `m4fix-bitcoin-core:local` | `sha256:09c5f13a0c93656bb9f17a93c73b67f94f696926e16d953bf867227c018ef858` | 2026-11-27 16:03 |

For the last three, `docker compose build` took every step from the host's build cache: their
inputs are unchanged since the build that first made them, so the image keeps that creation
time.

**Build source.** `/usr/local/share/lez/build-source.txt` and `sidecar-source.txt` read
`2f27bbc079d42e1dd4c17dc966842c3f6e7a7a4d` in the Maker and Taker of lanes 1, 2 and 3 before
the run, and the Node containers of the three lanes ran the two image ids above (`docker
inspect`). After the run, `build-source.txt` read the same in the lane-1 and lane-2 Maker and
Taker; lane 3 was stopped by then and ran the same image ids.

**Hooks.** The Maker, Taker and bridge executables carry their devnet test hooks
(`LEZ_TEST_HOOKS=1`); the ADR 0218 scenarios use the Maker sidecar's `punish-nonce-thefts`.

**Escrow on chain.** The market bootstrap deployed the escrow on the run's LEZ chain (genesis
block hash `a5ad6b63…`, as the indexer served it for block 1 before the run) in transaction
`a0c5f2bebb96360cc688e4151ce020a3359e9ace7a9798922a894497f3d24d9b`, block 14; its deployment
record reads ImageID `c3aee02e…` and ELF sha256 `45edd4bb…`. Before the run, the sequencer's
`getTransaction` for that transaction returned it from block 14, and its program bytes (from
offset 5 of the transaction) are the verifier's ELF, byte for byte: sha256 `45edd4bb…`, 489,020
bytes.

## The run

- **Host.** Linux 6.8.0, x86_64, 8 cores. Docker 29.1.3. The disk had 75 GB free at the start
  and 70 GB at the end. Nothing else was built or run by this operator on the host during the
  run.
- **Stack.** `up.sh --fresh-lez` made a new LEZ chain on the standing Bitcoin, Zcash and Monero
  regtest chains, `bootstrap-market.sh` deployed the escrow, and the two Nodes were recreated.
  Then `lanes.sh mint 3`, `up.sh --fresh-lez` with `LEZ_LANES=3` (LEZ genesis 2026-12-12
  13:49:34Z; the bootstrap kept the deployment above for it) and `lanes.sh status 3`. Profile
  `fast`.
- **Lanes.** Lane 1 is the stack. Lanes 2 and 3 are one more Maker/Taker pair each, with their
  own Bitcoin Core, miner, Zebra module, `monerod` and wallet-rpcs, on the stack's one LEZ
  network. Lane 3 settles as `maker-lane03`/`taker-lane03`.
- **Invocation.** From the checkout's `deploy/`, with the workspace variables above:
  `LEZ_MONERO=1 LEZ_LANES=3 bash scripts/regress.sh full` (`20261212T135209Z`), 13:52:09Z to
  18:44:49Z, exit 1. `LEZ_REGRESS_DURATIONS` named the `results.tsv` of
  `regression-0.4.0-2026-11-25-macos-arm64-zebra-module`; it only orders the tests.
- **Not committed.** The runner's console output holds host paths and repeats `regress.log`.
  The per-test logs of the 182 tries that passed are not committed. The Node logs the runner
  kept for the failed try and the NOT-EXERCISED try are kept outside git (`OUTSIDE-GIT.sha256`).

## Departures from the 2026-12-07 set

- Every image is built from the head under test, the Maker and Taker Nodes included; there is
  no Node image built by a shorter route and no image of another commit.
- The image build ran in two parts, two days apart, because the host's free disk reached its
  floor at `build:escrow` (above).
- There is one invocation; no fix was made and nothing was rerun.
- The escrow was checked on chain from the deploy transaction's bytes, not only from the
  deployment record.

## Privacy

Nothing here is private. The logs carry:

- step lines, swap and transaction ids, account ids, balances and LEZ heights;
- public SHA-256 hash-lock digests of swaps, and the container paths the scenarios searched.

No key, wallet seed, RPC password, Zebra cookie, capability file, database, `runtime/` or
`market/` content is included. The folder was searched before commit for local paths and for
key, seed, secret, password, cookie, mnemonic, preimage and private-key patterns; it holds no
local path. The only matches are the `secret_digest`/`stored_secret_digest` fields (public
digests, or `null`), the `presented_preimage` fields of the Monero scenarios (all `null`), and
in `e2e/zec-maker-early-claim.json` the container path of the Taker's claim preimage file (its
name, never its content).
