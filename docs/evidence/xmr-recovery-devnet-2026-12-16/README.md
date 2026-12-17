# Journal loss, recovery from LEZ and sweeps in doubt on the devnet, 2026-12-16 (issue #213)

The four node-e2e scenarios #213 added, run through both Nodes on the Docker
devnet: lane 1 of a three-lane stack sharing one LEZ chain, Monero v0.18.5.1
Regtest, `fast` profile, test hooks built in (`LEZ_TEST_HOOKS=1`), on one host
(Linux 6.8, x86_64). Each run: `reset-swaps.sh --abandon-open`, then
`node-e2e.py --pair Monero --direction TakerSellsLez <scenario>`. The logs are
in `logs/`, named `<scenario>-<UTC start>.log`.

| Scenario | Stack | Result | Log |
| --- | --- | --- | --- |
| `xmr-journal-loss` | `e7ffbe91` | failed, 770 s | `logs/xmr-journal-loss-20261216T171819Z.log` |
| `xmr-maker-journal-loss-refund` | `e7ffbe91` | passed, 905 s | `logs/xmr-maker-journal-loss-refund-20261216T173114Z.log` |
| `xmr-sweep-in-doubt-before-send` | `e7ffbe91` | passed, 201 s | `logs/xmr-sweep-in-doubt-before-send-20261216T174625Z.log` |
| `xmr-sweep-in-doubt-after-send` | `e7ffbe91` | failed (harness), 147 s | `logs/xmr-sweep-in-doubt-after-send-20261216T174953Z.log` |
| `xmr-sweep-in-doubt-after-send` | `e7ffbe91`, harness `e04ff849` | passed, 205 s | `logs/xmr-sweep-in-doubt-after-send-20261216T175333Z.log` |
| `xmr-journal-loss` | `e2f3617f` | passed, 177 s | `logs/xmr-journal-loss-20261216T182504Z.log` |
| `xmr-sweep-in-doubt-before-send` | `e2f3617f`, harness `e04ff849` | passed, 175 s | `logs/xmr-sweep-in-doubt-before-send-20261216T182807Z.log` |

What each shows:

- `xmr-journal-loss`: the Maker's adaptor journal deleted once its funding is
  at depth, the Taker's once tag 14 is final. The Maker claims (tag 15) from
  Stage B and the published partial, the Taker sweeps; LEZ settles to the
  unit and the Taker receives one transfer, the lot less the fee; neither
  journal is made again. Then `recover-monero taker`, given only the role
  root's five files copied to a new directory and the Node's `btc-role.json`,
  starts its own sidecar, reads tags 14 and 15 from LEZ (blocks 2946 and
  2962), rebuilds the key, which opens the shared address, and finds the
  output spent by the Node's sweep.
- `xmr-maker-journal-loss-refund`: the Maker's journal deleted once its
  funding is at depth; the owner refunds from R. The Maker ingests tag 16
  against Stage B's refund pre-signature and sweeps its Monero back (one
  transfer, the lot less the fee; nothing to the Taker). `recover-monero
  maker` from the role root reads tag 16 (block 1149) and finds the output
  spent.
- `xmr-sweep-in-doubt-before-send`: the Taker Node stops once after its
  sweep's in-doubt flag is saved, before the sweep (test hook
  `crash-sweep-before-send`). Restarted, it restores the attempt's wallet
  file, finds the output unspent and sends again: 2 attempts, 1 sent again,
  one transfer received.
- `xmr-sweep-in-doubt-after-send`: the Taker Node stops once after the sweep
  is sent and before it is recorded (`crash-sweep-after-send`). Restarted,
  the row reads `attention_required` (`xmr_claim_sweep_in_doubt`, its
  `status_detail` naming the wallet file), the reconciliation finds the sweep
  by its key image and records it: 1 attempt, 0 sent again, completed about
  30 s later, one transfer received.

The two failures and what changed:

- `xmr-journal-loss` on `e7ffbe91`: the Maker claimed without its journal,
  but the Taker Node, without its journal, asked its own sidecar to discover
  tag 14 by terms to read the partial, and a Taker sidecar classified its own
  effects only by their exact bytes (`InvalidTransaction` every tick). The
  Taker never swept, and from R the row read `xmr_maker_did_not_claim`. Fixed
  in `878f8e45`: the Node records the partial with tag 14, and the sidecar
  lets the Taker discover its own tag 14 by terms (the escrow is authorised
  once, by the depositor; the guest admits only the committed partial). The
  stack was rebuilt at `e2f3617f`, which carries it; the deployed Taker Node
  and sidecar were checked to be the stripped build artifacts of that tree
  before the rerun.
- `xmr-sweep-in-doubt-after-send` on the first try: the Node did what it
  should (1 attempt, completed); the harness's wait took
  `attention_required` for an end. Fixed in the harness (`e04ff849`); the
  first `before-send` run passed on the old harness only because its
  reconciliation fell between two polls, and was run again on the new one.
