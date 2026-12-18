# fix-213-maker-retry: devnet runs and the full regression of fb59caab, 2026-12-17/18, Linux x86_64

The devnet evidence of `fix-213-maker-retry`, the follow-up to #225 (#213):

- the Maker's backoff for a journal removed during an attempt (178c1969);
- the harness's role wallet reads (c96f5556);
- the #226 scenario `sdk-wiring-refund-after-claim` (a2cdc9e3, 7f2357ad);
- the Taker Node's own refund turned back on before each Monero scenario (fb59caab).

**Final result: the full regression of fb59caab passed 190 of 190**, every test on its first try. It ran in 311 minutes (2026-12-17 20:02:03Z to 2026-12-18 01:14:00Z), with 0 frozen tries and no NOT-EXERCISED try.

## Setup

- **Host.** One operator ran both parties on one host: Linux 6.8, x86_64, 8 cores, Docker 29.1.3.
- **Stack.** The r213 devnet stack: prefix `r213`, port offset 7000, three lanes (`LEZ_LANES=3`), the Monero regtest chain (`LEZ_MONERO=1`), the devnet test hooks (`LEZ_TEST_HOOKS=1`), profile `fast`, no desk recordings.
- **Images.** Local linux/amd64 dev-profile images, built from each run's head with `deploy/scripts/from-scratch.sh` steps on that host. Escrow ImageID `c3aee02ee5cdaae31daf74623fe73c84a10cfdeb132d7e2e1d93854ad8673743`.
- **The fb59caab run.**
  - The images were rebuilt from the staged payloads with `up.sh --fresh-lez --build`.
  - `/usr/local/share/lez/build-source.txt` read `fb59caab84d0a335ae6823f75be4bf13ebec3859` in the Maker and Taker Nodes before the run and in the lane-1 and lane-2 Nodes after it.
  - `run-fb59caab-full/images.txt` lists the image ids.
- **`lifecycle-wiring`.** The example that the `sdk-wiring-*` scenarios run was built from each run's head. Its path in the logs is replaced by a note.
- **Clean checkouts.** Every `regress.log` prints "(tree dirty: 0)".

## Runs

| folder | head | what | result |
|---|---|---|---|
| `run-178c1969-journal-loss-{1,2,3}/` | `178c1969` | `regress.sh run node:xmr:xmr-maker-journal-loss-refund:TakerSellsLez`, lane 1, a fresh LEZ chain each | 3 of 3 passed (891, 859, 879 s) |
| `run-178c1969-full-stopped/` | `178c1969` | `regress.sh full`, stopped after 4 results for the harness fix | 3 passed, `xmr-kill-maker` failed (below) |
| `run-c96f5556-kill-maker/` | `c96f5556` | `regress.sh run node:xmr:xmr-kill-maker:TakerSellsLez` | passed (1,228 s) |
| `run-c96f5556-full-stopped/` | `c96f5556` | `regress.sh full`, stopped after 23 results to take in main, the docs and #226 | 23 passed |
| `run-7f2357ad-refund-after-claim-{1,2}/` | `7f2357ad` | `regress.sh run node:xmr:sdk-wiring-refund-after-claim:TakerSellsLez`, lane 1, a fresh LEZ chain each | 2 of 2 passed (842, 837 s) |
| `run-7f2357ad-full/` | `7f2357ad` | `regress.sh full` | 184 of 190 (below) |
| `run-fb59caab-full/` | `fb59caab` | `regress.sh full` | **190 of 190** |

## The journal removed during an attempt (178c1969)

`xmr-maker-journal-loss-refund` now loses the Maker's journal through the Maker Node's hook `lose-xmr-journal-in-attempt`. The hook deletes the journal after an attempt bound it and before the attempt's child starts.

- **What the Maker Node logged in each of the three runs.** First "test hook lose-xmr-journal-in-attempt deleted the adaptor journal in this attempt (removed)", then "attempt backs off (actor_state_removed)".
- **The outcome.** The Maker reached `refunded` and swept its Monero back.
- **Where the lines are.** `maker-node-hook-lines-178c1969.txt` holds them. They were read from the Node containers, with timestamps for runs 2 and 3.
- **In the fb59caab full run** the scenario passed in 901 s. Its log shows the journal deleted inside an actor attempt.

## xmr-kill-maker in the stopped 178c1969 run, and c96f5556

- **The failure.** The swap had settled when the harness's `monero-lane.py balance --role maker` got "No wallet file" (-13). The Maker Node had closed the wallet on the wallet-rpc it shares with the harness, between the harness's open and its next call.
- **The fix, c96f5556.** A read of a role's own wallet is made again when the wallet was closed or switched meanwhile: at most 10 times, 2 s apart.
- **The log.** `run-178c1969-full-stopped/logs/` keeps the failing try's log and both Nodes' logs.

## #226 on the devnet: `sdk-wiring-refund-after-claim`

Both roles run through `XmrPairSdk` on `XmrNodeChainsV1`:

1. both legs are locked;
2. the Taker's `claim()` publishes tag 14;
3. the Maker stays idle past its claim deadline (take + 320 s) and R (take + 720 s);
4. the Taker's `refund()` from `ClaimAuthorized` sends tag 16 and reaches `Refunded`;
5. the Maker, driven again, goes from `BothLocked` to `RefundAuthorized` to `Refunded` and sweeps its Monero back.

| run | LEZ before (Maker / Taker) | LEZ change | Maker's sweep back |
|---|---|---|---|
| 7f2357ad, 1 | 2,000,000 / 2,000,000 | 0 / 0 | `b8e7aa92…`: 298,188,000,000 piconero + 1,812,000,000 fee = the 300,000,000,000 lot, height 1053 |
| 7f2357ad, 2 | 2,000,000 / 2,000,000 | 0 / 0 | `399ac512…`: 298,188,000,000 + 1,812,000,000 = the lot, height 1074 |
| fb59caab full, lane 1 | 2,500,000 / 1,400,000 | 0 / 0 | `6ad002e6…`: 298,189,200,000 + 1,810,800,000 = the lot, height 1052 |

- **What a LEZ change of 0 / 0 shows.** LEZ was final when the balances were read. The Taker's locked lot came back to it, and nothing went to the Maker.
- **The first two tries at fd803ee2 failed before any swap.** On lane 1 the `sdk-wiring-*` runs asked monerod on its default port, not the stack's offset port. 7f2357ad reads the ports from `scripts/lane.sh`.

## The 7f2357ad full run: 184 of 190

- **Five Monero failures** on lanes 1 and 2: `xmr-taker-cheats`, `xmr-maker-early-punish`, `xmr-refund-after-punish-time`, `xmr-maker-claim-without-authorization` and `xmr-maker-never-funds`. Each waited for a refund the Taker Node never sent by itself.
  - The c96f5556 run was stopped while `xmr-taker-clock-ahead` (lane 1) and `xmr-custody-credit-refund` (lane 2) held the Taker Node's own refund off.
  - The switch lives in the Node's state, which a new LEZ chain keeps. Each lane stayed off until a later owner-refund scenario turned it on.
  - fb59caab turns it on before each Monero scenario.
- **One harness RPC failure.** `node:zec:zec-taker-refund:TakerSellsForeign`: the harness's `maker_actor_monitor_v1` call failed with "curl: (7) Failed to connect to localhost port 80" after the refunds were queued. That test passed in the fb59caab run.

## The fb59caab full run, by kind

| kind | tests |
|---|---:|
| `node:btc` | 56 |
| `node:zec` | 59 |
| `node:xmr` | 31 |
| `ui:btc` | 17 |
| `ui:zec` | 22 |
| `ui:xmr` | 5 |
| all | 190 |

## Files

- **`run-fb59caab-full/`.** The full invocation's `results.tsv`, `regress.log`, `chain.tsv`, `lanes/` and the stack's evidence directory at its end (`e2e/`, `zec/`).
  - `logs/` holds the per-test logs of `xmr-maker-journal-loss-refund`, `sdk-wiring-refund-after-claim`, `xmr-kill-maker` and `xmr-taker-cheats`.
  - `images.txt` lists the image ids.
- **The other folders.** Each run's `results.tsv`, `regress.log` and `chain.tsv`, with the per-test logs named above.
- **`maker-node-hook-lines-178c1969.txt`.** The Maker Node's hook and backoff lines.
- **`SHA256SUMS`.** Every file here but itself.

All times are UTC.

## Privacy

The folder holds no key, seed, password, cookie, capability file, database or local path; it was searched before commit, and gitleaks ran over the full history.

The searches matched only public values:
- `public_spend_key` (a public key);
- `private_key_bytes_printed=false`, the example's no-secrets line;
- the names of `recover_claim_spend_key` and `recover_refund_spend_key`.
