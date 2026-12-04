# Provenance: full regression of the port to LEZ v0.4.1, 2026-12-02/03, Linux x86_64

One operator ran both parties, Maker and Taker, on one host. Everything in this folder was
produced on that host by the Docker devnet of `deploy/`: the tests of `scripts/regress.sh full`
(200: `regress.sh list full`), the Node scenarios by `scripts/node-e2e.py` and the desk journeys
by `scripts/ui-e2e.sh`. They ran three at a time on three lanes, with the Monero regtest chain up
(`LEZ_MONERO=1`) and the devnet test hooks built in (`LEZ_TEST_HOOKS=1`), profile `fast`.

## Source

Branch `lez-0.4`, LEZ v0.4.1.

- **Invocation 1** ran on `237022a8517450147dceaf78a6d9057724d2e201` (`docs: the limits of the
  Logos transport and the manual refund on LEZ v0.4.1`).
- **Invocation 2** ran on `a620302f716a0771654e4ad09a21284aeb2a6da7` (`deploy: runtime.env
  records two deferred wallets so bash can source it`). `diff-237022a8-a620302f.txt` lists what
  differs: the scenario fix (`deploy/scripts/node-e2e.py`), `deploy/scripts/gen-config.sh`, the
  local runtime profile and two test files.
- **Invocation 3** ran on `6b7c7a2d50f2ab8a0f830a2bfe3c58415f2e960f` (`deploy: lanes.sh brings
  up a lane whose wallet the genesis deferred`). `diff-a620302f-6b7c7a2d.txt`:
  `deploy/scripts/lanes.sh` and one test file. No image input differs, so invocation 3 ran on the
  images of invocation 2.
- **After the tested commits:** `821118045e99c359496545fb4b869232a1bc0665` changes
  `apps/basecamp/flake.nix`'s checks and apps and four CI scripts
  (`diff-6b7c7a2d-82111804.txt`). Every desk package's derivation is the same before and after
  it (the same `.drv` paths), so it changes no image, and it changes no devnet script. Then
  this set, documents, and three commits that change no build step, devnet script or Rust
  source: `57344a42` (`.gitleaks.toml`), `17e1509c` (`package-lock.json`: `ws` 8.23.1, the
  diagram tooling) and `62bf3116` (hadolint ignore comments in `deploy/builder/Dockerfile` and
  `deploy/images/lez-wallet-module/Dockerfile`; comments are not build instructions).
- **The devnet from nothing on `62bf3116`.** After these invocations the stack was taken down
  with `--wipe` and `from-scratch.sh --workspace <new empty workspace> --swap` ran every phase on
  `62bf3116` (2026-12-03 04:10:18Z to 04:48:13Z, exit 0), ending with a BTC swap through the two
  desks that completed on both Nodes. On that devnet `regress.sh run` of
  `node:btc:happy:TakerSellsLez`, `node:zec:zec-happy` in both directions,
  `node:xmr:xmr-happy:TakerSellsLez` and `ui:btc:logos-happy:TakerSellsForeign` passed, each on
  its first try (04:48:38Z to 04:58:24Z). Those runs are not part of this set's counts; their
  logs are outside git.
- The checkout was a git worktree with its submodules at their pinned commits. It was clean for
  each image build and each invocation: every `regress.log` prints "(tree dirty: 0)".

## Images

All images are local linux/amd64 images built on this host from the checkout by
`scripts/from-scratch.sh --workspace <workspace> --only <phase>`. None was pulled from a
registry and none was published. The builder image is the local one (`LEZ_BUILDER_IMAGE=local`,
`lez04-builder:local`); the published builder image of `deploy/builder/image.lock` was not used.

- **Environment.** `LEZ_MONERO=1 LEZ_TEST_HOOKS=1 LEZ_TIMING_PROFILE=fast`, `LEZ_WORKSPACE`,
  `LEZ_PROVISION`, `LEZ_MARKET_ROOT` and `LEZ_WALLET_IDENTITIES` naming the workspace, and the
  stack's own names: `LEZ_IMAGE_PREFIX=lez04 LEZ_STACK_PREFIX=lez04
  LEZ_STACK_PORT_OFFSET=4000`, because the host holds other stacks. Images, containers, networks
  and volumes carry the prefix `lez04` instead of `lez`; every published port moves by 4000.
  `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` kept the build's
  disk use down.
- **For invocation 1,** from `237022a8`: the phases `rust`, `build:sidecar`, `nix`, `stage` and
  `stack` (2026-12-02 15:32:32Z to 15:40:39Z), then `build:escrow`, `build:role-node-modules`,
  `build:swap-node-module` and `build:identities` (15:41:03Z to 15:41:08Z), every phase exit 0.
  `rust`, `build:sidecar`, `nix` and the last four found their content stamps matching
  and rebuilt nothing; `stage` stamped the build source `237022a8` and rebuilt the images that
  carry it. The ids, read with `docker image inspect` before the invocation:

  | image | id | created (UTC) |
  |---|---|---|
  | `lez04-maker-node:local` | `sha256:a3c5e077d58711956b191b86baaf6e398de681a66b9208694eafbf78d8407018` | 2026-12-02 15:36 |
  | `lez04-taker-node:local` | `sha256:9e0b1041ef5a2d68d26ab9c48cf999cf03c7ac9741873f4a0e2eae6c2cf22145` | 2026-12-02 15:36 |
  | `lez04-zebra-module:local` | `sha256:09ed4fccba94ff43f5a84dbf1bc41ede9149eebdcb77fc48c3138d723a3d2860` | 2026-12-02 15:12 |
  | `lez04-basecamp-ui:local` | `sha256:c1b5c9df19dd42c643312d6b577b43d8809b11df3b2659da8a9dc03e588a1a37` | 2026-12-02 15:12 |
  | `lez04-network-module:local` | `sha256:e9c0d43fa5fdab31a16eea41c393c28a81aa8e1e667085f6e1087c680d6faa7a` | 2026-12-01 18:47 |
  | `lez04-wallet-module:local` | `sha256:147b36bf02d599f0f2933aaacdf7d9f6aa01b1fa015437f9682cb898e37355eb` | 2026-12-01 21:03 |
  | `lez04-services:local` | `sha256:94db71399e4853e84524abd02db9226327d456fae3aa422774d25520ecd7824f` | 2026-12-01 23:25 |
  | `lez04-explorer:local` | `sha256:4ec8e511024469157002bee0c1491b4838e5c12e623af134d911814e72a35cb8` | 2026-12-02 08:33 |
  | `lez04-btc-explorer:local` | `sha256:8114dfaf666960796beb8686e0c60e274b1c498e7ceaaf0ed227ebd48198cdfa` | 2026-11-27 16:11 |
  | `lez04-bitcoin-core:local` | `sha256:a54a4c8a11e6842ce9261fad4d127d41f2f0722f6aa76a0bac94e674db430c77` | 2026-11-27 16:03 |
  | `lez04-btc-miner:local` | `sha256:d9b1ed177728a5be93fd2df2d8300700b03e895c4d9df3a74eb43cd4792416b9` | 2026-11-27 16:03 |
  | `lez04-monerod:local` | `sha256:38a83afd7b4034033c623840beeafa5516e7ba71604e51baac25ee4f100ac428` | 2026-11-27 16:06 |

- **For invocations 2 and 3,** from `a620302f`: the phases `rust`, `build:sidecar`, `nix`,
  `stage` and `stack` (2026-12-02 20:48:59Z to 20:57:40Z), exit 0. `rust`, `build:sidecar` and
  `nix` rebuilt nothing; `stage` stamped the build source `a620302f`, so every image that carries
  the stamp got a new id. On 2026-12-03 at 02:29Z, `build:escrow`, `build:role-node-modules`,
  `build:swap-node-module` and `build:identities` run on `6b7c7a2d` each finished in about a
  second, their content stamps matching: their outputs were those the images were built with.
  The ids, read after invocation 2:

  | image | id | created (UTC) |
  |---|---|---|
  | `lez04-maker-node:local` | `sha256:979c76a1909bb58ea709c687c1d4a295adf567966bc578c36d57e1d040d34a1a` | 2026-12-02 20:53 |
  | `lez04-taker-node:local` | `sha256:040f9f4d6fe41007bc1564fe7ffda6f679b60b42bb31fb8c62a7080f92844ce8` | 2026-12-02 20:53 |
  | `lez04-zebra-module:local` | `sha256:a7c6989464b149ad3d218b55f4c1dda3551a5ad3cb63675f8de995c27dcebe7e` | 2026-12-02 15:12 |
  | `lez04-basecamp-ui:local` | `sha256:8321c858febf10ed3d243e7ef67b259edb29a4195d090d4504107007c6671287` | 2026-12-02 15:12 |
  | `lez04-network-module:local` | `sha256:16e13ff2da80fb838430ef59fbb421b4295aac2f6ff4dc64a416cc397382cbf5` | 2026-12-01 18:47 |
  | `lez04-wallet-module:local` | `sha256:147b36bf02d599f0f2933aaacdf7d9f6aa01b1fa015437f9682cb898e37355eb` | 2026-12-01 21:03 |
  | `lez04-services:local` | `sha256:425247b43607f590dcbdfed193a82642a0e34f8db668ce5fcb956f6cd2e28359` | 2026-12-01 23:25 |
  | `lez04-explorer:local` | `sha256:4ec8e511024469157002bee0c1491b4838e5c12e623af134d911814e72a35cb8` | 2026-12-02 08:33 |
  | `lez04-btc-explorer:local` | `sha256:8114dfaf666960796beb8686e0c60e274b1c498e7ceaaf0ed227ebd48198cdfa` | 2026-11-27 16:11 |
  | `lez04-bitcoin-core:local` | `sha256:cb3c6ed9348286c60e1fa054266adecde09fed9c8df202ae47b67a1e134553b9` | 2026-11-27 16:03 |
  | `lez04-btc-miner:local` | `sha256:a7a752811c2349492b05233c0c757c0b1af817d96ab9b3e10752aff98bfaf14d` | 2026-11-27 16:03 |
  | `lez04-monerod:local` | `sha256:a0349c078151d08e99639f0104dd8567cf54562c0d1b7b1e8b555a0faf0b6abc` | 2026-11-27 16:06 |

  Seven images kept their creation time and have a new id; `lez04-btc-explorer`,
  `lez04-explorer` and `lez04-wallet-module` kept both. Not checked here: what in those seven
  differs.
- **Build source.** After invocation 3, `/usr/local/share/lez/build-source.txt` read
  `a620302f716a0771654e4ad09a21284aeb2a6da7` in the four running Node containers (lanes 1 and
  2), which ran the two Node ids of the second table.
- **Hooks.** The scenarios that pass only with the test hooks built in passed in invocations 1
  and 2, among them `claim-send-fails` (`fail-claim-submissions`) and
  `zec-maker-claim-collision` (`claim-nonce-thefts`).
- **Escrow.** The escrow the market bootstrap deployed (`bootstrap/deployment.json` of the market
  root) has ImageID `c9f70441a02c4a568ad538f5092e3c3df29a54d8c70885e8dcba34dc11cda27d`, the one
  `lez/escrow/methods/guest/deployment-manifest.toml` pins, deployed as an immutable program.

## The runs

- **Host.** A virtual machine with 8 cores (x86_64) and 31 GB of memory, Ubuntu 24.04.5 LTS,
  kernel 6.8.0-151-generic, Docker Engine 29.1.3 without emulation. The disk had 48 GB free at
  the start of invocation 1 and 44 GB at the end of invocation 3.
- **Stack.** Lane 1 is the stack; lanes 2 and 3 are one more Maker/Taker pair each, with their
  own Bitcoin Core, miner, Zebra module, `monerod` and wallet-rpcs, on the stack's one LEZ
  network (`regress.sh` brings them up with `lanes.sh up 3`). Each lane's Zebra is
  `zebrad_module` in a headless Basecamp, Regtest. For the `logos-happy` tests `ui-e2e.sh`
  started the lane's `chat-registry` service (compose profile `logos`) before it moved the two
  Basecamps to the Logos transport.
- **Invocation 1.** From the checkout's `deploy/`, with the environment above: `LEZ_LANES=3 bash
  scripts/up.sh --fresh-lez` (2026-12-02 15:41:25Z to 15:44:01Z, exit 0), then `LEZ_LANES=3
  bash scripts/regress.sh full`, 15:44:01Z to 20:47:25Z, exit 1.
- **Between 1 and 2.** The checkout moved from `237022a8` to `a620302f`; the images were built
  (above); `LEZ_LANES=3 bash scripts/up.sh --fresh-lez` ran 20:57:41Z to 21:00:12Z, exit 0
  (LEZ genesis 20:58:57Z).
- **Invocation 2.** `LEZ_LANES=3 bash scripts/regress.sh full`, 2026-12-02 21:00:12Z to
  2026-12-03 02:01:24Z, exit 1.
- **Invocation 3.** The checkout moved to `6b7c7a2d`. `LEZ_LANES=3 bash scripts/regress.sh run
  node:zec:zec-balance-refusal:TakerSellsLez node:zec:zec-balance-refusal:TakerSellsForeign`,
  02:02:53Z to 02:07:41Z, exit 0. With both tests and two lanes or more, `regress.sh` runs them
  as `full` does: one chain of their own that leaves `taker-zurich-01` and `maker-basel-02`
  unfunded, lanes 1 and 2 at once.
- **Earlier runs, not counted.** This port's regression preflight (2026-12-02, about 08:30Z to
  15:30Z) ran every kind of scenario on earlier commits of `lez-0.4` and fixed what failed. Those
  runs are not in this set and are not counted: every count here is the first try of a test in
  one of the three invocations.
- **Not committed.** The runners' console output holds host paths and repeats `regress.log`. The
  Node logs the runner kept for the tries that failed or were not exercised (one in invocation
  1, two in invocation 2) are kept outside git (`OUTSIDE-GIT.sha256`); each test log in
  `logs/` carries the lines the reading of its result rests on.

## Privacy

Nothing here is private. The logs carry:

- step lines, swap and transaction ids, account ids, balances and LEZ heights;
- the stack's start-up lines, and the public SHA-256 hash-lock digests of swaps.

No key, wallet seed, RPC password, Zebra cookie, capability file, database, `runtime/` or
`market/` content is included; names of key files appear, never their content. Local paths are
replaced by `<checkout>`, `<workspace>` and `<home>`. Paths under `/tmp/`, `/var/lib/lez/` and
`/run/lez/` in the logs are paths inside containers. The folder was scanned before commit with
gitleaks 8.30.1 (the repository's `.gitleaks.toml`: no leaks found), and searched for key,
seed, password, cookie, mnemonic and preimage patterns and for local paths.
