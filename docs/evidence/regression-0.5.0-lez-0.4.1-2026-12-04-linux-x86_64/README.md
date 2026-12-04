# Full regression on LEZ v0.4.1 with the re-pinned escrow guest, 2026-12-04, Linux x86_64

This is the full regression of branch `lez-0.4` (product version 0.5.0) at `3ea85b20`, the
commit whose escrow guest is the one the deployment manifest pins now: ImageID
`d0cebc709adc3b78dde805913247cbdccc9e3b55022903e8b8ab965f100fcc8d`, program binary SHA-256
`483498f65bc0e2798d6ecf88c92697bb188d2690c45b953c3330646a36b50042`. `e03fde7f` re-pinned it
after `905d096f` moved `pin-project-lite` to 0.2.19 in every lockfile, the guest's included.
The earlier set, [regression-0.5.0-lez-0.4.1-2026-12-02-linux-x86_64](../regression-0.5.0-lez-0.4.1-2026-12-02-linux-x86_64/),
ran on the guest before it (`c9f70441…a27d`) and is left as it was.

Every test of `deploy/scripts/regress.sh full` (200: `regress.sh list full`) ran on the Docker
devnet with the Monero regtest chain up (`LEZ_MONERO=1`) and the devnet test hooks built in
(`LEZ_TEST_HOOKS=1`), three at a time on three lanes (`LEZ_LANES=3`), without desk recordings.
The three `ui:*:logos-happy` tests ran on the Logos transport against the devnet's own Chat
contact registry ([ADR 0230](../../architecture/0230-the-logos-transport-uses-a-devnet-contact-registry.md)).
One operator ran both parties, Maker and Taker, on one host: a virtual machine with 8 cores and
31 GB of memory (Ubuntu 24.04.5, kernel 6.8.0-151), Docker Engine 29.1.3, local linux/amd64
images. No second operator, no second host and no public network took part.

**Result: one invocation, `regress.sh full` on `3ea85b20`, 2026-12-04 14:58:24Z to 20:17:07Z
(318 min): 200 of 200 passed.** 199 passed on their first try. One test's first try was void:

- `node:zec:zec-custody-credit-refund:TakerSellsLez` try 1 was **FROZEN**: at 19:31:22Z the
  devnet's LEZ finality stopped at block 14012 while the sequencer kept producing blocks (the
  devnet's known "frozen chain", `deploy/README.md`). After 60 s of flat finality `regress.sh`
  declared the chain frozen and voided the test running on lane 1, which had started at
  19:21:39Z; it was stopped at 19:33:12Z (`results.tsv` gives a void try 0 s). It made a new
  LEZ chain and ran the test again: try 2 passed (583 s). A FROZEN try is not a failure: the
  test could not finish on that chain, and nothing in it was judged. Lanes 2 and 3 had no test
  running at that moment. The last test before it,
  `node:zec:zec-maker-early-claim:TakerSellsLez` on lane 2, passed at 19:32:14Z, 52 s into the
  flat finality and before the runner called the chain frozen; its own checks were met, and
  its verdict stands as the runner gave it.

No test failed, timed out or was NOT-EXERCISED. Before every test the deployed escrow was the
pinned guest: each of the three chains of the invocation (the one `up.sh --fresh-lez` made, the
one made after the freeze, and the `zec-balance-refusal` pair's own chain) had `d0cebc70…fcc8d`
deployed by the market bootstrap as an immutable program, which the bootstrap verifies against
the manifest before it writes the manifest the Nodes read (`PROVENANCE.md`).

| invocation | head | command | UTC | tests | result |
|---|---|---|---|---:|---|
| 1 (`run-3ea85b20-full/`) | `3ea85b20` | `regress.sh full` | 2026-12-04 14:58:24Z to 20:17:07Z (318 min) | 200 | 200 passed (199 first try, 1 on try 2 after a void FROZEN try) |

| kind | tests | minutes (summed over lanes) |
|---|---:|---:|
| `node:btc` | 62 | 188.6 |
| `node:zec` | 70 | 221.8 |
| `node:xmr` | 23 | 287.4 |
| `ui:btc` | 17 | 40.6 |
| `ui:zec` | 24 | 65.1 |
| `ui:xmr` | 4 | 40.7 |
| all | 200 | 844.1 |

The median first try took 114 s. The invocation had three timing-profile switches and made two
new LEZ chains: one after the freeze, and the `zec-balance-refusal` pair's own chain, which
leaves `taker-zurich-01` and `maker-basel-02` unfunded at genesis.

`results.tsv` is the invocation's table (201 rows: one per try). Columns: test, try, verdict,
seconds, end (UTC), lane, frozen.

## Before the invocation: the devnet would not come up on `3ea85b20`

The first build of the devnet on `3ea85b20` (`from-scratch.sh`, every phase, in a workspace a
devnet of 2026-12-03 had used) stopped in the market bootstrap three times: the deployment
report named image `c9f70441…`, the old guest, and the bootstrap refused it. The deployer the
bootstrap runs lives in the `lez-wallet-module` image, which `up.sh --build` did not rebuild
(it is outside compose's default profile) and `bootstrap-market.sh` built only when it was
missing. The host's image dated from 2026-12-01, so the newly built deployer never reached it.
The check did its job: nothing ran on the old guest.

- Fixed in `8db9187f`, after this run: `up.sh`'s image step builds that image under `--build`
  and when it is missing. `deploy/tests/test_up_images.py` runs the step with a fake `docker`;
  two of its three cases fail without the fix.
- For this run, on `3ea85b20` itself, the stale image (`lez04-wallet-module:local`) was removed
  by name, so `bootstrap-market.sh` built it from the `3ea85b20` checkout.
- The earlier set's "devnet from nothing" run (2026-12-03, `62bf3116`) used that same image of
  2026-12-01. Its deployer embedded the guest that was pinned then, `c9f70441…`, so that
  deployment was the right one; but the image was not built in that run.

## Not shown here

- No public network: no LEZ testnet, Bitcoin testnet4, Zcash testnet or Monero stagenet. Every
  chain is a local regtest or devnet chain on one host.
- The Chat contact registry is the devnet's own store (`deploy/scripts/chat-registry.py`), not
  Logos's (ADR 0230).
- One operator on one host ran both roles.
- The images were built locally; none was pulled or published. The builder image is the local
  one; the published builder of `deploy/builder/image.lock` (`760bba9f`) was not used
  (`PROVENANCE.md`).

See `RESULTS.txt` for the short form and `PROVENANCE.md` for the source, the images and the
commands.
