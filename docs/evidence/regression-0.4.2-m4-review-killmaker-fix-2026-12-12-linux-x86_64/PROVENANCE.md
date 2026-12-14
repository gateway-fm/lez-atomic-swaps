# Provenance: full regression at `e3f2fd1a` (the kill-maker fix), 2026-12-12, Linux x86_64

One operator ran both parties, Maker and Taker, on one host. Everything in this folder was
produced on that host by the Docker devnet of `deploy/`:

- **What ran.** Every test of `scripts/regress.sh full` (183: `regress.sh list full`), then five
  single-test invocations (`regress.sh run`).
- **The drivers.** The Node scenarios are run by `scripts/node-e2e.py` and the desk journeys by
  `scripts/ui-e2e.sh`.
- **How they ran.** The full run went three at a time on three lanes; the reruns on lane 1 alone.
  The Monero regtest chain was up (`LEZ_MONERO=1`) and the devnet test hooks were built in
  (`LEZ_TEST_HOOKS=1`).

## Source

- **The commit.** Every invocation ran on `e3f2fd1aac979d840874be4044a6b16cd447886f`
  (`docs(evidence): diagnose the kill-maker failure of the 2f27bbc0 run`) on `m4-review`.
- **What it holds.** On top of `fa0cea8d`:
  - `c76da3d0` (`btc-role-lifecycle: keep the LEZ prepare request id across a restart`), the
    fix;
  - `e3f2fd1a`, documentation only.
- **The checkout.** A detached worktree of that commit. It was clean for the image build and for
  every invocation: each `regress.log` prints "(tree dirty: 0)".

This note is committed on top of `e3f2fd1a`.

## Escrow guest

- **Not rebuilt.** The escrow and its guest did not change between `2f27bbc0` and `e3f2fd1a`:
  nothing under `compat/` changed.
- **The ELF used.** `build:escrow` took the guest ELF that `scripts/verify-lez-v02-provisional.sh`
  rebuilt on this host for `2f27bbc0` (2026-12-10, exit 0), through
  `LEZ_V02_PREBUILT_GUEST_ELF`; the step checks it against its pinned digest.
  - sha256 `45edd4bbbbb760e880a0365cbc3a28349848f831e947b3c8399e04e34478b3cd`, 489,020 bytes;
  - ImageID `c3aee02ee5cdaae31daf74623fe73c84a10cfdeb132d7e2e1d93854ad8673743`.

## Images

All images are local linux/amd64 images, built on this host from `e3f2fd1a`. None was pulled
from a registry, and no release was built from this commit.

- **Build.** `scripts/from-scratch.sh --workspace <workspace> --only <phase>`.
  - **Settings.** `LEZ_MONERO=1 LEZ_TEST_HOOKS=1 LEZ_TIMING_PROFILE=fast`, the stack prefix
    `m4fix` and port offset 2000, with `LEZ_WORKSPACE`, `LEZ_PROVISION`, `LEZ_MARKET_ROOT` and
    `LEZ_WALLET_IDENTITIES` naming that workspace. The workspace and worktree are the ones of
    the `2f27bbc0` set.
  - **Phases, in order** (2026-12-12 22:38:50Z to 22:45:24Z):
    1. `nix` and `rust`;
    2. `build:<step>` one at a time: `lez-services`, `r0vm`, `escrow`, `sidecar`,
       `indexer-module`, `wallet-module`, `zebrad-module`, `swap-node-module`,
       `role-node-modules`, `regenesis` and `identities`;
    3. `stage`, which compiles and packages the Nodes.
  - **Images.** Then each image with `docker compose build <service>`, one at a time
    (22:45:24Z to 22:46:53Z).
- **Departures on x86_64,** as for the `2f27bbc0` set:
  - the `host` phase and `build:rapidsnark` were not run; the provision directory held the
    x86_64 rapidsnark v0.0.8 libraries;
  - `build:zebrad-module` built `zebrad_module.lgx` with the same bytes as before (sha256
    `08b6afdb92821117bba85ca733dcb50a978764d1a3605a1acd024055f8d74a46`) and then stopped:
    x86_64 has no pin for it. The package was used as built; it is recorded here, not pinned;
  - `build:escrow` took the guest ELF above.
- **The fix is in the Nodes.** The staged `lez_maker_node.lgx` and `lez_taker_node.lgx` were
  written at 22:45:22Z with build source `e3f2fd1a`. Both Node executables in them contain the
  fix's literals `prepare-escrow-request-id` and `sidecar.spawn.lock`.

The ids below were read with `docker image inspect` before the run (22:51:44Z):

| image | id | created (UTC) |
|---|---|---|
| `m4fix-maker-node:local` | `sha256:d81cfd8dc2c9aef25cd2eaf81c281d68882f510a8fb4f9cd8dcee0b5de940e56` | 2026-12-12 22:45 |
| `m4fix-taker-node:local` | `sha256:2deecc3ff39927537a5bd556bcff8bfd6a3ebe57c55538e2d5a3d76f58bf496d` | 2026-12-12 22:46 |
| `m4fix-wallet-module:local` | `sha256:6ea95fe2ace4f9886271a5ee81f57c60fa8228c53512c93a75806eb85bd1f771` | 2026-12-12 13:46 |
| `m4fix-zebra-module:local` | `sha256:7eca174905dafdc215fa10dc7f0247612b7248b616df48cd5fab663679694ba5` | 2026-12-12 13:45 |
| `m4fix-network-module:local` | `sha256:1df95af9b25d9e3f41656d32390ebaaab67bc909f0f1ceb641f96ed436def546` | 2026-12-12 13:45 |
| `m4fix-basecamp-ui:local` | `sha256:43a77c4e51333cc8f5d290babf413ca9111ebc6f336843e80856537e7c5c7ab9` | 2026-12-12 13:44 |
| `m4fix-services:local` | `sha256:1641dd05394ffdefd77db7ff0e5a8d3c9d58ffdc9e46e78249c7a3c7201ea89d` | 2026-12-12 13:43 |
| `m4fix-monerod:local` | `sha256:96efaaaf42c41f6defc731b15c5754a45b78677aa6cf15d1beb4d8b9f885c702` | 2026-11-27 16:06 |
| `m4fix-btc-miner:local` | `sha256:ba877d2cbc8e418a009c95fa944dea682940cd2204eadd681471428dd2b9ecab` | 2026-11-27 16:03 |
| `m4fix-bitcoin-core:local` | `sha256:f0a0a85fccbc85396086dbbfe2afdb2b27f81c746cdba881e3f47c897da7ecc2` | 2026-11-27 16:03 |

**Only the Node images are new.** For every other image, `docker compose build` took every step
from the host's build cache. Their inputs are unchanged since the build that first made them,
so the image keeps that creation time. The fix changes only the Maker and Taker Nodes.

**Build source.**

- **Before the run.** `/usr/local/share/lez/build-source.txt` and `sidecar-source.txt` read
  `e3f2fd1aac979d840874be4044a6b16cd447886f` in the Maker and Taker of lanes 1, 2 and 3. The
  Node containers of the three lanes ran the two Node image ids above (`docker inspect`).
- **After the kill-maker reruns** (04:41:49Z), `build-source.txt` read the same in the lane-1
  Maker and Taker, and they ran the same image ids.

**Hooks.** The Maker, Taker and bridge executables carry their devnet test hooks
(`LEZ_TEST_HOOKS=1`).

**Escrow on chain.** The market bootstrap deployed the escrow on the run's LEZ chain.

- **The deployment.** Transaction
  `a0c5f2bebb96360cc688e4151ce020a3359e9ace7a9798922a894497f3d24d9b`, block 17. Its deployment
  record reads ImageID `c3aee02e…`, ELF sha256 `45edd4bb…` and genesis block hash `a5ad6b63…`.
- **The bytes on chain.** Before the run, the sequencer's `getTransaction` returned that
  transaction. Its program bytes, from offset 5, are the verifier's ELF byte for byte: sha256
  `45edd4bb…`, 489,020 bytes.

## The run

- **Host.** Linux 6.8.0, x86_64, 8 cores. Docker 29.1.3. The disk had 75 GB free at the start of
  the full run and 68 GB after the last rerun. Nothing else was built or run by this operator on
  the host during the runs.
- **Stack.**
  1. `up.sh --fresh-lez` made a new LEZ chain on the standing Bitcoin, Zcash and Monero regtest
     chains, `bootstrap-market.sh` deployed the escrow, and the two Nodes were recreated.
  2. Then `lanes.sh mint 3`, `up.sh --fresh-lez` with `LEZ_LANES=3` and `lanes.sh status 3`. The
     LEZ genesis is 2026-12-12 22:49:20Z, and the bootstrap kept the deployment above for it.
  3. Profile `fast`.
- **Lanes.** Lane 1 is the stack. Lanes 2 and 3 are one more Maker/Taker pair each, with their
  own Bitcoin Core, miner, Zebra module, `monerod` and wallet-rpcs, on the stack's one LEZ
  network.
- **Invocations.** All from the checkout's `deploy/`, with the workspace variables above and
  `LEZ_MONERO=1`.
  - **Full:** `LEZ_LANES=3 bash scripts/regress.sh full` (`20261212T225147Z`), 22:51:47Z to
    03:41:47Z, exit 1. `LEZ_REGRESS_DURATIONS` named the `results.tsv` of
    `regression-0.4.0-2026-11-25-macos-arm64-zebra-module`; it only orders the tests.
  - **Reruns:** one `LEZ_LANES=1 bash scripts/regress.sh run <test>` each, on the same stack
    and chain, right after:
    - `20261213T034147Z`, `20261213T035527Z` and `20261213T040856Z`
      (`node:btc:kill-maker:TakerSellsForeign`);
    - `20261213T042211Z` (`node:btc:kill-maker:TakerSellsLez`);
    - `20261213T044159Z` (`node:xmr:xmr-punish:TakerSellsLez`).

    Each exited 0.
- **Not committed.**
  - The runners' console output: it holds host paths and repeats `regress.log`.
  - The per-test logs of the 180 passing tries of the full run other than the two
    `node:btc:kill-maker` tries.
  - The reruns' copies of the stack's evidence directory.
  - The Node logs the runner kept for the failed try. They are kept outside git
    (`OUTSIDE-GIT.sha256`).

## Departures from the 2f27bbc0 set

- **The build.** It ran in one go, on the worktree and workspace of the `2f27bbc0` set, and the
  host's build cache served every image whose inputs did not change (above).
- **The escrow verifier** was not run again (no change under `compat/`).
- **Reruns.** Five single-test reruns follow the full run, as separate invocations: the
  kill-maker reruns the fix asked for, and one of the full run's only failure. Nothing was
  rerun inside the full invocation.

## Privacy

Nothing here is private. The logs carry:

- step lines, swap and transaction ids, account ids, balances and LEZ heights;
- public SHA-256 hash-lock digests of swaps, and the container paths the scenarios searched.

No key, wallet seed, RPC password, Zebra cookie, capability file, database, `runtime/` or
`market/` content is included. The folder was searched before commit for local paths and for
key, seed, secret, password, cookie, mnemonic, preimage and private-key patterns. It holds no
local path. The only matches are:

- the `secret_digest`/`stored_secret_digest` fields (public digests, or `null`);
- the `presented_preimage` fields of the Monero scenarios (all `null`);
- in `e2e/zec-maker-early-claim.json`, the container path of the Taker's claim preimage file
  (its name, never its content) and the names of its claim probes (their transaction ids and
  balances, never a preimage).
