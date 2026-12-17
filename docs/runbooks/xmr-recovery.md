# Runbook: recovering a LEZ/XMR swap's Monero

This runbook is for an operator of a Maker or Taker Node. It covers what to do
when a Monero swap has lost the adaptor journal, has lost a wallet file, has a
sweep in doubt, or has lost all the Node's files for the swap. Every case has
its commands. The background is in the
[SDK guide](../sdk-lez-xmr.md#recovering-the-monero).

## How recovery works

The Monero sits in one output at the swap's shared address. The output opens
with the shared spend key, which is the sum of the two roles' Monero shares.
Each role holds its own share. The other role's share is revealed by a
signature on LEZ:

- The Taker learns the Maker's share from the Maker's claim (tag 15), with the
  claim partial that the Taker's tag 14 published.
- The Maker learns the Taker's share from the Taker's refund (tag 16).

Both signatures are public and final on LEZ. `xmr-reference-actor
recover-monero` rebuilds the key from the role's own files and those
signatures. It reads the signatures from the files the Node kept, or from LEZ
itself. It never reads the adaptor journal and never prints a private key.

The output can be spent only once, because its key image is spent with it.
Every sweep pays the role's own wallet: the Node's, a resent one and one made
by hand. Two sweeps of the output cannot both confirm. A sweep by hand
therefore never loses the Monero to a race with the Node.

## Paths

The paths are the same in the devnet containers (`lez-maker-node`,
`lez-taker-node`) and on a systemd host. `<role>` is `maker` or `taker`.

| What | Path |
| --- | --- |
| Node state | `/var/lib/lez/<role>` |
| Swaps root | `/var/lib/lez/<role>/btc/swaps` |
| One swap (`$S` below) | `/var/lib/lez/<role>/btc/swaps/<reservation id>` |
| Role root: share, view key, Stage A, Stage B | `$S/xmr/` |
| Node role configuration (LEZ endpoints, sidecar, signer) | `/var/lib/lez/<role>/btc/btc-role.json` |
| Monero role configuration (endpoints, role wallet name) | `/var/lib/lez/<role>/xmr-role.json` |
| monerod login, `user:password` | `/var/lib/lez/<role>/monero-rpc/monerod.login` |
| wallet-rpc login, `user:password` | `/var/lib/lez/<role>/monero-rpc/monero-wallet-rpc.login` |
| The role's wallet-rpc lock | `/var/lib/lez/<role>/btc/monero-rpc/wallet.lock` |
| The swap's LEZ sidecar record | `$S/sidecar.json` |
| Taker: swap facts, progress | `$S/xmr-swap.json`, `$S/xmr-taker-progress.json` |
| Maker: effect authority, workflow, evidence | `$S/xmr-effect/effect-authority.json`, `$S/xmr-effect/workflow.sqlite3`, `$S/xmr-effect/evidence/` |

monerod listens on `http://127.0.0.1:18081/` and the role's wallet-rpc on
`http://127.0.0.1:18083/`. Both addresses are loopback inside the Node's
container or host. The role wallet's name is in `xmr-role.json`
(`wallet_name`): it is the role's name, `maker` or `taker`, with no password.

Both role packages carry `xmr-reference-actor`. Run it where the Node runs,
as the Node's user: `docker exec -it lez-<role>-node xmr-reference-actor ...`
on the devnet. On a systemd host, run it from the package's `bin` directory.

To find a swap's directory from its swap id:

```sh
SWAP=<swap id>
# Taker
for d in /var/lib/lez/taker/btc/swaps/*/; do
  [ "$(jq -r .swap_id "$d/xmr-swap.json" 2>/dev/null)" = "$SWAP" ] && echo "$d"
done
# Maker
for d in /var/lib/lez/maker/btc/swaps/*/; do
  [ "$(jq -r .swap_id "$d/xmr-effect/effect-authority.json" 2>/dev/null)" = "$SWAP" ] && echo "$d"
done
```

## Files to keep

Back up the swap's role root `$S/xmr/` once `stage-b.wire` is in it. Stage B
arrives when the swap activates, before either side locks anything. After
that, the files recovery needs do not change.

| Role | Needed to recover the Monero | Also needed for the Node to go on driving the swap |
| --- | --- | --- |
| Taker | `xmr/manifest.json`, `xmr/xmr-share.key`, `xmr/monero-view.key`, `xmr/stage-a.wire`, `xmr/stage-b.wire` | `xmr/adaptor.sqlite3` until tag 14 is final; `xmr-swap.json`, `xmr-taker-progress.json`, `sidecar.json` and `sidecar-*` |
| Maker | `xmr/manifest.json`, `xmr/xmr-share.key`, `xmr/monero-view.key`, `xmr/stage-a.wire`, `xmr/stage-b.wire` | the rest of `xmr/` (role packets) and `xmr-effect/` (effect authority, workflow journal, evidence), `sidecar.json` and `sidecar-*` |

`xmr-share.key` and `monero-view.key` are secrets. Keep them as you keep the
role wallet's keys: owner-only, and encrypted at rest. The other files are
public or derived from public data. Stage A and Stage B are not on LEZ, and
only the two roles hold them, so a role that keeps no copy of them cannot
recover.

The Maker's adaptor journal is not needed once the swap is activated. The
Taker's journal holds its claim partial only until tag 14 publishes it.

## The tool in short

`recover-monero <role> --private-root <role root>` has three modes:

1. `--mode key` (the default): rebuild the key and check that it opens the
   shared address. It uses no RPC. In the report, `key_opens_shared_address`
   must be `true`.
2. `--mode status`: also reconcile the shared output on the chain by its key
   image. Nothing is sent. Give `--wallet-name` the name of the wallet file to
   restore, or to reopen if it exists. `monero.state` is one of:
   - `spent`: a sweep is in a block. The report gives its transaction and
     amount. Nothing more to do.
   - `spend_pending`: a sweep is in the pool. Wait, then run `status` again.
   - `unspent`: nothing is pending.
   - `output_not_found`: the wallet sees no confirmed output of the swap's
     amount. Check that monerod is synchronized and that the restore height
     (`--restore-height`; default: Stage A's) is below the funding.
3. `--mode sweep`: reconcile again, then send only if the output is unspent
   with nothing in the pool. Use a new `--wallet-name` each time.

Where the LEZ signature comes from. Use the first source that applies:

- **The Node's files.** Taker: `--lez-signature "$(jq -r
  .maker_claim.signature $S/xmr-taker-progress.json)"
  --published-claim-partial "$(jq -r .published_claim_partial
  $S/xmr-taker-progress.json)"`. Maker: `--lez-signature-packet
  $S/xmr-effect/evidence/finalized-refund-signature.json`.
- **LEZ, through a sidecar the Node runs.** `--lez-sidecar-record
  <swaps root>/<any swap>/sidecar.json`. The sidecar must belong to the same
  role's Node and be running; any swap's sidecar of that Node will do.
- **LEZ, through a sidecar the tool starts.** `--lez-node-config
  /var/lib/lez/<role>/btc/btc-role.json`. The tool starts the Node's sidecar
  program with the Node's LEZ endpoints and signer, in a new directory under
  `--lez-work-dir` (default: the system's temporary directory). It stops the
  sidecar and removes the directory at the end. This needs only the Node's
  configuration and the role root.

With a LEZ source, the tool reads what the command line does not give. For the
Taker, that is the partial from tag 14 and the signature from tag 15. For the
Maker, it is the signature from tag 16. The tool scans finalized LEZ from
`--lez-scan-from` (default 1) to the finalized tip, `--lez-scan-window` blocks
(default 512) per request. The report's `lez.effects` names each tag's
transaction and block. If no such tag is final, the tool says how far it
searched. Give `--lez-scan-from` a height before the swap's lock to shorten a
scan on a long chain.

The RPC flags for `status` and `sweep`, the same for every case below
(`<role>` as above):

```sh
RPC="--monerod-url http://127.0.0.1:18081/ \
  --monerod-login-file /var/lib/lez/<role>/monero-rpc/monerod.login \
  --wallet-rpc-url http://127.0.0.1:18083/ \
  --wallet-rpc-login-file /var/lib/lez/<role>/monero-rpc/monero-wallet-rpc.login \
  --role-wallet <role> \
  --wallet-lock-file /var/lib/lez/<role>/btc/monero-rpc/wallet.lock"
```

The tool holds the wallet-rpc lock while it runs, so the Node does not switch
the wallet in the meantime. At the end it leaves the wallet-rpc on the role
wallet.

## Taker

### The adaptor journal is lost

- **Before tag 14 is final.** The journal held the Taker's withheld claim
  partial, so the claim cannot be authorised any more. The Node refunds from
  R by itself: tag 16 needs only the share and Stage B. Check that the swap
  reaches `refunded` with `lez-taker-cli swap monitor --swap-id <swap id>`. There
  is nothing to do by hand.
- **After tag 14 is final.** The Node goes on by itself. Its sweep takes the
  partial from `xmr-taker-progress.json`, or from tag 14 on LEZ, and records
  it. Check that the swap reaches `completed`.

### The sweep is in doubt

The swap reads `attention_required` with `xmr_claim_sweep_in_doubt`. The Node
reconciles the sweep itself. It restores or reopens the attempt's wallet file
`xmr-<swap id>-claim-<attempt>`, then checks the output's key image:

- Spent in a block: the Node records the sweep.
- In the pool: the Node waits.
- Unspent: the Node sends the sweep again from a fresh wallet file, at most
  five times.

`status_detail` says which case applies and names the wallet. Act by hand
only when `status_detail` says the Node no longer sends:

```sh
S=/var/lib/lez/taker/btc/swaps/<reservation id>
SWAP=$(jq -r .swap_id $S/xmr-swap.json)
SIG=$(jq -r .maker_claim.signature $S/xmr-taker-progress.json)
PARTIAL=$(jq -r .published_claim_partial $S/xmr-taker-progress.json)
ATTEMPT=$(jq -r .claim_sweep_attempts $S/xmr-taker-progress.json)
xmr-reference-actor recover-monero taker --private-root $S/xmr \
  --lez-signature $SIG --published-claim-partial $PARTIAL
xmr-reference-actor recover-monero taker --private-root $S/xmr \
  --lez-signature $SIG --published-claim-partial $PARTIAL \
  --mode status $RPC --wallet-name xmr-$SWAP-claim-$ATTEMPT
```

On `unspent`, sweep with a new wallet name:

```sh
xmr-reference-actor recover-monero taker --private-root $S/xmr \
  --lez-signature $SIG --published-claim-partial $PARTIAL \
  --mode sweep $RPC --wallet-name xmr-$SWAP-claim-manual-1
```

The Taker's wallet password defaults to the one the Node derives from the
share. A sweep that fails after sending is checked with `status` and the same
`--wallet-name` before anything else.

The Node goes on checking the key image. Once it is spent in a block, the Node
records the sweep, whoever sent it, and the swap reads `completed` once the
output is in the role wallet.

### A sweep wallet file is lost

A wallet file is lost when the wallet-rpc's wallet directory no longer has
`xmr-<swap id>-claim-<attempt>`. A crash after the in-doubt flag was saved and
before the file was made leaves the same state. The Node's reconciliation
restores the file from the rebuilt key. By hand, the `status` command above
does the same.

### The Node's files for the swap are gone

Restore the backup of `xmr/` into an owner-only directory, for example
`/var/lib/lez/taker/recover/<swap id>/xmr` (mode 0700, files 0600). Then read
the LEZ data from the chain:

```sh
R=/var/lib/lez/taker/recover/<swap id>/xmr
xmr-reference-actor recover-monero taker --private-root $R \
  --lez-node-config /var/lib/lez/taker/btc/btc-role.json
xmr-reference-actor recover-monero taker --private-root $R \
  --lez-node-config /var/lib/lez/taker/btc/btc-role.json \
  --mode status $RPC --wallet-name xmr-<swap id>-claim-manual-1
```

On `unspent`:

```sh
xmr-reference-actor recover-monero taker --private-root $R \
  --lez-node-config /var/lib/lez/taker/btc/btc-role.json \
  --mode sweep $RPC --wallet-name xmr-<swap id>-claim-manual-2
```

If the report has no tag 15, the Maker did not claim. The Taker's Monero is
then not the Taker's to sweep: the Taker refunds its LEZ with tag 16 from R.
That refund needs the Node's swap files. Without them it cannot be sent, so
keep the backup of `xmr/` together with the swap directory.

## Maker

### The adaptor journal is lost

After activation the Maker Node does not need the journal. Its actor loads
without `xmr/adaptor.sqlite3` once that file and every SQLite file beside it
are gone. It takes the refund pre-signature, its claim partial and both nonces
from Stage B:

- After the Taker's refund (tag 16), it ingests the refund signature and
  sweeps its Monero back.
- After the Taker's authorisation (tag 14), it completes and sends its claim
  (tag 15).

There is nothing to do by hand. Check the actor's phase with
`lez-maker-cli status --id <swap id>`.

A journal that is there but damaged is still refused. Remove it, together
with any `adaptor.sqlite3-wal`, `-shm` or `-journal` file beside it, and the
actor goes on without it.

### The refund sweep is in doubt

The refund sweep worker (`xmr-reference-monero-refund`) records each send in
`$S/xmr-effect/evidence/monero-refund-sweep-attempts.json` before it makes
it. Each attempt uses its own wallet file: `m7_refund_<h>` for the first
attempt and `m7_refund_<h>_<n>` from the second, where `<h>` is the first 24
hex digits of the SHA-256 of the swap's run id. When a run's answer is lost,
or the Node drives a run again after a crash, the next run reconciles the last
attempt by the output's key image:

- Spent in a block: the worker writes that spend as the sweep's evidence and
  sends nothing.
- In the pool: on Regtest the worker mines it and looks again. Elsewhere it
  leaves it to the next run.
- Unspent: the worker sends again from a fresh wallet file, at most five times
  across runs.

Past five sends again, the worker sends nothing and fails with a message that
points here. It still reconciles first on every later run, so a sweep made by
hand is recorded as the swap's sweep once it is in a block.

By hand:

```sh
S=/var/lib/lez/maker/btc/swaps/<reservation id>
RUN=$(jq -r .run_id $S/xmr-effect/effect-authority.json)
H=$(printf %s "$RUN" | sha256sum | cut -c1-24)
N=$(jq -r .attempts $S/xmr-effect/evidence/monero-refund-sweep-attempts.json)
WALLET=m7_refund_$H; [ "$N" -gt 1 ] && WALLET=${WALLET}_$N
PASS=$(jq -r .monero.shared_wallet_file_password_file $S/xmr-effect/effect-authority.json)
PACKET=$S/xmr-effect/evidence/finalized-refund-signature.json
xmr-reference-actor recover-monero maker --private-root $S/xmr \
  --lez-signature-packet $PACKET \
  --mode status $RPC --wallet-name $WALLET --wallet-password-file $PASS
```

On `unspent`, sweep with a new wallet name. A new wallet file can take any
password: write one to an owner-only file.

```sh
umask 077; od -An -N32 -tx1 /dev/urandom | tr -d " \n" > /var/lib/lez/maker/recover-wallet.password
xmr-reference-actor recover-monero maker --private-root $S/xmr \
  --lez-signature-packet $PACKET \
  --mode sweep $RPC --wallet-name m7_refund_${H}_manual_1 \
  --wallet-password-file /var/lib/lez/maker/recover-wallet.password
```

The refund sweep the worker records next closes the swap: the actor reads
`refunded` and `complete`.

### A sweep wallet file is lost

If the wallet-rpc's wallet directory no longer has the attempt's
`m7_refund_...` file, the worker's reconciliation restores it from the rebuilt
key. By hand, the `status` command above does the same.

### The Node's files for the swap are gone

Restore the backup of `xmr/` as for the Taker, into
`/var/lib/lez/maker/recover/<swap id>/xmr`, and read tag 16 from LEZ:

```sh
R=/var/lib/lez/maker/recover/<swap id>/xmr
xmr-reference-actor recover-monero maker --private-root $R \
  --lez-node-config /var/lib/lez/maker/btc/btc-role.json
xmr-reference-actor recover-monero maker --private-root $R \
  --lez-node-config /var/lib/lez/maker/btc/btc-role.json \
  --mode status $RPC --wallet-name m7_refund_manual_1 \
  --wallet-password-file /var/lib/lez/maker/recover-wallet.password
```

On `unspent`, run the same command with `--mode sweep` and
`--wallet-name m7_refund_manual_2`.

If the report has no tag 16, the Taker did not refund, and the Maker's Monero
is not the Maker's to sweep:

- If tag 14 is final, the Maker claims its LEZ with tag 15 from Stage B and
  the published partial. The Node does this by itself while it has the swap's
  `xmr-effect/` directory.
- From P with no refund, the Maker punishes with tag 17, which also needs
  `xmr-effect/`.

The same tool recovers a funding the Maker sent and the Node never recorded:
the Monero stays at the shared address and tag 16 is on LEZ.
