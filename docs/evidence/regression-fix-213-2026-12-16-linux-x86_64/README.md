# Full regression of `fix-213` at `0baa1806`, 2026-12-16, Linux x86_64

The full devnet regression of `fix-213` (#213: LEZ/XMR SDK lifecycle wiring and operator
recovery) at `0baa1806`.

**Result: 188 of 189 passed** in one `regress.sh full` invocation of 308 minutes
(2026-12-16 20:00:40Z to 2026-12-17 01:09:26Z), 0 frozen tries.

- **One failure:** `node:xmr:xmr-maker-journal-loss-refund:TakerSellsLez` (lane 2, 1,377 s).
  Its rerun on a fresh LEZ chain passed (890 s).
- **One runner retry:** `node:zec:zec-claim-collision:TakerSellsForeign` was NOT-EXERCISED on
  try 1 (no claim collision happened, 59 s) and passed on try 2 (71 s).

## The failure

- **What the scenario does.** It deletes the Maker's `xmr/adaptor.sqlite3` once both legs are
  locked, then waits for the Taker to refund on LEZ and for the Maker to sweep its Monero back
  without its journal.
- **What happened.** The Maker actor had just submitted `fund_monero`. The attempt in flight then
  failed with `status attempt fails (actor_deployment_invalid: maker actor deployment artifact is
  unsafe)` (`MakerActorProcessError::UnsafeArtifact`, from the actor state validation in
  `crates/swap-store/src/maker_actor_process.rs`).
- **What it caused.** After that one error the Maker's schedule went `failed` and was never
  retried. The Maker stayed at `taker_lock_confirmed (schedule failed)` and never swept its
  Monero back; the scenario timed out after 600 s. The Taker refunded by itself
  (`refunded`, tag 16 final).
- **The rerun.** `regress.sh run node:xmr:xmr-maker-journal-loss-refund:TakerSellsLez` on a fresh
  LEZ chain, lane 1 (2026-12-17 02:40:39Z to 02:55:38Z): passed in 890 s.
- **The cause.** A timing-dependent race between the journal deletion and an actor attempt in
  flight. The product fault is that one transient attempt error fails the schedule for good.
- **The fix** is on branch `fix-213-maker-retry`, stacked on this one: a transient attempt error
  backs off and retries instead of failing the schedule.

## Setup

- **Source.** `0baa1806` (`fix-213`), a clean checkout: each `regress.log` prints
  "(tree dirty: 0)".
- **Images.** Local linux/amd64 dev-profile images, all built on this host from `0baa1806`
  (2026-12-16 18:57Z to 19:57Z), with the devnet test hooks (`LEZ_TEST_HOOKS=1`). Escrow ImageID
  `c3aee02ee5cdaae31daf74623fe73c84a10cfdeb132d7e2e1d93854ad8673743`.
- **Environment.** The Docker devnet with the Monero regtest chain (`LEZ_MONERO=1`), profile
  `fast`, three lanes (`LEZ_LANES=3`), no desk recordings. The full run made 3 profile switches
  and 1 new LEZ chain (for the two `zec-balance-refusal` tests).
- **Host.** One operator ran both parties on one host: Linux 6.8, x86_64, 8 cores, Docker 29.1.3.

The full run, by kind:

| kind | tests |
|---|---:|
| `node:btc` | 56 |
| `node:zec` | 59 |
| `node:xmr` | 30 |
| `ui:btc` | 17 |
| `ui:zec` | 22 |
| `ui:xmr` | 5 |
| all | 189 |

## Files

- `run-0baa1806-full/`: the full invocation's `results.tsv` (190 rows: 189 tests, one retry),
  `regress.log`, `chain.tsv`, `lanes/`, and the stack's evidence directory at its end (`e2e/`,
  `zec/`).
  - `logs/`: the per-test logs of the failing try and of both `zec-claim-collision` tries, and
    the failing try's Maker and Taker Node logs and health. The other per-test logs and the
    container and desk logs are not committed.
- `run-0baa1806-rerun-1/`: the rerun's `results.tsv`, `regress.log`, `chain.tsv` and per-test log.
- `SHA256SUMS`: every file here but itself.

All times are UTC. The folder holds no key, seed, password, cookie, capability file, database or
local path: it was searched before commit. The `preimage` matches are `presented_preimage: null`
fields, digests, and the container path of a claim-preimage file (its name, not its content).
