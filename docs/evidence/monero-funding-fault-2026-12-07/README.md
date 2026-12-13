# The Maker's Monero funding with monerod's answer lost, 2026-12-07 (issue #212)

`scripts/run-monero-funding-fault-e2e.sh` on the official Monero v0.18.5.1
Regtest (`monero-release-provenance.json`: archive, signed hashes and binaries
verified), twice on one host (Linux 6.8, x86_64): once with the funding
classification that `main` had before the fix (`before-fix/`), once on
`2a3127ea` (`after-fix/`). One operator, no second host, no public network.

Each case runs on its own `monerod`, Maker `monero-wallet-rpc` and observer
wallet-rpc, with a fresh wallet and a fresh shared address. The Maker's
wallet-rpc reaches monerod through `tests/e2e/monero/daemon-fault-proxy.py`.
The funding tool's own loop (`send_maker_funding`, run by
`crates/xmr-reference-actor/examples/monero-funding-fault.rs`) pays the shared
address once; the pool is then mined and the observer, restored from the shared
view key, counts the confirmed payments to the address.

- `control`: every call passes.
- `close`, `http500`: monerod accepts the first `/sendrawtransaction` (the
  proxy sees the transaction in the pool) and its answer to the wallet-rpc is
  replaced by a closed connection or an HTTP 500.
- `two`: the Maker's wallet has more unlocked outputs than one payment needs;
  `one`: one unlocked output, for one payment and its fee only.

A case passes when at most one payment is confirmed, a `not_sent` outcome has
no payment, and a faulted case ends `in_doubt` with exactly one payment.

## Results

| case | before the fix: outcome, actor status, payments | after the fix (`2a3127ea`) |
|---|---|---|
| control-two | funded, `both_legs_locked`, 1 | funded, `both_legs_locked`, 1 |
| close-two | funded, `both_legs_locked`, **2** (sent again) | in doubt, `maker_funding_in_doubt`, 1 |
| http500-two | funded, `both_legs_locked`, **2** (sent again) | in doubt, `maker_funding_in_doubt`, 1 |
| control-one | funded, `both_legs_locked`, 1 | funded, `both_legs_locked`, 1 |
| close-one | not sent, **`expired`**, 1 confirmed | in doubt, `maker_funding_in_doubt`, 1 |
| http500-one | not sent, **`expired`**, 1 confirmed | in doubt, `maker_funding_in_doubt`, 1 |

Before the fix: 2 of 6 cases passed (the controls). After it: 6 of 6, each
on the first try. In every faulted case the wallet-rpc answered
`{"code":-38,"message":"no connection to daemon"}` and held no record of the
accepted transaction; before the fix that was read as "nothing was sent".

## Files

- `before-fix/`, `after-fix/`: `cases.jsonl` (one line per case, as the script
  printed it) and per case `funding.json` (the tool's outcome),
  `funding.stderr`, `proxy.jsonl` (every request the proxy forwarded and the
  fault it injected), `pool-after-funding.json` and `shared-transfers.json`
  (the observer's view of the shared address). The `shared_view_key` in
  `cases.jsonl` is the harness's fixed per-case Regtest scalar, which the
  observer needs; it guards nothing.
- `monero-release-provenance.json`: the release verification of the after-fix
  run; the before-fix run verified the same archive.
- `PROVENANCE.md`: the trees, the commands and what is not committed.
