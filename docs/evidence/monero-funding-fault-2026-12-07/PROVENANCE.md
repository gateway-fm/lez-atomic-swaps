# Provenance: the Monero funding fault runs, 2026-12-07

One operator on one host: Linux 6.8, x86_64, 8 cores, Docker 29.1.3. Monero
v0.18.5.1 (`monero-linux-x64-v0.18.5.1.tar.bz2`, sha256 `22a7dda7…c9958`),
verified by the script against the retained signed hashes and signing key, in a
local image the script built and removed. Regtest only.

## Before the fix

2026-12-07 12:44Z to 12:48Z, `RUN_ID` `m4fix-212-parent3`. The tree was `09739088` (the
0.4.2 `main`) with the harness and the extracted funding loop of `592ee317` and
`ba6c1e43` applied and without the classification change of `37a46ff6`
(`crates/xmr-monero-adapter/src/wallet_effect.rs`): the funding loop
`send_maker_funding` is the loop of `fund_maker_monero` moved without a change
in behaviour, so this run shows the classification `main` had. That tree was
not committed as such; the four commits above are on top of `09739088`.

## After the fix

2026-12-07 17:54Z to 17:57Z, `RUN_ID` `m4fix-212-fixed2`, on the checkout
of `2a3127ea`, with no tracked file changed:

```sh
RUN_ID=m4fix-212-fixed2 MONERO_CACHE_DIR=<the verified archive cache> \
  ./scripts/run-monero-funding-fault-e2e.sh
```

Exit 0, "Monero funding fault E2E passed". An earlier after-fix attempt,
`m4fix-212-fixed1`, is not a result: its example binary was built while the
classification change was reverted in the same tree for the unit test's
fails-without-fix check, and its stderr shows the old retry. It was stopped
and is not committed.

## What is not committed

Each case's `monerod.log`, `maker-wallet.log` and wallet inputs and transfers
are left out: they hold local paths and are not needed to read the result.
The committed files were checked for local paths and key material; the only
key in them is the harness's fixed Regtest view scalar (README).
