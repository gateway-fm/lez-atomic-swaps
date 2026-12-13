# Full regression of `c0e7fe66` (M4 review fixes, #211 to #215), 2026-12-07/08, Linux x86_64

This is the full devnet regression of the M4 review fixes on `m4-review`, on top of release
0.4.2 (`49332082`). The code under test carries the escrow change of ADR 0218 (#211): the
Taker's LEZ refund (tag 16) is valid from `R` with no end, the Maker's punishment (tag 17)
from `P`, and whichever lands first ends the escrow. The escrow's ImageID is `c3aee02e…`. The
code also carries the Maker's Monero funding classification (#212) and the SDK changes of #213.
Two devnet scenarios are new with ADR 0218, `node:xmr:xmr-refund-after-punish-time` and
`node:xmr:xmr-maker-never-funds-late-refund`, so the tier has 183 tests.

Every test of `deploy/scripts/regress.sh full` (183: `regress.sh list full`) ran on the Docker
devnet, with the Monero regtest chain up (`LEZ_MONERO=1`) and the devnet test hooks built in
(`LEZ_TEST_HOOKS=1`). They ran three at a time on three lanes (`LEZ_LANES=3`), without desk
recordings. One operator ran both parties, Maker and Taker, on one host: Linux 6.8, x86_64, 8
cores, Docker 29.1.3, local linux/amd64 dev-profile images. No second operator and no second
host took part.

**Result:**

- **On `c0e7fe66`:** 181 of 183 passed, in one run of 286 minutes (2026-12-07 21:51:33Z to
  2026-12-08 02:37:38Z). 180 passed on their first try. There were 0 frozen tries and no
  timeout.
- **NOT-EXERCISED:** one try. `node:zec:zec-claim-collision:TakerSellsForeign` did not produce
  its nonce race on try 1 ("NO-COLLISION": A completed without a superseded claim) and passed on
  try 2, on the same chain, as the runner does for that test.
- **The 2 failures:** the two new ADR 0218 scenarios, each on its first try. The Taker Node sent
  its refund past `P`, but its swap view read `attention_required`
  (`xmr_refund_not_final_by_punish_time`), which the harness takes as a terminal state (below).
  `40b431bb` fixes the view.
- **On `40b431bb`:** the two scenarios and the D1 desk journey were run again, in a separate
  runner invocation labelled as such. `xmr-maker-never-funds-late-refund` and
  `ui:xmr:xmr-maker-never-funds` passed on their first try; `xmr-refund-after-punish-time`
  failed on its first try, on the view of a Taker Node back up past `P` before its first tick
  (below). `294d103b` fixes that view.
- **On `294d103b`:** `xmr-refund-after-punish-time` passed on its first try.
- **Nothing else was rerun.** Every first try is kept.

| invocation | head | command | UTC | tests | result |
|---|---|---|---|---:|---|
| 1 (`run-c0e7fe66-full/`) | `c0e7fe66` | `regress.sh full` | 12-07 21:51:33Z to 12-08 02:37:38Z (286 min) | 183 | 181 passed, 2 failed |
| 2 (`run-40b431bb-xmr/`) | `40b431bb` | `regress.sh run` with the two ADR 0218 scenarios and `ui:xmr:xmr-maker-never-funds` (recorded) | 02:39:55Z to 03:30:52Z (51 min) | 3 | 2 passed, 1 failed |
| 3 (`run-294d103b-xmr/`) | `294d103b` | `regress.sh run node:xmr:xmr-refund-after-punish-time:TakerSellsLez` | 03:34:38Z to 03:53:36Z (19 min) | 1 | 1 passed |

| kind | tests | minutes in invocation 1 (summed over lanes) |
|---|---:|---:|
| `node:btc` | 56 | 181.1 |
| `node:zec` | 59 | 161.3 |
| `node:xmr` | 24 | 319.1 |
| `ui:btc` | 17 | 39.2 |
| `ui:zec` | 22 | 57.2 |
| `ui:xmr` | 5 | 53.8 |
| all | 183 | 811.6 |

The minutes count every try, the NOT-EXERCISED one too. The median try took 104 s; the longest
was `node:xmr:xmr-unfunded-punish` (2,104 s). Invocation 1 had 3 timing-profile switches:
`zec-v6` at 01:36:13Z, `refund` at 02:11:05Z, and back to `fast` for the own-chain pair at
02:33:13Z. It made one new LEZ chain, for both `zec-balance-refusal` tests (lanes 1 and 2 at
once, 02:33:57Z).

`results.tsv` holds the three invocations' tables one after the other (188 rows: 184 for
invocation 1, whose 183 tests include one with two tries, then 3, then 1).

## The two ADR 0218 scenarios

Both ran on lane 3, one after the other, and failed in 1,088 s each.

- `node:xmr:xmr-refund-after-punish-time:TakerSellsLez` (21:52:00Z to 22:10:14Z): the Maker
  funds its Monero; the Taker Node is stopped once it has verified the Monero and stays down
  through `[R, P)`; the Maker's punishment is activated past `P` and held back by its sidecar's
  test hook (`punish-nonce-thefts`). The Maker activated its punishment past `P` and the sidecar
  held it back. Started again past `P`, the Taker Node sent its refund at once: the first poll,
  5 s after it was healthy, read `attention_required (actor refund_not_final, gen 8,
  xmr_refund_not_final_by_punish_time)`, and the scenario stopped there.
- `node:xmr:xmr-maker-never-funds-late-refund:TakerSellsLez` (22:10:59Z to 22:28:33Z): the Maker
  Node is stopped before its Monero funding; the Taker locks its LEZ and its Node is stopped
  until past `P`. Started again, the first poll, 1 s later, read the same state.

**Why.** The escrow and the Node's refund step follow ADR 0218: from `P` the Node still sends the
refund, and it still lands until a punishment does. The Taker Node's view, though, still kept
the old cutoff: a tag 16 sent and not final read `attention_required` from `P`. `node-e2e.py`
counts `attention_required` as terminal (`TERMINAL`), so both waits failed before the refund
could be final. `40b431bb` (`taker-node: a refund sent past P is in flight, not attention`)
makes such a refund read `refund_in_progress` (`refund_in_flight`) before and after `P`, with
the unit test `a_refund_not_final_past_p_is_still_in_flight`, which fails on `c0e7fe66`.

## Invocation 2: the two scenarios and the D1 journey on `40b431bb`

The stack's two Nodes were recreated on images tagged for the fix (PROVENANCE): the Taker Node
built from `40b431bb`, the Maker Node the `c0e7fe66` image (no Maker code differs). Same LEZ
chain, one lane, `LEZ_REGRESS_RECORD=1`.

- `node:xmr:xmr-refund-after-punish-time:TakerSellsLez` failed in 1,063 s (02:40:06Z to
  02:57:50Z). The Taker Node was started again past `P` with the Maker's punishment held back;
  the first poll, 1 s after it was healthy, read `attention_required (actor
  refund_after_punish_time, gen 7, xmr_refund_racing_punishment)`: the Node had not yet run the
  tick that sends its refund, and the view of a swap past `P` with no refund sent still asked
  for the owner. The scenario stopped there.
- `node:xmr:xmr-maker-never-funds-late-refund:TakerSellsLez` passed in 1,129 s: started again
  past `P`, the Taker Node read `refund_in_progress (actor refund_in_flight)` on the first poll
  and `refunded` 13 s later; the Maker ended `expired` and no Monero moved.
- `ui:xmr:xmr-maker-never-funds:TakerSellsLez` passed in 836 s, recorded on the desks. It is
  the D1 abandonment demo of issue #215
  ([demos-xmr-abandonment-2026-12-08-linux-x86_64](../demos-xmr-abandonment-2026-12-08-linux-x86_64/)).

**Why the first one failed.** ADR 0218 leaves the refund valid until the punishment lands, and
the Node sends it by itself; `294d103b` (`taker-node: past P with no refund sent the row is
refund_available`) makes that row read `refund_available` with the refund offered and the same
reason, and only a final punishment ends it, with the unit test
`past_p_with_no_refund_sent_the_row_is_refund_available_until_punished`, which fails on
`40b431bb`.

## Invocation 3: the scenario on `294d103b`

The Taker Node recreated on an image built from `294d103b`, the Maker Node as in invocation 2,
same chain. `node:xmr:xmr-refund-after-punish-time:TakerSellsLez` passed on its first try in
1,130 s (03:34:46Z to 03:53:36Z). The Maker activated its punishment past `P` and its sidecar
held it back; the Taker Node, started again past `P`, read `refund_in_progress (actor
refund_in_flight)` 1 s after it was healthy and `refunded` 16 s later; the hook was cleared, the
Maker's punishment gave way and the Maker swept its Monero back (`refunded`, 0.9981916 XMR
received); LEZ settled `{'maker': -3, 'taker': 3}` beyond the swap, the three units the hook took
from the Maker's owner while its punishment was held back. This is the first devnet run of a
refund past `P` under ImageID `c3aee02e…`, racing a held punishment, and of the Taker Node's own
refund past `P` on a swap the Maker never funded (invocation 2).

## Files

- `results.tsv`: the three invocations' tables (test, try, verdict, seconds, finished at;
  invocation 1 adds lane and LEZ chains made so far).
- `run-c0e7fe66-full/`: the invocation's output as the runner wrote it: `results.tsv`,
  `regress.log`, `chain.tsv`, `lanes/`, `e2e/` and `zec/`. The `e2e/` and `zec/` folders are the
  stack's evidence directory at the end of the invocation. `logs/` holds the per-test logs of
  the two failed tries and of the NOT-EXERCISED try; the other 187 per-test logs are not
  committed.
- `run-40b431bb-xmr/`, `run-294d103b-xmr/`: the runner's `results.tsv`, `regress.log` and
  `chain.tsv`, the per-test log of every try, and the scenarios' own `e2e/` exports of that
  invocation. The desk recording of invocation 2 is kept outside git (the demos folder lists its
  SHA-256).
- `OUTSIDE-GIT.sha256`: the SHA-256 of the archives of the Node logs the runner kept for the
  four tries that did not pass, which are not committed.
- `PROVENANCE.md`: build source, images, the stack, privacy and times.
- `RESULTS.txt`: the count in short.
- `SHA256SUMS`: every file here but itself.

`results.tsv`, `chain.tsv` and `regress.log` are in UTC, and so are the per-test logs of
`node-e2e.py` (the host's clock is UTC).

## Not covered

- The checks before the push (`scripts/check-all.sh`, the workspace tests, the Node suites,
  `deploy/tests`, the CI scripts, the provisional verifier) ran on this host for the commits of
  this branch, but they are not part of this set.
- The desk's Reset chain was not pressed by any test of this run.
- No run uses the `local` profile. No Monero test runs on the `refund` profile. The block
  explorers are not part of any test.
- Monero beyond an offline regtest chain. No public network.
- linux/amd64 only. Two operators on two hosts: one operator ran both parties on one host.
- The devnet images run development builds with the devnet test hooks. No release package was
  built or run from this commit.
