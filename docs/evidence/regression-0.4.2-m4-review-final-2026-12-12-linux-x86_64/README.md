# Full regression of `2f27bbc0` (final head of PR #216), 2026-12-12, Linux x86_64

This is the full devnet regression of the final head of `m4-review` (PR #216): the M4 review
fixes #211 to #215 on top of release 0.4.2 (`49332082`), with what came after the
[2026-12-07 set](../regression-0.4.2-m4-review-2026-12-07-linux-x86_64/): the Taker Node view
fixes `40b431bb` and `294d103b`, that set's evidence commit `6c239db9`, and then
`bb02fdfd..2f27bbc0`, which move dependencies (pin-project-lite 0.2.19, serde_json 1.0.157,
ark-crypto-primitives 0.5.1 and other yanked-crate moves in every lockfile; npm ws 8.23.1 and
dompurify 3.5.0), accept RUSTSEC-2026-0620 where curve25519-dalek 4.1.3 is pinned, add
`.gitleaksignore`, check the login path of `recover-monero` (xmr-reference-actor) and re-pin the
spel-zec guest. The provisional escrow guest builds byte-identical to before: ImageID
`c3aee02e…`.

Every test of `deploy/scripts/regress.sh full` (183: `regress.sh list full`) ran on the Docker
devnet, with the Monero regtest chain up (`LEZ_MONERO=1`) and the devnet test hooks built in
(`LEZ_TEST_HOOKS=1`). They ran three at a time on three lanes (`LEZ_LANES=3`), without desk
recordings. Every image, the Maker and the Taker Node included, was built from `2f27bbc0` for
this run. One operator ran both parties, Maker and Taker, on one host: Linux 6.8, x86_64, 8
cores, Docker 29.1.3, local linux/amd64 dev-profile images. No second operator and no second
host took part.

**Result:**

- **On `2f27bbc0`:** 182 of 183 passed, in one run of 292 minutes (2026-12-12 13:52:09Z to
  18:44:49Z). 181 passed on their first try. There were 0 frozen tries.
- **NOT-EXERCISED:** one try. `node:zec:zec-claim-collision:TakerSellsForeign` did not produce
  its nonce race on try 1 and passed on try 2, on the same chain, as the runner does for that
  test.
- **The failure:** `node:btc:kill-maker:TakerSellsForeign`, on its first and only try (below).
  It passed on its first try in every earlier evidence set that ran it, the 2026-12-07 set
  included. No code was changed for it; it is recorded as it ran.
- **The two ADR 0218 scenarios** (`node:xmr:xmr-refund-after-punish-time` and
  `node:xmr:xmr-maker-never-funds-late-refund`, both `TakerSellsLez`) passed on their first try,
  on the Taker Node built from this head.
- **Nothing was rerun** beyond what the runner does by itself. Every first try is kept.

| invocation | head | command | UTC | tests | result |
|---|---|---|---|---:|---|
| 1 (`run-2f27bbc0-full/`) | `2f27bbc0` | `regress.sh full` | 13:52:09Z to 18:44:49Z (292 min) | 183 | 182 passed, 1 failed |

| kind | tests | minutes (summed over lanes) |
|---|---:|---:|
| `node:btc` | 56 | 197.2 |
| `node:zec` | 59 | 162.2 |
| `node:xmr` | 24 | 316.6 |
| `ui:btc` | 17 | 40.4 |
| `ui:zec` | 22 | 58.5 |
| `ui:xmr` | 5 | 54.3 |
| all | 183 | 829.1 |

The minutes count every try, the NOT-EXERCISED one too. The median try took 109 s; the longest
was `node:xmr:xmr-unfunded-punish` (2,112 s). The run had 3 timing-profile switches: ZEC
`deterministic-local-devnet-v6` at 17:42:55Z, `refund` at 18:17:50Z, and back to `fast` for the
own-chain pair at 18:40:06Z. It made one new LEZ chain, for both `zec-balance-refusal` tests
(lanes 1 and 2 at once, 18:40:57Z).

`results.tsv` is the invocation's table (184 rows: 183 tests, one of them with two tries).

## The failure: `node:btc:kill-maker:TakerSellsForeign`

Lane 1, 15:52:38Z to 16:20:10Z, 1,652 s. The scenario kills the Maker Node with SIGKILL at seven
kill points (`taken`, `first lock sent`, `first lock final`, `both legs locked`, `claim sent`,
`both legs locked, refund times running`, `refund admitted`), one swap each, and starts it
again; each swap must then settle.

- Kill points `taken` (swap `7204faa11887`) and `first lock sent` (`e01484daf400`): both swaps
  completed; both Nodes and both chains agreed.
- Kill point `first lock final` (`56908a3db6f3`): the Maker was killed when the Taker's Bitcoin
  lock was confirmed (Taker `awaiting_second_lock`, Maker `taker_lock_confirmed`) and started
  again 10 s later. Its actor came back at `taker_lock_confirmed` and went on to prepare the LEZ
  escrow, but every preparation pass failed: `maker BTC lifecycle: escrow preparation pass
  failed: prepare witnessed LEZ escrow: remote LEZ bridge returned error category
  InvalidTransaction`, 45 times. The Maker never funded its LEZ leg and never reached its
  Bitcoin refund either (its refund scan stayed `Immature`). The scenario timed out after
  1,500 s waiting for the Taker to reach `claim_available`; the other four kill points did not
  run.

**Diagnosed after the run ([`DIAGNOSIS-kill-maker.md`](DIAGNOSIS-kill-maker.md)):** a crash
window in the Maker's escrow preparation, not a LEZ refusal and not the dependency moves. The
kill landed after the Maker's sidecar had durably reserved the escrow and before the Maker
recorded it; every later preparation went out under a new random request id, and the sidecar
gives a reservation back only to the identical request. Three reruns of this test and one of its
`TakerSellsLez` twin on this stack passed. Fixed in `c76da3d0`. The rest of this section is as
written after the run.

The Node logs the runner kept do not name the bridge's reason for `InvalidTransaction`. The code
between `6c239db9` and `2f27bbc0` changes no Maker, Node or bridge source, only dependency
versions (the lockfiles, and the `serde_json` pin in the Cargo.toml files) and
`xmr-reference-actor`'s `recover-monero`; the Maker Node and its sidecar here were built with
those versions. Whether the failure is intermittent, or follows from the dependency moves, this
run does not say. The per-test log is in `run-2f27bbc0-full/logs/`, and the Node logs are kept
outside git (`OUTSIDE-GIT.sha256`).

## Files

- `results.tsv`: the invocation's table (test, try, verdict, seconds, finished at, lane, LEZ
  chains made so far).
- `run-2f27bbc0-full/`: the invocation's output as the runner wrote it: `results.tsv`,
  `regress.log`, `chain.tsv`, `lanes/`, `e2e/` and `zec/`. The `e2e/` and `zec/` folders are the
  stack's evidence directory at the end of the invocation. `logs/` holds the per-test logs of
  the failed try and of the NOT-EXERCISED try; the other 182 per-test logs are not committed.
- `OUTSIDE-GIT.sha256`: the SHA-256 of the archives of the Node logs the runner kept for the two
  tries that did not pass, which are not committed.
- `PROVENANCE.md`: build source, images, the escrow check, the stack, privacy and times.
- `RESULTS.txt`: the count in short.
- `DIAGNOSIS-kill-maker.md`: the diagnosis of the failure, added after the run.
- `SHA256SUMS`: every file here but itself.

`results.tsv`, `chain.tsv` and `regress.log` are in UTC, and so are the per-test logs of
`node-e2e.py` (the host's clock is UTC).

## Not covered

- The checks before the push (`scripts/check-all.sh`, the workspace tests, the Node suites,
  `deploy/tests`, the CI scripts) are not part of this set; CI ran them on `2f27bbc0`. The
  provisional verifier ran on this host for `2f27bbc0` (PROVENANCE).
- The desk's Reset chain was not pressed by any test of this run.
- No run uses the `local` profile. No Monero test runs on the `refund` profile. The block
  explorers are not part of any test.
- Monero beyond an offline regtest chain. No public network.
- linux/amd64 only. Two operators on two hosts: one operator ran both parties on one host.
- The devnet images run development builds with the devnet test hooks. No release package was
  built or run from this commit.
