# Provenance: full regression at `c0e7fe66` (M4 review fixes), 2026-12-07/08, Linux x86_64

One operator ran both parties, Maker and Taker, on one host. Everything in this folder was
produced on that host by the Docker devnet of `deploy/`: every test of
`scripts/regress.sh full` (183: `regress.sh list full`), the Node scenarios by
`scripts/node-e2e.py` and the desk journeys by `scripts/ui-e2e.sh`. They ran three at a time on
three lanes, with the Monero regtest chain up (`LEZ_MONERO=1`) and the devnet test hooks built
in (`LEZ_TEST_HOOKS=1`).

## Source

- **Invocation 1** ran on `c0e7fe66543f7be0d6b2bdda8312ed90fbce357d` (`docs: compute units
  measured on the escrow c3aee02e… (#211, P1)`) on `m4-review`, 41 commits on top of release
  0.4.2 (`49332082`).
- The checkout was a detached worktree of that commit. It was clean for the image build and for
  the invocation: its `regress.log` prints "(tree dirty: 0)".

- **Invocation 2** ran on `40b431bb01da26bede5357203962295efb31dc86` and **invocation 3** on
  `294d103bdb2c2cbefd651b3420126d139dc9a6fb`, the two fixes of the Taker Node's view. Each time
  the same worktree was moved to that commit, clean ("(tree dirty: 0)"). Neither commit changes
  anything under `deploy/`, `tests/` or `scripts/`: the runner and the scenarios are those of
  invocation 1.

This note is committed on top of `294d103b`.

## Images

All images are local linux/amd64 images, built on this host. None was pulled from a registry,
and no release was built from this commit.

- **Build.** `scripts/from-scratch.sh --workspace <workspace> --only <phase>` with `LEZ_MONERO=1
  LEZ_TEST_HOOKS=1 LEZ_TIMING_PROFILE=fast`, the stack prefix `m4fix` and port offset 2000, and
  `LEZ_WORKSPACE`, `LEZ_PROVISION`, `LEZ_MARKET_ROOT` and `LEZ_WALLET_IDENTITIES` naming that
  workspace. It ran from 2026-12-07 20:57:03Z to 21:46:04Z. The phases `nix` and `rust` ran as
  they are. The `build` phase ran step by step (`--only build:<step>`): `lez-services`, `r0vm`,
  `escrow`, `sidecar`, `indexer-module`, `wallet-module`, `swap-node-module`,
  `role-node-modules`, `regenesis` and `identities`. Then `stage`, then each image with
  `docker compose build <service>`, one at a time.
- **Departures on x86_64.** `from-scratch.sh` pins some steps for arm64 only:
  - the `host` phase was not run; the host had its tools already;
  - `build:rapidsnark` refuses the x86_64 library (its digest pin is the arm64 one). It was not
    run: the provision directory held the x86_64 rapidsnark v0.0.8 libraries the sidecar's
    build contract names (release zip sha256 `59bdd709…`, checked);
  - `build:zebrad-module` built `zebrad_module.lgx` from `logos-zebrad-module` `ab43ad34`, sha256
    `08b6afdb92821117bba85ca733dcb50a978764d1a3605a1acd024055f8d74a46`, and then stopped,
    because x86_64 has no pin for it. That package was used as built; it is recorded here, not
    pinned;
  - `build:escrow` took the guest ELF from `LEZ_V02_PREBUILT_GUEST_ELF`: the ELF that
    `scripts/verify-lez-v02-provisional.sh` built and checked on this host for `c0e7fe66`'s
    escrow (sha256 `45edd4bbbbb760e880a0365cbc3a28349848f831e947b3c8399e04e34478b3cd`, 489,020
    bytes, ImageID `c3aee02e…`). The step checks it against its pinned digest.

The ids below were read with `docker image inspect` before the run (21:48:29Z):

| image | id | created (UTC) |
|---|---|---|
| `m4fix-maker-node:local` | `sha256:79b8b503d90f88c4fee007e911848c97311b47f831919e88ee43bba567aba413` | 2026-12-07 21:44 |
| `m4fix-taker-node:local` | `sha256:ae01d6e55fb4d5146e5b250e8ed34a338488760afd098114cf6a4551aa98abe1` | 2026-12-07 21:45 |
| `m4fix-wallet-module:local` | `sha256:979de020b03851f7ea6ee063ea9b06bdb966d7ee9bc2808fdd339752bf7e897f` | 2026-12-07 21:45 |
| `m4fix-zebra-module:local` | `sha256:9e9d9c24b8406a7de7fd82449b037bd697e69198eb4ae598fa6f3c081cff2f79` | 2026-12-07 21:44 |
| `m4fix-network-module:local` | `sha256:2121dcfa4263c546a5f37c34136cdda81b8f31d1a9ea71db18c4be317ca66bb3` | 2026-12-07 21:44 |
| `m4fix-basecamp-ui:local` | `sha256:0d74a9ebec73ff32686a9dd577c3e16f9ab6a6de3a16f1fb4670f621416213b3` | 2026-12-07 21:42 |
| `m4fix-monerod:local` | `sha256:5b0e6f39905a06cccd2a7dc700bc59ce1e8077d156f913d738d63a0183de0f48` | 2026-11-27 16:06 |
| `m4fix-btc-miner:local` | `sha256:4889ae960702ad439c91a078834b513993fe709623c622fba7ab34ca400f32bd` | 2026-11-27 16:03 |
| `m4fix-services:local` | `sha256:bc9d7ce6bbcb5dc60cee3f39c9c6205dcd3da1b73d092bae855febe20a39b314` | 2026-11-27 16:03 |
| `m4fix-bitcoin-core:local` | `sha256:5bd4068e8b1ca6825fe3b80d79f1503ba741e3c45f5b24a0bee88effe38f1391` | 2026-11-27 16:03 |

For the last four, `docker compose build` ran on this build and took every step from its cache:
their inputs are the same at `c0e7fe66` as in the earlier build that made them.

**Build source.** `/usr/local/share/lez/build-source.txt` and `sidecar-source.txt` read
`c0e7fe66543f7be0d6b2bdda8312ed90fbce357d` in the lane-1 Maker and Taker before the run. After
the run, `build-source.txt` read the same in the lane-2 Maker and Taker. The lane-3 Node
containers ran the same two image ids as lanes 1 and 2 (`docker inspect`).

**Hooks.** The Maker, Taker and bridge executables carry their devnet test hooks
(`LEZ_TEST_HOOKS=1`); the ADR 0218 scenarios use the Maker sidecar's `punish-nonce-thefts`.

**Escrow.** The escrow the market bootstrap deployed has ImageID
`c3aee02ee5cdaae31daf74623fe73c84a10cfdeb132d7e2e1d93854ad8673743`, as the provisional verifier
reproduced it from source on this host.

## Images of invocations 2 and 3

Only the Taker Node image was built again, each time from the commit under test; every other
image is the `c0e7fe66` build above, the same ids, tagged again (`fix211` for invocation 2,
`fix211b` for invocation 3). The Maker Node image stays `sha256:79b8b503…`: no Maker code differs
between `c0e7fe66` and `294d103b`.

| image | id | build source |
|---|---|---|
| `m4fix-taker-node:fix211` (invocation 2) | `sha256:dcbd78a5521751125d23454463d87d1eb484536b35a8cbe7fec0a43300248578` | `40b431bb` |
| `m4fix-taker-node:fix211b` (invocation 3) | `sha256:5cdbf717128d97c80044c2b611e52bca278ebfd31c609a443eb88fcf77a8a60f` | `294d103b` |

The Taker images were built with less disk than `from-scratch.sh` takes, on a host held to a
free-disk floor while invocation 1 ran: the Taker Node's binaries from the `rust` phase's cargo
build (the same image, cache, features and devnet hooks), `--only build:sidecar`, the `stage`
phase's Taker lines (the sidecar of tree `c167ad46`, unchanged since `c0e7fe66`),
`scripts/package-role-node.sh taker`, and `docker build` of `images/taker-node` with the
`m4fix-basecamp-ui:local` image as its `basecamp` base (the desk is unchanged). The Taker's Node
package is the one `package-role-node.sh` writes, without the release set's dependency pins
(`stage` pins them with the Nix outputs; the image build reduces each dependency to its name).
`build-source.txt` read `40b431bb…` and `294d103b…` in the Taker container of each invocation,
`c0e7fe66…` in the Maker's.

## The run

- **Host.** Linux 6.8.0, x86_64, 8 cores. Docker 29.1.3. The disk had 46 GB free at the start
  and 49 GB at the end. Other work ran on the same host during the run: the operator built and
  tested the fix (`40b431bb`) and one Taker Node image from it between 22:58Z and 23:25Z; free
  disk fell to 37 GB at 23:21Z during that build. No test failed or was retried in that time.
- **Stack.** `up.sh --fresh-lez` with `LEZ_LANES=3` made a new LEZ chain (genesis 2026-12-07
  21:48:43Z) on the standing Bitcoin, Zcash and Monero regtest chains, and the market bootstrap
  deployed the escrow. Profile `fast`.
- **Lanes.** Lane 1 is the stack. Lanes 2 and 3 are one more Maker/Taker pair each, with their
  own Bitcoin Core, miner, Zebra module, `monerod` and wallet-rpcs, on the stack's one LEZ
  network. Lane 3 settles as `maker-lane03`/`taker-lane03`, minted by `lanes.sh mint 3` at
  21:48:35Z and funded at the genesis of each chain.
- **Invocation 1.** From the checkout's `deploy/`, with the workspace variables above:
  `LEZ_MONERO=1 LEZ_LANES=3 bash scripts/regress.sh full` (`20261207T215133Z`), 21:51:33Z to
  02:37:38Z, exit 1. `LEZ_REGRESS_DURATIONS` named the `results.tsv` of
  `regression-0.4.0-2026-11-25-macos-arm64-zebra-module`; it only orders the tests.
- **Invocations 2 and 3.** `up.sh` with `LEZ_IMAGE_TAG` set to the fix's tag and
  `LEZ_IMAGES=present` recreated both Nodes on the standing chain; then from `deploy/`:
  `LEZ_MONERO=1 LEZ_LANES=1 LEZ_REGRESS_RECORD=1 bash scripts/regress.sh run
  node:xmr:xmr-refund-after-punish-time:TakerSellsLez
  node:xmr:xmr-maker-never-funds-late-refund:TakerSellsLez
  ui:xmr:xmr-maker-never-funds:TakerSellsLez` (`20261208T023955Z`, exit 1), and
  `LEZ_MONERO=1 LEZ_LANES=1 bash scripts/regress.sh run
  node:xmr:xmr-refund-after-punish-time:TakerSellsLez` (`20261208T033438Z`, exit 0). Free disk
  touched 40 GB at 03:31:42Z, between them, while the `294d103b` Taker image was built.
- **Not committed.** The runner's console output holds host paths and repeats `regress.log`.
  The per-test logs of the 181 tries of invocation 1 that passed are not committed; every try
  of invocations 2 and 3 is. The Node logs the runner kept for the three failed tries and the
  NOT-EXERCISED try are kept outside git (`OUTSIDE-GIT.sha256`). The desk recording of
  invocation 2 is kept outside git too (its SHA-256 is in the demos folder).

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
