# Full regression of the port to LEZ v0.4.1, 2026-12-02/03, Linux x86_64

This is the first full regression on LEZ v0.4.1 (branch `lez-0.4`, product version 0.5.0). Every
test of `deploy/scripts/regress.sh full` (200: `regress.sh list full`, the tier of
[regression-0.5.0-2026-11-27-linux-x86_64](../regression-0.5.0-2026-11-27-linux-x86_64/), which
ran on LEZ v0.2.4) ran on the Docker devnet with the Monero regtest chain up (`LEZ_MONERO=1`) and
the devnet test hooks built in (`LEZ_TEST_HOOKS=1`), three at a time on three lanes
(`LEZ_LANES=3`), without desk recordings. The three `ui:*:logos-happy` tests ran on the Logos
transport against the devnet's own Chat contact registry
([ADR 0230](../../architecture/0230-the-logos-transport-uses-a-devnet-contact-registry.md)).
One operator ran both parties, Maker and Taker, on one host: a virtual machine with 8 cores and
31 GB of memory (Ubuntu 24.04.5, kernel 6.8.0-151), Docker Engine 29.1.3, local linux/amd64
images. No second operator, no second host and no public network took part.

**Result.** Three runner invocations, each counted on the first try of each test:

- **Invocation 1, `regress.sh full` on `237022a8`:** 197 of 200 passed, each on its first try,
  in 303 min. One test failed on its first try, and two did not run:
  - `node:zec:zec-survivor:TakerSellsLez` **FAILED**: "the Maker completed but the Taker's
    claim 1958604ea06c is still unconfirmed". On LEZ v0.4.1 the Maker claimed the LEZ from the
    preimage in the Taker's Zcash claim while that claim was still in zebra's mempool, and
    completed 17 s after the Taker Node stopped. The scenario had not yet mined a block, so its
    check that the claim confirmed while the Taker was down read an unconfirmed claim. The Node
    did what the protocol says; the scenario's order was wrong. `regress.sh` does not retry a
    failure on a moving chain, so it was not retried. Fixed in `72b07f1f`: with the Taker still
    down, the scenario mines up to three blocks and fails only if they leave the claim out.
  - both `node:zec:zec-balance-refusal` tests **did not run**: the chain of their own (lanes 1
    and 2, one wallet unfunded on each) did not start. The port records the wallets its genesis
    left unfunded in `runtime.env`, and wrote two of them separated by a space; bash sources
    that file, and ran the second name as a command (`runtime.env: line 28: maker-basel-02:
    command not found`). Fixed in `a620302f`.
- **Invocation 2, `regress.sh full` on `a620302f`,** on images rebuilt from that commit:
  198 of 200 passed, 197 on their first try, in 301 min.
  - `node:zec:zec-claim-collision:TakerSellsForeign` was **NOT-EXERCISED** on tries 1 and 2:
    the race the scenario sets up went the other way (the second swap's LEZ lock lost the nonce
    and was re-planned, and both swaps completed). It passed on try 3. NOT-EXERCISED is not a
    failure: the scenario could not reach the case it tests.
  - both `node:zec:zec-balance-refusal` tests **did not run** again: their chain started, but
    `lanes.sh` refused lane 2 because `maker-basel-02`, the wallet that chain leaves unfunded on
    purpose, held no LEZ. Since the port a wallet left out of the genesis is created with
    nothing; `lanes.sh` read that as a chain made before the wallet existed. Fixed in
    `6b7c7a2d`.
- **Invocation 3, `regress.sh run` of the two `zec-balance-refusal` tests on `6b7c7a2d`,**
  through the same path `full` takes for them (one chain of their own, lanes 1 and 2): both
  passed on their first try, in 4 min.

`zec-survivor:TakerSellsLez` passed on its first try in invocation 2, with `72b07f1f`.

| invocation | head | command | UTC | tests | result |
|---|---|---|---|---:|---|
| 1 (`run-237022a8-full/`) | `237022a8` | `regress.sh full` | 2026-12-02 15:44:01Z to 20:47:25Z (303 min) | 200 | 197 passed, 1 failed, 2 not run |
| 2 (`run-a620302f-full/`) | `a620302f` | `regress.sh full` | 2026-12-02 21:00:12Z to 2026-12-03 02:01:24Z (301 min) | 200 | 198 passed (197 first try, 1 on try 3), 2 not run |
| 3 (`run-6b7c7a2d-balance-refusal/`) | `6b7c7a2d` | `regress.sh run node:zec:zec-balance-refusal:TakerSellsLez node:zec:zec-balance-refusal:TakerSellsForeign` | 2026-12-03 02:02:53Z to 02:07:41Z (4 min) | 2 | 2 passed |

On the code of `6b7c7a2d`, then, every test of the tier passed: 198 in invocation 2 (197 on the
first try and one race scenario on its third) and the remaining 2 in invocation 3, each on its
first try. `a620302f` and `6b7c7a2d` differ in `deploy/scripts/lanes.sh` and a test only
(`diff-a620302f-6b7c7a2d.txt`); no image input differs, and invocation 3 ran on the images of
invocation 2.

| kind | tests | minutes in invocation 2 (summed over lanes) |
|---|---:|---:|
| `node:btc` | 62 | 190.8 |
| `node:zec` | 70 | 220.1 (68 tests; the other 2: 3.7 in invocation 3) |
| `node:xmr` | 23 | 284.6 |
| `ui:btc` | 17 | 39.0 |
| `ui:zec` | 24 | 63.8 |
| `ui:xmr` | 4 | 40.2 |
| all | 200 | 838.5 in invocation 2 |

The median first try took 111.5 s in invocation 2. Each full invocation had three timing-profile
switches (`fast` with the ZEC profile `deterministic-local-devnet-v6`, `refund`, and back to
`fast` for the own-chain pair) and made one new LEZ chain, the one that failed.

`results.tsv` holds the three invocations' tables one after the other (400 rows: 198, 200, 2;
invocation 1 has no row for the two tests that did not run, invocation 2 one row per try).
Columns: test, try, verdict, seconds, end (UTC), lane, frozen.

## What the failures were and were not

Neither the failure nor the two tests that did not run in invocation 1 was a fault of the Nodes,
the desks or the escrow; all three were in the devnet harness, and two of them came from this
port:

- `zec-survivor` was a race in the scenario that LEZ v0.4.1's faster Maker exposed (the 0.5.0
  run on LEZ v0.2.4 passed it on its first try). Its unit tests
  (`ZecSurvivor` in `deploy/tests/test_node_e2e_harness.py`) fail without `72b07f1f`.
- The two `zec-balance-refusal` tests had passed in this port's preflight, run by name with
  one unfunded wallet. Only `full` runs them together, with two, and that path had not run
  since the port changed how a wallet is left unfunded. `test_two_deferred_wallets_leave_a_runtime_env_bash_can_source`
  (`deploy/tests/test_deferred_funding.py`) and `deploy/tests/test_lanes_funding.py` fail
  without `a620302f` and `6b7c7a2d`.

## Not shown here

- No public network: no LEZ testnet, Bitcoin testnet4, Zcash testnet or Monero stagenet. Every
  chain is a local regtest or devnet chain on one host.
- The Chat contact registry is the devnet's own store
  (`deploy/scripts/chat-registry.py`), not Logos's; the `logos-happy` passes do not show that
  Logos's registry accepts what the desks publish (ADR 0230).
- One operator on one host ran both roles.
- The images were built locally; none was pulled or published (`PROVENANCE.md`).

See `RESULTS.txt` for the short form and `PROVENANCE.md` for the source, the images and the
commands.
