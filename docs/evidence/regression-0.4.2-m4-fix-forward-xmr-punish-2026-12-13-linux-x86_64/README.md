# Full regression of `051a4d29` (the xmr-punish harness fix), 2026-12-13, Linux x86_64

This is the full devnet regression of `m4-fix-forward` at `051a4d29`. That branch starts at
`28f14781`, whose tree was merged to `main` as #216, and fixes forward the one failure of the
[e3f2fd1a run](../regression-0.4.2-m4-review-killmaker-fix-2026-12-12-linux-x86_64/):

- **The failure.** The `e3f2fd1a` run failed `node:xmr:xmr-punish:TakerSellsLez` on its last
  check, with the swap punished on both chains.
  - **What the check did.** It read the Taker's view once, about 11 s after the Taker Node had
    come back.
  - **What it got.** `refund_available` (`xmr_refund_racing_punishment`), not `punished`.
- **The cause: test timing, not the product.** The Taker Node reads `punished` only once its own
  supervisor has found the Maker's tag 17 final (ADR 0218), a sweep or more after its start,
  behind the swap's sidecar it respawns.
  - **No harm in the gap.** Its refund step reads the escrow at the sequencer tip and holds
    back, so no refund is sent and no key share is handed out. Only the row lags.
  - **Diagnosis:** [`DIAGNOSIS-xmr-punish.md`](DIAGNOSIS-xmr-punish.md).
- **`051a4d29`, the fix (harness only):**
  - **A wait instead of one read.** `scenario_xmr_punish` waits up to 120 s for the Taker to read
    `punished` with no attention reason.
  - **Only the documented interim rows.** Until then it accepts only the two rows of a refund
    racing the punishment (`refund_available`/`xmr_refund_racing_punishment`,
    `refund_in_progress`/`refund_in_flight`); any other row fails at once.
  - **It measures.** It logs the Taker's time to `punished`.
  - **A test.** `XmrPunishTakerRead` in `deploy/tests/test_node_e2e_harness.py` drives the
    scenario with the chains stubbed. It fails on the harness of `28f14781` with the run's
    exact message ([`test-without-fix.txt`](test-without-fix.txt)) and passes with the fix.
  - **No product code changed.**

**Setup:**

- **Tests.** Every test of `deploy/scripts/regress.sh full` ran (183: `regress.sh list full`).
- **Environment.** The Docker devnet, with the Monero regtest chain up (`LEZ_MONERO=1`) and the
  devnet test hooks built in (`LEZ_TEST_HOOKS=1`). Three at a time on three lanes
  (`LEZ_LANES=3`), without desk recordings.
- **Images.** Every image was built from `051a4d29`, the Maker and Taker Node included.
- **Reruns.** Then three single-test invocations of `node:xmr:xmr-punish:TakerSellsLez` on
  lane 1.
- **Host.** One operator ran both parties, Maker and Taker, on one host: Linux 6.8, x86_64,
  8 cores, Docker 29.1.3, local linux/amd64 dev-profile images. No second operator and no second
  host took part.

**Result:**

- **Full run on `051a4d29`:** 183 of 183 passed, every one on its first try, in one run of
  284 minutes (2026-12-13 10:24:30Z to 15:09:00Z). There were 0 frozen tries and no
  NOT-EXERCISED try.
- **`node:xmr:xmr-punish:TakerSellsLez` passed** in the full run (1,079 s) and in all three
  reruns (1,076, 1,065 and 1,061 s).
- **The kill-maker tests passed:** `node:btc:kill-maker:TakerSellsForeign` (829 s) and
  `TakerSellsLez` (1,230 s).
- **The two ADR 0218 scenarios passed:** `node:xmr:xmr-refund-after-punish-time` and
  `node:xmr:xmr-maker-never-funds-late-refund`, both `TakerSellsLez`.
- **Every first try is kept.** Nothing was rerun inside the full invocation. The three reruns
  are separate invocations, listed below, and do not change its count.

| invocation | head | command | UTC | tests | result |
|---|---|---|---|---:|---|
| 1 (`run-051a4d29-full/`) | `051a4d29` | `regress.sh full` | 10:24:30Z to 15:09:00Z (284 min) | 183 | 183 passed |
| 2 (`run-051a4d29-rerun-1/`) | `051a4d29` | `regress.sh run node:xmr:xmr-punish:TakerSellsLez` | 15:09:00Z to 15:27:05Z | 1 | passed (1,076 s) |
| 3 (`run-051a4d29-rerun-2/`) | `051a4d29` | `regress.sh run node:xmr:xmr-punish:TakerSellsLez` | 15:27:05Z to 15:44:59Z | 1 | passed (1,065 s) |
| 4 (`run-051a4d29-rerun-3/`) | `051a4d29` | `regress.sh run node:xmr:xmr-punish:TakerSellsLez` | 15:44:59Z to 16:02:51Z | 1 | passed (1,061 s) |

The full run, by kind:

| kind | tests | minutes (summed over lanes) |
|---|---:|---:|
| `node:btc` | 56 | 181.9 |
| `node:zec` | 59 | 158.1 |
| `node:xmr` | 24 | 314.4 |
| `ui:btc` | 17 | 39.4 |
| `ui:zec` | 22 | 56.8 |
| `ui:xmr` | 5 | 53.1 |
| all | 183 | 803.6 |

**Timings and chain events of the full run:**

- **Try times.** The median try took 104 s; the longest was
  `node:xmr:xmr-unfunded-punish` (2,094 s).
- **Profile switches (3).**
  - 14:06:51Z: ZEC `deterministic-local-devnet-v6`;
  - 14:41:51Z: timing profile `refund`, ZEC `deterministic-local-devnet-v5`;
  - 15:03:58Z: back to `fast`.
- **New LEZ chain (1).** Made at 15:04:46Z, for both `zec-balance-refusal` tests.

`results.tsv` is the full invocation's table (183 rows, one try each).

## The xmr-punish tries

The fixed check logs how long the Taker took. In all four tries the Taker read `punished` 18 to
19 s after the Maker's punishment:

| try | Maker punished | first read | Taker read punished | after the punishment |
|---|---|---|---|---:|
| full run (lane 2) | 11:50:36 | 11:50:49, not yet | 11:50:55 | 19 s |
| rerun 1 | 15:26:46 | 15:27:00, not yet | 15:27:04 | 18 s |
| rerun 2 | 15:44:41 | 15:44:59 | 15:44:59 | 18 s |
| rerun 3 | 16:02:31 | 16:02:42, not yet | 16:02:50 | 19 s |

The first read is the moment the old one-shot read would have been taken. It came 11 to 18 s
after the punishment, so the old check would have failed three of these four tries. The UI
journey `ui:xmr:xmr-punish` already waited for the Taker desk to show `punished`, and passed.

## Files

- `results.tsv`: the full invocation's table (test, try, verdict, seconds, finished at, lane,
  LEZ chains made so far).
- `run-051a4d29-full/`: the full invocation's output as the runner wrote it.
  - `results.tsv`, `regress.log`, `chain.tsv`, `lanes/`, `e2e/` and `zec/`.
  - The `e2e/` and `zec/` folders are the stack's evidence directory at the end of the
    invocation.
  - `logs/` holds the per-test log of the `node:xmr:xmr-punish` try; the other 182 per-test logs
    are not committed.
- `run-051a4d29-rerun-{1..3}/`: each rerun's `results.tsv`, `regress.log`, `chain.tsv` and
  per-test log. Their `e2e/` and `zec/` folders are not committed: they repeat the stack's
  evidence directory.
- `DIAGNOSIS-xmr-punish.md`: the diagnosis of the `e3f2fd1a` failure, with these measurements.
- `test-without-fix.txt`: the new harness test run against the `node-e2e.py` of `28f14781`.
  Its scratch checkout's path is replaced by `<checkout of 28f14781>`.
- `PROVENANCE.md`: build source, images, the escrow check, the stack, privacy and times.
- `RESULTS.txt`: the count in short.
- `SHA256SUMS`: every file here but itself.

`results.tsv`, `chain.tsv` and `regress.log` are in UTC, and so are the per-test logs of
`node-e2e.py` (the host's clock is UTC).

## Not covered

- **Checks run before the commit, not part of this set.** These ran on this host with the
  change on top of `28f14781`, all passing:
  - `scripts/check-all.sh`;
  - `deploy/tests`: 325 tests. The first run had one failure in the untouched
    `test_role_node_launcher` macOS test, on its Bitcoin Core probe. That test passed three
    times alone, and the whole suite passed when rerun;
  - `examples/owner-api`, and the CI-script and docs checks.

  The Rust suites were not run again: no Rust changed since `c76da3d0`, where they all passed
  (the `e3f2fd1a` set).
- **The escrow verifier.** It was not run again: nothing under `compat/` changed. The guest ELF
  the `2f27bbc0` verifier built was used, and checked on chain (PROVENANCE).
- **The desk.** The desk's Reset chain was not pressed by any test of this run.
- **Profiles.** No run uses the `local` profile. No Monero test runs on the `refund` profile.
  The block explorers are not part of any test.
- **Networks.** Monero beyond an offline regtest chain. No public network.
- **Platform.** linux/amd64 only. Not two operators on two hosts: one operator ran both parties
  on one host.
- **Builds.** The devnet images run development builds with the devnet test hooks. No release
  package was built or run from this commit.
