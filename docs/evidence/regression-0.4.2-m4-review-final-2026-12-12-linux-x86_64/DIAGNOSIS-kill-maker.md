# Diagnosis: `node:btc:kill-maker:TakerSellsForeign` on `2f27bbc0` (2026-12-12)

Failed try: full run `20261212T135209Z`, lane 1, 15:52:38Z to 16:20:10Z. Swap `56908a3db6f3`
(full id `d8b0bfa9…a057`), kill point `first lock final`, SIGKILL at 15:54:50Z.

Written after the run, from the Maker's archived swap directory, the sequencer log and four
reruns on the same stack; no code was changed for it. The fix is `c76da3d0`
(`btc-role-lifecycle: keep the LEZ prepare request id across a restart`); its own regression is
the set [`regression-0.4.2-m4-review-killmaker-fix-2026-12-12-linux-x86_64`](../regression-0.4.2-m4-review-killmaker-fix-2026-12-12-linux-x86_64/).
The files named below as `killmaker-archive/`, `seq-killmaker-window.log`, `killmaker-reruns/`
and `runtime/regress/<id>/` are kept on the run host, outside git: they hold a swap's journals
and sidecar state and are not committed.

## Summary

**This is a crash-window race in the Maker's escrow preparation.** It is not a LEZ refusal, and
the dependency moves did not cause it.

- **What the bridge had done before the kill:** in the second the Maker was killed, its per-swap
  bridge had finished `prepare_witnessed_escrow` and durably stored the reservation, with the
  signed init and funding transactions.
- **What was lost:** the bridge's request-ledger write and the Maker's own record of the result.
- **Why every retry was refused:** after the restart, each retry carried a fresh random
  `request_id`. The bridge's recovery accepts only a byte-identical request, so it refused every
  retry with `ActiveWitnessedEscrowPrepare`. The bridge reports that as error category
  `InvalidTransaction`.
- **What reached LEZ:** nothing was sent to LEZ after the restart. The sequencer saw no refusal.
  Nonce, fee, signature and zone are not involved.
- **When it fails:** whenever the kill lands in that window. The window is narrow and was there
  long before 0.4.2, which is why the scenario passed in every earlier set and in all 3 reruns.

## (1) Which transaction, and why `InvalidTransaction`

Sources: the Maker's reset archive `.reset-archive/20261212T162011Z/btc/swaps/d8b0bfa9…/`,
copied (without keys) to `killmaker-archive/` (outside git). The sequencer log for
15:54:40 to 16:20:30 is in `seq-killmaker-window.log`.

**The bridge's state directory (`sidecar-state/`) after the run:**

- **`witnessed-escrow-reservation.v1.json`**, mtime 15:54:50, the kill second. This is the durable
  reservation for the stored request, `request_id` `aa3e87c7087c1ceccace03db053eb2cc`. It holds
  the prepared init tx `6f60d503…` and funding tx `4155cb98…`, `refund_at_ms` 1797091304000 and
  amount 1000. So the escrow-preparation transactions were built and signed once, before the
  kill.
- **`.tmpyvqSL2`**, mtime 15:54:50. This is a request-ledger write that was never renamed. It
  holds sequence 2: entries `4cdcc8b7…` and `aa3e87c7…` (outcome `success`). The bridge was killed
  together with the Maker (the per-swap sidecar dies with the Node) after the reservation was
  written and before the atomic rename of the ledger.
- **`bridge-requests.v1.json`** (the final ledger) holds 45 `prepare_witnessed_escrow` entries.
  Each has a new random `request_id`. Compared with the stored request, the `request_id` is the
  ONLY field that differs. `aa3e87c7` is not in the ledger.
- **What is missing:** there is no `lez/prepared-escrow.json` and no `prepare-escrow-request.json`.
  The Maker never recorded the prepared result. A completed swap of the same run (`de701ced…`)
  has both files.

**`sidecar.log` after the restart:**

1. The bridge became ready.
2. A spawn attempt failed with `acquire exclusive bridge sidecar state-directory lease: sidecar
   state directory is already owned by another process`. This is a lease race between spawns
   during the restart. It is harmless: a second "ready" follows.
3. The log then shows `request_error … method lez_bridge.v1.prepare_witnessed_escrow …
   error_code invalid_transaction` 45 times, once for each of the Maker's preparation passes.

**The code path** (unchanged in `6c239db9..2f27bbc0`):

1. **A fresh `request_id` on every call.** `crates/btc-role-lifecycle/src/lez.rs:268-277`,
   `context()`, generates a new random `request_id` for every bridge call (commit `5194037c`,
   2026-09-07). A Maker that restarts without a recorded result therefore cannot repeat its
   earlier request.
2. **Recovery needs an identical request.** In
   `compat/lez-v0_2-sidecar/src/native_prepare.rs`, `prepare_witnessed_escrow` calls
   `recover_durable_witnessed_escrow`. That validates the stored result, then
   `if &stored_request != request { return Err(NativePrepareError::ActiveWitnessedEscrowPrepare) }`
   (commit `d4448aa2`, 2026-11-15). The comparison covers the whole request, `context.request_id`
   included.
3. **The error becomes Planner.** `compat/lez-v0_2-sidecar/src/bridge_runtime.rs:90-107`: every
   `NativePrepareError` except the durable-reservation Filesystem error maps to
   `BridgeRuntimeError::Planner`.
4. **Planner is reported as `InvalidTransaction`.** `compat/lez-v0_2-sidecar/src/bridge_server.rs`
   (~876): `Planner` and `InvalidObservation` are sent as `ErrorCode::InvalidTransaction`, "official
   v0.2 bridge validation failed". The Maker logs this as `remote LEZ bridge returned error
   category InvalidTransaction`.
5. **Nothing reached the ledger or LEZ.** The request ledger (`state.execute`, ~1395) is also keyed
   by `request_id`. A ledger entry that had been saved would not have helped either, because the
   restarted Maker never sends `aa3e87c7…` again. The refusal happens inside the bridge, before
   any LEZ submission.

**Answer to "nonce? stale state? signature/zone? fee?":** it is stale local state, and none of the
others.

- **The state:** the bridge has an active reservation for a request the Maker forgot. It refuses
  to prepare a second escrow while that reservation stands, and it will not hand that
  reservation to a request with a different id.
- **The other causes are ruled out:** no transaction was rebuilt or submitted after the restart,
  and the sequencer log for the window has no refusal of a Maker transaction. Its only errors are
  2 "wrong preimage" lines from other lanes' tests.
- **The effect:** the swap wedged at Maker `taker_lock_confirmed` / Taker `awaiting_second_lock`.
  The Maker's Bitcoin refund scan stayed `Immature` until the scenario's 1,500 s timeout. The
  stored init and funding transactions were never broadcast, so no LEZ funds are locked.

## (2) Comparison with the passing runs

- **The 2026-12-07 set (`c0e7fe66`) kept only the row.** The scenario PASSED on try 1 in 772 s
  and finished at 00:03:57Z. Its per-test log and Node logs were not kept (only failed and
  NOT-EXERCISED tries keep logs), so there is no sidecar state from it to compare.
- **The committed per-test logs show the same kill state.** The 2026-11-24, 2026-11-25
  first-attempt and 2026-11-25 full sets kill `first lock final` in the same visible state:
  Taker `awaiting_second_lock`, Maker `taker_lock_confirmed`, 3 to 4 s after the phase was
  reached. In those runs the Maker funded its LEZ leg 25 to 37 s after the restart.
- **The 3 reruns below are the same:** the Maker reached `completed` 49 to 51 s after the kill.
- **Conclusion:** the visible state at the kill is the same in passing and failing runs. What
  differs is where, inside the Maker's preparation pass, the SIGKILL landed:
  - before the reservation write: there is no reservation, so the retry prepares afresh and the
    test passes;
  - after the Maker recorded the result: the Maker resumes from its record and the test passes;
  - between the two, in a window of milliseconds: the swap wedges, as on 2026-12-12.

## (3) Reruns on the current stack (`2f27bbc0`, lane 1, one `regress.sh run` per try)

Each rerun was one `regress.sh run <test>` on lane 1 (`LEZ_LANES=1`), after the full run, on the
same stack and chain. Console logs and runner output (`results.tsv`, `logs/`) are outside git.

| # | test | run id | try | result | s | first lock final: kill → Maker completed |
|---|---|---|---|---|---:|---|
| 1 | `node:btc:kill-maker:TakerSellsForeign` | `20261212T195437Z` | 1 | PASSED | 785 | 19:56:54 → 19:57:43 |
| 2 | `node:btc:kill-maker:TakerSellsForeign` | `20261212T200750Z` | 1 | PASSED | 792 | 20:10:14 → 20:11:05 |
| 3 | `node:btc:kill-maker:TakerSellsForeign` | `20261212T202113Z` | 1 | PASSED | 793 | 20:23:26 → 20:24:17 |
| 4 | `node:btc:kill-maker:TakerSellsLez` | `20261212T203435Z` | 1 | PASSED | 1172 | 20:36:53 → 20:37:37 (Maker was `offered` at the kill) |

- **All 7 kill points ran each time.** The order is `taken`, `first lock sent`,
  `first lock final`, `both legs locked`, `claim sent`, `both legs locked, refund times running`,
  `refund admitted`. Every kill was SIGKILL, exit 137, not OOM.
- **The runs were clean.** There were 0 frozen tries and 0 new chains.
- **No sidecar error remained.** The swap directories left in the Maker after run 4 show 0
  `request_error` and 0 "already owned".
- **Not all rerun state was kept.** Runs 1 to 3's swap directories were removed by the runner's
  reset. Only the 2026-12-12 16:20 and 17:44 archives exist, and only the failed swap has errors.
- **Free disk:** 67 GB after the reruns.

## (4) `6c239db9..2f27bbc0` on this path

**Source:** no source on the path changed.

- `crates/btc-role-lifecycle`: only its `Cargo.toml` changed (the `serde_json` pin).
- These are byte-identical across the range:
  - the sidecar source (`compat/lez-v0_2-sidecar/src`);
  - the bridge protocol;
  - the Node modules and the deploy scripts the scenario uses.
- Both pieces of the race are older than 0.4.2, so the race was already latent at `c0e7fe66`:
  - the random `request_id`: `5194037c`, 2026-09-07;
  - the exact-request check: `d4448aa2`, 2026-11-15.

**Lockfiles:**

- **Main `Cargo.lock` (Maker Node and lifecycle):** `pin-project-lite` 0.2.17 → 0.2.19 and
  `serde_json` 1.0.150 → 1.0.157.
- **`compat/lez-v0_2-sidecar/Cargo.lock` (bridge):**
  - `ark-crypto-primitives` 0.5.0 → 0.5.1;
  - `ecdsa` 0.17.0 → 0.17.1;
  - `elliptic-curve` 0.14.1 → 0.14.3;
  - `pin-project-lite` 0.2.17 → 0.2.19;
  - `serde_json` 1.0.150 → 1.0.157.
- **npm (`ws` 8.23.1, `dompurify` 3.5.0):** only in the root `package-lock.json`, whose
  dependents are the docs tools (mermaid-cli, puppeteer, yauzl). They are not in any image on
  this path.

**Could they matter?** No.

- The request comparison is a typed `PartialEq`, and the archived requests differ in
  `request_id` value, not in how any JSON is written.
- `serde_json` 1.0.157 does not change what is compared.
- The `ark`, `ecdsa` and `elliptic-curve` moves would show up as signature or verification
  errors. Here no signature was produced after the restart.
- `pin-project-lite` is a macro crate with no runtime effect on this path.

## What it means

- **This is a real bug, made reachable by SIGKILL.** It is not a flake of the harness, and it
  is not a regression from the dependency moves. The test reached it by chance on 2026-12-12.
- **The fix (option 1) is `c76da3d0`:** the role keeps the escrow and claim preparation request
  id in its swap directory (`lez/prepare-escrow-request-id`, `lez/prepare-claim-request-id`),
  written before the sidecar is first asked and reused on every attempt and after a restart. The
  sidecar keeps its exact-request check.
- **The lease race is fixed too (`c76da3d0`).** After the restart the sidecar respawner and the
  escrow preparer both found the port silent and both spawned; the second spawn failed on the
  state lease ("already owned"). It was harmless here. `SwapSidecar::ensure` now probes and
  spawns under a per-swap lock.
- **The README of this set is corrected:** it said the scenario kills the Maker "at four kill
  points". There are seven; the failed try reached three.
