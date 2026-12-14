# Provenance: full regression at `051a4d29` (the xmr-punish harness fix), 2026-12-13, Linux x86_64

One operator ran both parties, Maker and Taker, on one host. Everything in this folder was
produced on that host by the Docker devnet of `deploy/`:

- **What ran.** Every test of `scripts/regress.sh full` (183: `regress.sh list full`), then three
  single-test invocations (`regress.sh run`).
- **The drivers.** The Node scenarios are run by `scripts/node-e2e.py` and the desk journeys by
  `scripts/ui-e2e.sh`.
- **How they ran.** The full run went three at a time on three lanes; the reruns on lane 1 alone.
  The Monero regtest chain was up (`LEZ_MONERO=1`) and the devnet test hooks were built in
  (`LEZ_TEST_HOOKS=1`).

## Source

- **The commit.** Every invocation ran on `051a4d293bc419da6d4d66472cdc704f12a079dd`
  (`node-e2e: xmr-punish waits for the Taker to find the punishment final`) on
  `m4-fix-forward`.
- **What it holds.** One commit on top of `28f14781`, whose tree was merged to `main` as #216.
  It changes `deploy/scripts/node-e2e.py` and its test only.
- **The checkout.** A detached worktree of that commit. It was clean for the image build and for
  every invocation: each `regress.log` prints "(tree dirty: 0)".

This note is committed on top of `051a4d29`.

## Escrow guest

- **Not rebuilt.** Nothing under `compat/` changed since `2f27bbc0`.
- **The ELF used.** `build:escrow` took the guest ELF that `scripts/verify-lez-v02-provisional.sh`
  rebuilt on this host for `2f27bbc0` (2026-12-10, exit 0), through
  `LEZ_V02_PREBUILT_GUEST_ELF`; the step checks it against its pinned digest.
  - sha256 `45edd4bbbbb760e880a0365cbc3a28349848f831e947b3c8399e04e34478b3cd`, 489,020 bytes;
  - ImageID `c3aee02ee5cdaae31daf74623fe73c84a10cfdeb132d7e2e1d93854ad8673743`.

## Images

All images are local linux/amd64 images, built on this host from `051a4d29`. None was pulled
from a registry, and no release was built from this commit.

- **Build.** `scripts/from-scratch.sh --workspace <workspace> --only <phase>`, as for the
  `e3f2fd1a` set, with the same settings, workspace and worktree.
  - **Phases** (2026-12-13 10:12:10Z to 10:17:49Z): `nix`, `rust`, then the build steps one at a
    time, then `stage`.
  - **Images.** Then each image with `docker compose build <service>`, one at a time
    (10:17:51Z to 10:19:18Z).
- **Departures on x86_64,** as for the earlier sets:
  - the `host` phase and `build:rapidsnark` were not run;
  - `build:zebrad-module` built `zebrad_module.lgx` with the same bytes as before (sha256
    `08b6afdb92821117bba85ca733dcb50a978764d1a3605a1acd024055f8d74a46`) and stopped on its
    unpinned x86_64 pin; the package was used as built;
  - `build:escrow` took the guest ELF above.

The ids below were read with `docker image inspect` before the run (10:24:28Z):

| image | id | created (UTC) |
|---|---|---|
| `m4fix-maker-node:local` | `sha256:0f793e0b461d872c7b5f428936fcce280c035a87dcc8bdbfbdef108e4e5d7432` | 2026-12-13 10:18 |
| `m4fix-taker-node:local` | `sha256:06487396b43e588030bedb1e871c9f0752b3eb55261e0b29fa0c55a34a50717d` | 2026-12-13 10:18 |
| `m4fix-wallet-module:local` | `sha256:ceadd4a74d6dba66c60eff9e7b4e83a848f44116e97cde360f726b70562d8c80` | 2026-12-12 13:46 |
| `m4fix-zebra-module:local` | `sha256:069885f00e971e7dea394725306568533aa1ae1d7580ec804ab47013d1c2c2c8` | 2026-12-12 13:45 |
| `m4fix-network-module:local` | `sha256:38ed6d0af247f03de88b8d5c163817c84e99aa3ef9d7c575752d92b2b44f690a` | 2026-12-12 13:45 |
| `m4fix-basecamp-ui:local` | `sha256:24e1bc33eb4bf4ee85f1eedf9bab4c79f9250fcd63eae07e298854605e2237de` | 2026-12-12 13:44 |
| `m4fix-services:local` | `sha256:77f0746c70648703fdce73ad055565e43538c36a0741ad4d751c16d4dfafaea0` | 2026-12-12 13:43 |
| `m4fix-monerod:local` | `sha256:a343873d5b891aaf3aa1df9c9bb125a19a8f22438a2eea90b3425ac7891f5640` | 2026-11-27 16:06 |
| `m4fix-btc-miner:local` | `sha256:91d0d351ff5a9328ba186b03c447798cdfc2ad9ac3c7bbe10325e73b5105f960` | 2026-11-27 16:03 |
| `m4fix-bitcoin-core:local` | `sha256:67de21a87ed71c6e2b6a8e4d6b3ac645a55d2bc748d79f19ea3d1c0bc19415e4` | 2026-11-27 16:03 |

**Image ids and creation times.**

- **Only the Node images are new builds.** For every other image, `docker compose build` took
  every step from the host's build cache, so it keeps the creation time of the build that first
  made it.
- **Why the ids still changed.** This host uses Docker's containerd image store, where the id is
  the digest of the image index. It differs from the `e3f2fd1a` set's ids for every image. This
  set did not trace that further.

**Build source.**

- **Before the run.** `/usr/local/share/lez/build-source.txt` and `sidecar-source.txt` read
  `051a4d293bc419da6d4d66472cdc704f12a079dd` in the Maker and Taker of lanes 1, 2 and 3. The
  Node containers of the three lanes ran the two Node image ids above (`docker inspect`).
- **After the reruns** (16:02:51Z), `build-source.txt` read the same in the lane-1 Maker and
  Taker, and they ran the same image ids.

**Hooks.** The Maker, Taker and bridge executables carry their devnet test hooks
(`LEZ_TEST_HOOKS=1`).

**Escrow on chain.** The market bootstrap deployed the escrow on the run's LEZ chain.

- **The deployment.** Transaction
  `a0c5f2bebb96360cc688e4151ce020a3359e9ace7a9798922a894497f3d24d9b`, block 13. Its deployment
  record reads ImageID `c3aee02e…`, ELF sha256 `45edd4bb…` and genesis block hash `a5ad6b63…`.
- **The bytes on chain.** Before the run, the sequencer's `getTransaction` returned that
  transaction. Its program bytes, from offset 5, are the verifier's ELF byte for byte: sha256
  `45edd4bb…`, 489,020 bytes.

## The run

- **Host.** Linux 6.8.0, x86_64, 8 cores. Docker 29.1.3. The disk had 70 GB free at the start of
  the full run and 64 GB after the last rerun. Nothing else was built or run by this operator on
  the host during the runs.
- **Stack.**
  1. `up.sh --fresh-lez` made a new LEZ chain on the standing Bitcoin, Zcash and Monero regtest
     chains, `bootstrap-market.sh` deployed the escrow, and the two Nodes were recreated.
  2. Then `lanes.sh mint 3`, `up.sh --fresh-lez` with `LEZ_LANES=3` and `lanes.sh status 3`. The
     LEZ genesis is 2026-12-13 10:21:48Z, and the bootstrap kept the deployment above for it.
  3. Profile `fast`.
- **Lanes.** Lane 1 is the stack. Lanes 2 and 3 are one more Maker/Taker pair each, with their
  own Bitcoin Core, miner, Zebra module, `monerod` and wallet-rpcs, on the stack's one LEZ
  network.
- **Invocations.** All from the checkout's `deploy/`, with the workspace variables and
  `LEZ_MONERO=1`.
  - **Full:** `LEZ_LANES=3 bash scripts/regress.sh full` (`20261213T102430Z`), 10:24:30Z to
    15:09:00Z, exit 0. `LEZ_REGRESS_DURATIONS` named the `results.tsv` of
    `regression-0.4.0-2026-11-25-macos-arm64-zebra-module`; it only orders the tests.
  - **Reruns:** one `LEZ_LANES=1 bash scripts/regress.sh run node:xmr:xmr-punish:TakerSellsLez`
    each, on the same stack and chain, right after: `20261213T150900Z`, `20261213T152705Z` and
    `20261213T154459Z`. Each exited 0.
- **Not committed.**
  - The runners' console output: it holds host paths and repeats `regress.log`.
  - The per-test logs of the full run other than the `node:xmr:xmr-punish` try.
  - The reruns' copies of the stack's evidence directory.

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
