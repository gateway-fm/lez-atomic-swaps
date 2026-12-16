# Provenance: full regression on LEZ v0.4.1 with the re-pinned escrow guest, 2026-12-04, Linux x86_64

One operator ran both parties, Maker and Taker, on one host. Everything in this folder was
produced on that host by the Docker devnet of `deploy/`: the tests of `scripts/regress.sh full`
(200: `regress.sh list full`), the Node scenarios by `scripts/node-e2e.py` and the desk journeys
by `scripts/ui-e2e.sh`. They ran three at a time on three lanes, with the Monero regtest chain up
(`LEZ_MONERO=1`) and the devnet test hooks built in (`LEZ_TEST_HOOKS=1`), profile `fast`.

## Source

Branch `lez-0.4`, LEZ v0.4.1.

- **The invocation** ran on `3ea85b20604a7584c99225d907b715c26aba6cba` (`deps(npm): dompurify
  3.5.0 for GHSA-qm7q-q8h9-jg8q and GHSA-hrxw-jjj6-2g2j`). It is 7 commits after the earlier
  set's last commit, `01b5ef22`: `pin-project-lite` 0.2.19 in every lockfile (`905d096f`), the
  builder image's fixes and its digest pin (`f8bd0a02`, `abee37d6`, `65e58836`, `760bba9f`), the
  escrow guest re-pinned (`e03fde7f`) and `dompurify` 3.5.0 (`3ea85b20`).
- **After the tested commit** (`diff-3ea85b20-09ea57cb.txt`): `8db9187f` changes
  `deploy/scripts/up.sh` (the wallet-module image is rebuilt with the others; see the README)
  and adds a test; `772a1f2c` and `09ea57cb` change `docs/lez-compute-units.md` and
  `docs/requirements-traceability.md`. No image input and no other devnet script differs.
- The checkout was a git worktree with its submodules at their pinned commits, clean for the
  image builds and the invocation: `regress.log` prints "(tree dirty: 0)".

## Images

All images are local linux/amd64 images built on this host from the checkout by
`scripts/from-scratch.sh --workspace <workspace>` (every phase). None was pulled from a registry
and none was published. The builder image is the local one (`LEZ_BUILDER_IMAGE=local`,
`lez04-builder:local`, built 2026-12-01 from `deploy/builder`; it passes `from-scratch.sh`'s
toolchain-pin check: r0vm and cargo-risczero 3.1.0, the RISC Zero guest Rust 1.94.1, Rust 1.96.0
and 1.98.1). The published builder image of `deploy/builder/image.lock` was not used. The
escrow guest is not built by the builder's toolchain but in RISC Zero's digest-pinned
`risc0-guest-builder` image, and its digest is checked.

- **Environment.** `LEZ_MONERO=1 LEZ_TEST_HOOKS=1 LEZ_TIMING_PROFILE=fast LEZ_LANES=3`,
  `LEZ_WORKSPACE`, `LEZ_PROVISION`, `LEZ_MARKET_ROOT` and `LEZ_WALLET_IDENTITIES` naming the
  workspace, and the stack's own names: `LEZ_IMAGE_PREFIX=lez04 LEZ_STACK_PREFIX=lez04
  LEZ_STACK_PORT_OFFSET=4000`, because the host holds other stacks. Images, containers, networks
  and volumes carry the prefix `lez04` instead of `lez`; every published port moves by 4000.
  `CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` kept the build's
  disk use down.
- **Build, attempt 1** (2026-12-04 14:13:05Z to 14:27:52Z, exit 1). Every phase in a workspace
  the devnet-from-nothing run of 2026-12-03 had made. `build:escrow` rebuilt the guest, the
  methods and the deployer (`scripts/verify-lez-escrow.sh`, build only): "LEZ escrow verified:
  guest program binary 483498f6…0042, ImageID d0cebc70…fcc8d". `stage` stamped the build source
  `3ea85b20`. The `stack` phase's `up.sh --build` then failed three times in the market
  bootstrap, which refused a deployment report naming `c9f70441…`: the deployer in
  `lez04-wallet-module:local` (built 2026-12-01 21:03Z) was the old one (README).
- **Build, attempt 2** (14:28Z to 14:55:31Z). `lez04-wallet-module:local` removed by name; every
  phase again. `bootstrap-market.sh` built the image from the `3ea85b20` checkout (14:34:23Z),
  the bootstrap deployed and verified `d0cebc70…fcc8d`. The `stack` phase then stopped at lane 3:
  the workspace, made by a one-lane run, had no lane-3 identities. `lanes.sh mint 3` minted them
  (the step the message names); `up.sh --fresh-lez` below funds them.
- **The ids**, read after the invocation:

  | image | id | created (UTC) |
  |---|---|---|
  | `lez04-maker-node:local` | `sha256:3362f4fe77d3a2ba643d6a45f9c49b96a0987f28dc438b001c4c6ddd490ef8db` | 2026-12-04 14:23 |
  | `lez04-taker-node:local` | `sha256:6e24bf2300129d794de8bccacb29e4dcfb274985a513edab9f9275c886e1f72a` | 2026-12-04 14:23 |
  | `lez04-wallet-module:local` | `sha256:d3e9495fd826492762b7320eda1ddcf6565b71abb65b9390b973ffe495eb1a11` | 2026-12-04 14:34 |
  | `lez04-zebra-module:local` | `sha256:a8e26e60ddb8211e829ed614186354d665a3b479bade20707bb971481824ba1f` | 2026-12-02 15:12 |
  | `lez04-basecamp-ui:local` | `sha256:b0e1632f54607e41575d6bc8ad32acb7402d5fc266c35531ce7cfaf11ab333c4` | 2026-12-02 15:12 |
  | `lez04-network-module:local` | `sha256:69b7be2bf7fead251fdfd98418dac6de38231fc7843759f1ca15c8ca5215b4f4` | 2026-12-03 04:44 |
  | `lez04-services:local` | `sha256:aa999f1d15e608a113f920cb9c731700a0eddd2b922eef7df78ff08b9aa1865d` | 2026-12-01 23:25 |
  | `lez04-explorer:local` | `sha256:4ec8e511024469157002bee0c1491b4838e5c12e623af134d911814e72a35cb8` | 2026-12-02 08:33 |
  | `lez04-btc-explorer:local` | `sha256:8114dfaf666960796beb8686e0c60e274b1c498e7ceaaf0ed227ebd48198cdfa` | 2026-11-27 16:11 |
  | `lez04-bitcoin-core:local` | `sha256:174e2b31dad50901544e59723bbc989e14ba0061a5875f530ff82084a3bfbc16` | 2026-11-27 16:03 |
  | `lez04-btc-miner:local` | `sha256:15f57b58ecec91f7ec4b832059c84b35acbbf18308e08f0f172baec93eb6afd7` | 2026-11-27 16:03 |
  | `lez04-monerod:local` | `sha256:5726f4846205161856c7692a89a2537dd30cbc41df9ee221c775281d9d9fcb0e` | 2026-11-27 16:06 |

  The images that kept an older creation time were rebuilt from cache; several have a new id
  with the old time, as in the earlier set. Not checked here: what in them differs.
  `lez04-services` is LEZ v0.4.1's own sequencer and indexer, built from the pinned upstream
  tag; this repository's lockfiles are not in it.
- **Build source.** After the invocation, `/usr/local/share/lez/build-source.txt` read
  `3ea85b20604a7584c99225d907b715c26aba6cba` in the four running Node containers (lanes 1 and
  2), which ran the two Node ids above.
- **Escrow.** Before the tests, the deployed program on the chain `up.sh --fresh-lez` made was
  checked: `bootstrap/verification.json` of the market root, written by `lez-escrow-deployer
  verify` against the chain, reads ImageID
  `d0cebc709adc3b78dde805913247cbdccc9e3b55022903e8b8ab965f100fcc8d`, immutable, and the runner
  stopped unless the market root named that image only. The deployment reports of all three
  chains of the invocation (`deployment.json` and the `.bak` files the bootstrap keeps when it
  retires a chain's record) name the same ImageID, immutable, four loader transactions each.

## The runs

- **Host.** A virtual machine with 8 cores (x86_64) and 31 GB of memory, Ubuntu 24.04.5 LTS,
  kernel 6.8.0-151-generic, Docker Engine 29.1.3 without emulation. The disk had 52 GB free at
  the start of the invocation and 50 GB at its end.
- **Stack.** Lane 1 is the stack; lanes 2 and 3 are one more Maker/Taker pair each, with their
  own Bitcoin Core, miner, Zebra module, `monerod` and wallet-rpcs, on the stack's one LEZ
  network (`regress.sh` brings them up with `lanes.sh up 3`). Each lane's Zebra is
  `zebrad_module` in a headless Basecamp, Regtest. For the `logos-happy` tests `ui-e2e.sh`
  started the lane's `chat-registry` service (compose profile `logos`) before it moved the two
  Basecamps to the Logos transport.
- **The invocation.** From the checkout's `deploy/`, with the environment above: `bash
  scripts/up.sh --fresh-lez` (2026-12-04 14:55:52Z to 14:58:23Z, exit 0), the escrow check, then
  `bash scripts/regress.sh full`, 14:58:24Z to 20:17:07Z, exit 0.
- **The freeze.** At 19:31:22Z the sequencer's log shows its last finalized range ending at
  14012 while it kept creating and publishing blocks; at 19:32:42Z, 60 s of flat finality later,
  the runner called the chain frozen and voided lane 1's test, and at 19:33:12Z made a new LEZ
  chain (`chain.tsv`, `logs/chain-1.log`). The sequencer's log of 19:20Z to 19:34Z is kept
  outside git (`OUTSIDE-GIT.sha256`).

## What is in this folder

- `README.md`, `RESULTS.txt`, this file, `results.tsv`, `diff-3ea85b20-09ea57cb.txt`,
  `OUTSIDE-GIT.sha256`, `SHA256SUMS`.
- `run-3ea85b20-full/`: the runner's results folder (`runtime/regress/20261204T145823Z`):
  `regress.log`, `results.tsv`, `chain.tsv`, `logs/` (one log per try, the chain and profile
  logs, the lanes' start and stop logs), `e2e/` (each Node scenario's JSON report), `zec/`
  (the ZEC swaps' evidence records) and `lanes/`.
- **Not committed.** The runner's console output holds host paths and repeats `regress.log`.
  No try failed or was not exercised, so the runner kept no Node log archive; the sequencer's
  log of the freeze is outside git, hashed in `OUTSIDE-GIT.sha256`.

## Privacy

Nothing here is private. The logs carry:

- step lines, swap and transaction ids, account ids, balances and LEZ heights;
- the stack's start-up lines, and the public SHA-256 hash-lock digests of swaps; the
  `presented_preimage` values in the claim probe's reports are the probe's wrong preimages
  (zero, and the digest itself), not a swap's secret.

No key, wallet seed, RPC password, Zebra cookie, capability file, database, `runtime/` or
`market/` content is included; names of key files appear, never their content. Local paths are
replaced by `<checkout>`, `<workspace>` and `<home>`. Paths under `/tmp/`, `/var/lib/lez/` and
`/run/lez/` in the logs are paths inside containers. The folder was scanned before commit with
gitleaks 8.30.1 (the repository's `.gitleaks.toml`) and searched for key, seed, password,
cookie, mnemonic and preimage patterns and for local paths.
