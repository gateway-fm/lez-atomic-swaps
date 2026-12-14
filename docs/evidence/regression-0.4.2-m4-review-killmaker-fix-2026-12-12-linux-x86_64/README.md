# Full regression of `e3f2fd1a` (the kill-maker fix), 2026-12-12, Linux x86_64

This is the full devnet regression of `m4-review` at `e3f2fd1a`, after the fix for the failure
that the [2f27bbc0 run](../regression-0.4.2-m4-review-final-2026-12-12-linux-x86_64/) found:

- **The failure.** The `2f27bbc0` run failed `node:btc:kill-maker:TakerSellsForeign`. The cause
  was a crash window in the Maker's LEZ escrow preparation; it was not a LEZ refusal and not a
  dependency move.
  - **What was saved.** The Maker was killed after its per-swap sidecar had durably reserved
    the escrow, but before the Maker recorded the result.
  - **Why the swap wedged.** Every later preparation went out under a new random request id.
    The sidecar gives a reservation back only to the identical request, so it refused each one
    as `InvalidTransaction`.
  - **Diagnosis:** [`DIAGNOSIS-kill-maker.md`](../regression-0.4.2-m4-review-final-2026-12-12-linux-x86_64/DIAGNOSIS-kill-maker.md),
    added to that set by `e3f2fd1a`.
- **`c76da3d0`, the fix:**
  - **The request id is kept.** Escrow and claim preparations now take their request id from a
    file in the swap directory, written before the sidecar is first asked. The id is reused on
    every attempt and after a restart, so the sidecar answers with the result it already holds.
    The sidecar keeps its exact-request check.
  - **All four callers use it:** Maker escrow, Maker claim, Taker claim and Taker escrow.
  - **The spawn race is closed.** After a restart, the sidecar respawner and the first swap
    request could both spawn the sidecar; the second spawn then failed on the sidecar's state
    lease ("already owned"). They now spawn under a per-swap lock.
  - **A deterministic test** (`crates/btc-role-lifecycle/tests/prepare_after_restart.rs`)
    reproduces the window. It fails on `2f27bbc0` and passes with the fix.
- **`e3f2fd1a`, documentation only:** it adds the diagnosis to the `2f27bbc0` set.

**Setup:**

- **Tests.** Every test of `deploy/scripts/regress.sh full` ran (183: `regress.sh list full`).
- **Environment.** The Docker devnet, with the Monero regtest chain up (`LEZ_MONERO=1`) and the
  devnet test hooks built in (`LEZ_TEST_HOOKS=1`). Three at a time on three lanes
  (`LEZ_LANES=3`), without desk recordings.
- **Images.** Every image was built from `e3f2fd1a`, the Maker and Taker Node included.
- **Reruns.** Then five single-test invocations on lane 1: the kill-maker test three times, its
  `TakerSellsLez` twin once, and the one test that failed in the full run once.
- **Host.** One operator ran both parties, Maker and Taker, on one host: Linux 6.8, x86_64,
  8 cores, Docker 29.1.3, local linux/amd64 dev-profile images. No second operator and no second
  host took part.

**Result:**

- **Full run on `e3f2fd1a`:** 182 of 183 passed, every one on its first try, in one run of
  290 minutes (2026-12-12 22:51:47Z to 2026-12-13 03:41:47Z). There were 0 frozen tries and
  no NOT-EXERCISED try.
- **`node:btc:kill-maker:TakerSellsForeign` passed** on its first try in the full run (811 s),
  and in all three reruns (809, 799 and 784 s). Its twin `node:btc:kill-maker:TakerSellsLez`
  passed in the full run (1,186 s) and in its rerun (1,167 s).
- **The failure:** `node:xmr:xmr-punish:TakerSellsLez`, on its first and only try in the full
  run (below).
  - **History.** It passed on its first try in every earlier evidence set that ran it, the
    `2f27bbc0` set included.
  - **Rerun.** Its one rerun, a separate invocation, passed.
  - **Not fixed.** It is recorded as it ran; no code was changed for it.
- **The two ADR 0218 scenarios** (`node:xmr:xmr-refund-after-punish-time` and
  `node:xmr:xmr-maker-never-funds-late-refund`, both `TakerSellsLez`) passed on their first try.
- **Every first try is kept.** Nothing was rerun inside the full invocation. The five reruns
  are separate invocations, listed below, and do not change its count.

| invocation | head | command | UTC | tests | result |
|---|---|---|---|---:|---|
| 1 (`run-e3f2fd1a-full/`) | `e3f2fd1a` | `regress.sh full` | 12-12 22:51:47Z to 12-13 03:41:47Z (290 min) | 183 | 182 passed, 1 failed |
| 2 (`run-e3f2fd1a-rerun-1/`) | `e3f2fd1a` | `regress.sh run node:btc:kill-maker:TakerSellsForeign` | 03:41:47Z to 03:55:27Z | 1 | passed (809 s) |
| 3 (`run-e3f2fd1a-rerun-2/`) | `e3f2fd1a` | `regress.sh run node:btc:kill-maker:TakerSellsForeign` | 03:55:27Z to 04:08:55Z | 1 | passed (799 s) |
| 4 (`run-e3f2fd1a-rerun-3/`) | `e3f2fd1a` | `regress.sh run node:btc:kill-maker:TakerSellsForeign` | 04:08:56Z to 04:22:11Z | 1 | passed (784 s) |
| 5 (`run-e3f2fd1a-rerun-4/`) | `e3f2fd1a` | `regress.sh run node:btc:kill-maker:TakerSellsLez` | 04:22:11Z to 04:41:49Z | 1 | passed (1,167 s) |
| 6 (`run-e3f2fd1a-rerun-5/`) | `e3f2fd1a` | `regress.sh run node:xmr:xmr-punish:TakerSellsLez` | 04:41:59Z to 04:59:56Z | 1 | passed (1,067 s) |

The full run, by kind:

| kind | tests | minutes (summed over lanes) |
|---|---:|---:|
| `node:btc` | 56 | 181.7 |
| `node:zec` | 59 | 158.9 |
| `node:xmr` | 24 | 330.6 |
| `ui:btc` | 17 | 39.2 |
| `ui:zec` | 22 | 57.2 |
| `ui:xmr` | 5 | 53.5 |
| all | 183 | 821.2 |

**Timings and chain events of the full run:**

- **Try times.** The median try took 108 s; the longest was `node:xmr:xmr-kill-maker` (2,223 s).
- **Profile switches (3).**
  - 02:40:27Z: ZEC `deterministic-local-devnet-v6`;
  - 03:15:15Z: timing profile `refund`, ZEC `deterministic-local-devnet-v5`;
  - 03:37:18Z: back to `fast` for the own-chain pair.
- **New LEZ chain (1).** Made at 03:38:07Z, for both `zec-balance-refusal` tests (lanes 1 and 2
  at once).

`results.tsv` is the full invocation's table (183 rows, one try each).

## The kill-maker tests

The scenario kills the Maker Node with SIGKILL at seven kill points, one swap each, and starts
it again; each swap must then settle. The kill points are `taken`, `first lock sent`,
`first lock final`, `both legs locked`, `claim sent`, `both legs locked, refund times running`
and `refund admitted`. In the full run and in each rerun, all seven ran and every swap settled.
The `2f27bbc0` failure was at `first lock final`.

A pass does not show that a kill landed inside the crash window: the window is narrow, and the
`2f27bbc0` run hit it by chance. The deterministic test of `c76da3d0` is what exercises it. These
runs show that the change does not break the restart paths: seven kill points in each of four
runs of `TakerSellsForeign` and two of `TakerSellsLez`, 42 SIGKILLs and restarts of the Maker
Node in all. The other kill-maker scenarios passed on their
first try in the full run too:

- `node:btc:concurrent-kill-maker` (both directions);
- the ZEC `zec-kill-maker`, `zec-kill-maker-claim` and `zec-concurrent-kill-maker`;
- `node:xmr:xmr-kill-maker`.

## The failure: `node:xmr:xmr-punish:TakerSellsLez`

Lane 1, 00:06:58Z to 00:24:41Z, 1,064 s. The scenario:

1. **Fund and stop the Taker.** The Taker verifies the Maker's Monero, then its Node is stopped,
   so it neither claims nor refunds.
2. **Punish.** The Maker must punish (tag 17) after the punish time.
3. **Restart and read.** The Taker Node is started again as soon as the Maker is terminal, and
   the test reads the Taker's view.

**What settled:** the swap, as it should.

- **The Maker punished** at 00:24:22Z, and its LEZ owner's nonce moved 9 → 10.
- **LEZ moved the Taker's lot to the Maker:** `{'maker': 50000, 'taker': -50000}`.
- **Monero stayed put:** the Maker's Monero funding stayed at the shared address, and neither
  party received any.

**What failed:** the last check.

- **The read.** The test reads the Taker's view once, at 00:24:35Z. That was 13 s after the
  punishment, and about 6 s after the Taker Node had come back (its delivery module started at
  00:24:29Z).
- **The answer.** The view read `refund_available` (`xmr_refund_racing_punishment`), not
  `punished`.

**What the rerun showed:**

- **It passed.** In the rerun (`run-e3f2fd1a-rerun-5/`) the same read came 20 s after the
  punishment and gave `punished`.
- **Not in the fix.** The view belongs to the Taker Node's XMR supervisor (ADR 0218). The fix
  does not touch it: it changes the BTC LEZ preparation and the sidecar spawn.
- **Untested reading.** It looks like a race between the Taker supervisor's first pass after a
  restart and the test's one-shot read. This set does not test that further.

The per-test logs of the failed try and of the rerun are in `run-e3f2fd1a-full/logs/` and
`run-e3f2fd1a-rerun-5/logs/`. The Node logs of the failed try are kept outside git
(`OUTSIDE-GIT.sha256`).

## Files

- `results.tsv`: the full invocation's table (test, try, verdict, seconds, finished at, lane,
  LEZ chains made so far).
- `run-e3f2fd1a-full/`: the full invocation's output as the runner wrote it.
  - `results.tsv`, `regress.log`, `chain.tsv`, `lanes/`, `e2e/` and `zec/`.
  - The `e2e/` and `zec/` folders are the stack's evidence directory at the end of the
    invocation.
  - `logs/` holds the per-test logs of the failed try and of the two `node:btc:kill-maker`
    tries; the other 180 per-test logs are not committed.
- `run-e3f2fd1a-rerun-{1..5}/`: each rerun's `results.tsv`, `regress.log`, `chain.tsv` and
  per-test log. Their `e2e/` and `zec/` folders are not committed: they repeat the stack's
  evidence directory.
- `OUTSIDE-GIT.sha256`: the SHA-256 of the archive of the Node logs the runner kept for the
  failed try, which is not committed.
- `PROVENANCE.md`: build source, images, the escrow check, the stack, privacy and times.
- `RESULTS.txt`: the count in short.
- `SHA256SUMS`: every file here but itself.

`results.tsv`, `chain.tsv` and `regress.log` are in UTC, and so are the per-test logs of
`node-e2e.py` (the host's clock is UTC).

## Not covered

- **Checks run before the commit, not part of this set.** These ran on `c76da3d0` on this host,
  all passing:
  - `scripts/check-all.sh`;
  - `cargo test --workspace --all-targets`;
  - the Node suites (`pair-zec`, `pair-xmr`, all features);
  - the examples;
  - `deploy/tests`, `examples/owner-api`, and the CI-script and docs checks.

  `e3f2fd1a` adds only documentation.
- **The escrow verifier.** It was not run again: `e3f2fd1a` changes nothing under `compat/`.
  The guest ELF the `2f27bbc0` verifier built was used, and checked on chain (PROVENANCE).
- **The desk.** The desk's Reset chain was not pressed by any test of this run.
- **Profiles.** No run uses the `local` profile. No Monero test runs on the `refund` profile.
  The block explorers are not part of any test.
- **Networks.** Monero beyond an offline regtest chain. No public network.
- **Platform.** linux/amd64 only. Not two operators on two hosts: one operator ran both parties
  on one host.
- **Builds.** The devnet images run development builds with the devnet test hooks. No release
  package was built or run from this commit.
