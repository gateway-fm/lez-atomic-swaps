# Diagnosis: `node:xmr:xmr-punish:TakerSellsLez`, e3f2fd1a full run (2026-12-13)

**Verdict: test/harness timing, not a product bug.** The scenario reads the Taker's view once,
right after the Taker Node is back. By design (ADR 0218) that Node reads `punished` only once its
own supervisor has found the Maker's tag 17 final, which takes a sweep or more after a start.
Fixed in the harness (`deploy/scripts/node-e2e.py`) with a bounded, strict wait and a test.

## The failing assertion and its timing

Failed try: lane 1, run `20261212T225147Z`, swap `8967c8feefd5`. Per-test log:
`docs/evidence/regression-0.4.2-m4-review-killmaker-fix-2026-12-12-linux-x86_64/run-e3f2fd1a-full/logs/node-xmr-xmr-punish-TakerSellsLez-1.log`.

The assertion (`scenario_xmr_punish`, last check):

```python
view = taker_view(swap_id)
if (view["state"], view.get("attention_reason")) != ("punished", None):
    raise Failure("the Taker, back up past the punish time, reads ... not punished")
```

The timeline (UTC):

| time | event | source |
|---|---|---|
| 00:08:14 | Taker has verified the Monero; the Taker Node is stopped | test log |
| 00:24:09 | Maker actor `drive → activated`, next `punish_lez` | maker-container.log |
| 00:24:14 | Maker `recover → awaiting_observation` | maker-container.log |
| 00:24:21.9 | Maker `recover → punished` (tag 17 final on the Maker's side) | maker-container.log |
| 00:24:22 | test sees the Maker terminal; `node_start("taker")` | test log |
| 00:24:24 | Taker Node process started (pid 129) | taker-container.log |
| 00:24:29 | Taker delivery module up | taker-container.log |
| 00:24:28–35 | `wait_healthy`, LEZ balances, both Monero wallets checked | test log |
| **00:24:35** | **one read of the Taker view: `refund_available` (`xmr_refund_racing_punishment`)** | test log |

So the read came 13 s after the punishment and about 11 s after the Taker process started. The
assertion's `refund_available`/`xmr_refund_racing_punishment` is the row that
`xmr_taker_view` documents for "past P, funded, no refund sent, punishment not recorded yet".

## Why the Taker still read `refund_available`

`crates/taker-node/src/taker_service/xmr_supervisor.rs`:

- **What ends the row.** The row reads `punished` only when `progress.maker_punished` is set
  (`xmr_taker_view`, "Only this ends a swap punished, never the clock"). It is set by
  `look_for_punishment`, which scans LEZ for a *finalized* tag 17 (`find_punishment` →
  `lez.scan(... Punish ...)`).
- **When that runs.** `look_for_punishment` runs in `settle_step`, inside a supervisor sweep
  (`spawn_xmr_supervisor`: one `supervise_once`, then `observer_sweep_interval`, 3 s on the
  devnet `fast` profile).
- **What the sweep waits on first.**
  - **Refund first.** `sweep_refunds_first` runs every swap's refund step before any tick.
  - **The sidecar.** `LiveClaim`/`LiveRefund::connect` go through `SwapSidecar::ensure`. After a
    restart that respawns the swap's LEZ sidecar, which can take up to `READY_TIMEOUT` (30 s) to
    answer.
  - **The respawner.** The Node's keepalive thread (`xmr_dynamic.rs`,
    `spawn_sidecar_keepalive`) respawns the same sidecars at start, and since `c76da3d0` both
    spawn under the swap's spawn lock. Before `c76da3d0` the loser of that race failed on the
    state lease and its step was retried on the next sweep. Either way the first scan waits for
    one sidecar spawn.

So after a restart the Taker cannot read `punished` until about one sidecar spawn plus one
sweep plus one scan has passed. The test gave it 11 s from process start, and the Node had only
just joined delivery 6 s before the read.

**No product harm in the gap.** `refund_step` reads the escrow at the sequencer tip first: a
punished escrow reads `Claimed` there, so the Taker sends no tag 16 and hands out no key share.
The row is only stale, for the documented reason, until the scan records the punishment.

**Not determinable from the kept logs.** The Taker logs nothing per sweep, the swap's files went
with the swap resets, and the run's LEZ chain was replaced at 03:38. So the exact second the
Taker recorded the punishment is not known.

## Comparison with the passing tries

Gap between "the Maker punished" and the Taker read, from every committed log of this scenario:

| set | punished | read | gap | result |
|---|---|---|---:|---|
| regression-0.4.0-2026-11-24-macos-arm64 first-attempt | 21:56:54 | 21:58:37 | 103 s | passed |
| regression-0.4.0-2026-11-24-macos-arm64 run-1-full | 00:45:42 | 00:45:58 | 16 s | passed |
| regression-0.4.0-2026-11-25 zebra-module first-attempt | 22:07:48 | 22:08:14 | 26 s | passed |
| regression-0.4.0-2026-11-25 zebra-module run-23e54486 | 00:12:02 | 00:12:22 | 20 s | passed |
| bundle-xmr-0.4.1-2026-11-27 | 00:03:25 | 00:03:43 | 18 s | passed |
| macos-native-0.4.1 A | 21:48:04 | 21:48:18 | 14 s | passed |
| macos-native-0.4.1 B | 07:31:47 | 07:31:57 | 10 s | passed |
| **e3f2fd1a full** | 00:24:22 | 00:24:35 | **13 s** | **failed** |
| e3f2fd1a rerun-5 | 04:59:36 | 04:59:56 | 20 s | passed |

- **No sign of a regression.** The gap the test leaves is only the time of its own balance and
  Monero checks, 10 to 26 s in most tries. The tries that passed with a gap of 10 to 14 s simply
  had their Taker's first scan done in time; this one did not.
- **Logs not available for 12-07 and 2f27bbc0.** Those sets passed this test on its first try,
  but their per-test logs of passing tries were not committed, so their gaps are not known.
- **The ADR 0218 Taker-view changes did not cause it.**
  - `40b431bb` changed the row of a refund *sent* past P (to `refund_in_progress`).
  - `294d103b` changed the row of past P with *no* refund sent from `attention_required` to
    `refund_available`, with the same reason.
  - Neither changed when `punished` is reached. Before them, the same early read would have
    failed the same way, reading `attention_required (xmr_refund_racing_punishment)`.
  - So the race is older than both. They only renamed the interim row the test sees.
- **Not the kill-maker fix either.** `c76da3d0` can make the supervisor wait for the
  keepalive's sidecar spawn instead of failing and retrying a sweep later. That is the same
  order of delay, and the kept logs cannot tell the two apart. The fixed harness now logs the
  Taker's time to `punished`, so the next runs measure it.

## The fix (harness)

- **`xmr_wait_taker_punished(swap_id, timeout)`** replaces the one-shot read:
  - it polls `taker_view` every 3 s until `("punished", None)`;
  - meanwhile it accepts only the two documented rows of a refund racing the punishment:
    `refund_available`/`xmr_refund_racing_punishment` and `refund_in_progress`/`refund_in_flight`;
  - any other row (`attention_required`, `refunded`, punished with a reason, ...) fails at once,
    with the old message;
  - the bound is `XMR_TAKER_PUNISHED_SECONDS = 120` (one 30 s sidecar spawn plus sweeps, with
    margin);
  - it logs "the Taker read punished N s after its first read".
- **The assertion is unchanged.** It is still `punished` with no attention reason, and
  everything else in the scenario stays as it was.
- **Test:** `deploy/tests/test_node_e2e_harness.py`, class `XmrPunishTakerRead`. It drives
  `scenario_xmr_punish` with the chains stubbed. Four tests:
  - a Taker reading racing, racing, then punished passes;
  - a refund in flight before punished passes;
  - any other row fails at once;
  - a Taker that never finds the punishment fails on the 120 s bound.
- **Before and after.**
  - **Before** (`node-e2e.py` of `28f14781`): 2 errors with the run's exact message ("reads
    refund_available (xmr_refund_racing_punishment), not punished") and 1 failure (no bound).
    Kept in this set as `test-without-fix.txt`.
  - **After:** 4 passed.
- **Product code: none changed.**

## Reruns and measurements on the fixed head (`051a4d29`)

The 3 isolated reruns ran after the full run (the owner asked for the full run to start first),
on lane 1, with the fixed harness. It logs how long the Taker took to read `punished`:

| try | Maker punished | harness's first read | Taker read punished | punished after the punishment |
|---|---|---|---|---:|
| full run (lane 2) | 11:50:36 | 11:50:49 (not yet) | 11:50:55 | 19 s |
| rerun 1 | 15:26:46 | 15:27:00 (not yet) | 15:27:04 | 18 s |
| rerun 2 | 15:44:41 | 15:44:59 | 15:44:59 | 18 s |
| rerun 3 | 16:02:31 | 16:02:42 (not yet) | 16:02:50 | 19 s |

- **The race is confirmed.**
  - **When the Taker gets there.** In every try it read `punished` 18 to 19 s after the Maker's
    punishment. That is about 16 s after the test started its Node again.
  - **When the old harness read.** The old one-shot read would have come 11 to 18 s after the
    punishment, when the test's own balance and Monero checks were done.
  - **Result.** Three of these four tries would have failed under the old harness; all four
    pass with the wait.
- **Why earlier sets passed more often.** Their gaps were 10 to 26 s, and some ran on faster
  native macOS Takers. So the margin was always a few seconds; it was not a regression of the
  Taker.
- **Open question for the owner.** It is not settled whether `c76da3d0`'s spawn lock added a
  few seconds to the Taker's first scan after a restart (it waits for the keepalive's sidecar
  spawn instead of failing and retrying). Either way the row only lags. Nothing unsafe happens
  in the gap.
- **The UI journey (`ui:xmr:xmr-punish`)** already waits for the Taker desk to show `punished`
  (`ui-e2e.sh`, `INTERACTIVE_ACTION=wait`). It passed in the full run.
