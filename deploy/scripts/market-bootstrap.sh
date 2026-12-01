#!/usr/bin/env bash
# One-time bootstrap of the long-standing settlement chains ("market").
#
# Runs in one throwaway tools container on the stack's network
# (scripts/bootstrap-market.sh). Checks that the genesis funded every wallet
# the stack settles with, deploys the escrow program to the standing LEZ chain
# with lez-escrow-deployer (paid by the escrow-deployer-01 account), verifies
# the deployed program, and writes market-bootstrap.env, the manifest the
# Nodes' entrypoints render into their role configuration. Idempotent: the
# deployer sends nothing for a payer whose deployment is complete, and every
# record is checked against the chain it talks to.
#
# Records (MARKET_ROOT):
#   bootstrap/deployment.json    the deployer's report (program, payer, the
#                                loader transactions of the run that deployed)
#                                with the chain it was made on: zone_id,
#                                channel_id, genesis_block_hash
#   bootstrap/verification.json  `lez-escrow-deployer verify` of the program
#   market-bootstrap.env         M3_POC_LEZ_ESCROW_PROGRAM_ID (the program
#                                account id, 64 hex: what the swaps name the
#                                program by), M3_POC_LEZ_ESCROW_PROGRAM_ACCOUNT_ID
#                                (the same in base58), M3_POC_LEZ_ESCROW_IMAGE_ID,
#                                M3_POC_LEZ_ZONE_ID, M3_POC_LEZ_CHANNEL_ID,
#                                M3_POC_LEZ_GENESIS_BLOCK_HASH
set -euo pipefail
export LC_ALL=C
umask 077

readonly MARKET_ROOT="${MARKET_ROOT:?MARKET_ROOT must select the market root (identities, bootstrap)}"
# lez-escrow-deployer accepts a sequencer on a literal loopback address only;
# the caller forwards these to the stack's services.
readonly SEQUENCER_URL="${SEQUENCER_URL:-http://127.0.0.1:3040}"
readonly INDEXER_URL="${INDEXER_URL:-http://127.0.0.1:8779}"
# The image id of the pinned escrow guest
# (lez/escrow/methods/guest/deployment-manifest.toml): a program is the escrow
# only if its header carries it and is immutable.
readonly ESCROW_IMAGE_ID="${ESCROW_IMAGE_ID:?ESCROW_IMAGE_ID must name the pinned escrow guest}"
readonly DEPLOYER="${DEPLOYER:-/usr/local/bin/lez-escrow-deployer}"
readonly DEPLOYER_WALLET=escrow-deployer-01
readonly FUNDER_WALLET=funder-01
readonly TRANSFER="${TRANSFER:-/usr/local/bin/lez-wallet-transfer}"
# Wallets the genesis left out on purpose that this run leaves unfunded
# (LEZ_BOOTSTRAP_DEFER_FUNDING, given to this run);
# every other wallet holding nothing is paid its allocation by funder-01.
readonly DEFER_FUNDING="${LEZ_BOOTSTRAP_DEFER_FUNDING:-}"
readonly WALLET_ALLOCATION="${LEZ_WALLET_ALLOCATION:-1000000000000}"
# LEZ v0.4.1's genesis block id (the sequencer's first block).
readonly LEZ_GENESIS_BLOCK_ID=1

fail() { echo "market bootstrap failed: $*" >&2; exit 2; }
[[ "$ESCROW_IMAGE_ID" =~ ^[0-9a-f]{64}$ ]] || fail "ESCROW_IMAGE_ID is not 64 hex digits"
[[ -x "$DEPLOYER" ]] || fail "deployer missing: $DEPLOYER"

# rpc <url> <method> <params json>: the JSON-RPC response, bounded (an indexer
# stuck on a frozen chain otherwise holds the bootstrap, and up.sh, forever).
rpc() {
  curl -sf -m 60 -H 'content-type: application/json' \
    -d "$(jq -cn --arg m "$2" --argjson p "$3" '{jsonrpc:"2.0",id:1,method:$m,params:$p}')" "$1"
}
result() { jq -r '.result | if type == "string" then . else tojson end' 2>/dev/null; }

# ── 1. the chain this bootstrap talks to ───────────────────────────────────
# The zone every signature on it is bound to, its channel on Bedrock, and its
# LEZ genesis block as the indexer serves it once final (a new chain's indexer
# can take a moment).
zone_id="" channel_id="" genesis_block_hash=""
for _ in $(seq 1 60); do
  zone_id="$(rpc "$SEQUENCER_URL" getZoneId '[]' 2>/dev/null | result | tr 'A-F' 'a-f')" || true
  channel_id="$(rpc "$SEQUENCER_URL" getChannelId '[]' 2>/dev/null | result | tr 'A-F' 'a-f')" || true
  genesis_block_hash="$(rpc "$INDEXER_URL" getBlockById "[$LEZ_GENESIS_BLOCK_ID]" 2>/dev/null | jq -r '.result.header.hash // empty' 2>/dev/null)" || true
  [[ "$zone_id" =~ ^[0-9a-f]{64}$ && "$channel_id" =~ ^[0-9a-f]{64}$ && "$genesis_block_hash" =~ ^[0-9a-f]{64}$ ]] && break
  sleep 2
done
[[ "$zone_id" =~ ^[0-9a-f]{64}$ ]] || fail "the sequencer at $SEQUENCER_URL serves no zone (getZoneId)"
[[ "$channel_id" =~ ^[0-9a-f]{64}$ ]] || fail "the sequencer at $SEQUENCER_URL serves no channel (getChannelId)"
[[ "$genesis_block_hash" =~ ^[0-9a-f]{64}$ ]] || fail "the indexer at $INDEXER_URL does not serve the LEZ genesis block (getBlockById $LEZ_GENESIS_BLOCK_ID)"
echo "chain: zone $zone_id, channel $channel_id, genesis block $genesis_block_hash"

# ── 2. the genesis funded the accounts ─────────────────────────────────────
mkdir -p "$MARKET_ROOT/bootstrap"
chmod 0700 "$MARKET_ROOT" "$MARKET_ROOT/bootstrap"
# gen-config.sh funds each account by the initial key its identity names; an
# identity minted after the chain was made (or for another LEZ release) holds
# nothing here, and every swap of it would then fail on its fee.
balance() { rpc "$SEQUENCER_URL" getAccountBalance "[\"$1\"]" | jq -r '.result | tostring'; }
lane_wallets=()
for lane in 3 4 5 6 7 8 9; do lane_wallets+=("$(printf 'maker-lane%02d' "$lane")" "$(printf 'taker-lane%02d' "$lane")"); done
for wallet in maker-munich-01 maker-basel-02 taker-zurich-01 taker-limmat-02 heartbeat-pulse-01 heartbeat-echo-02 "$DEPLOYER_WALLET" "${lane_wallets[@]}"; do
  identity="$MARKET_ROOT/identities/$wallet/identity.json"
  if [[ ! -f "$identity" ]]; then
    case "$wallet" in
      *-lane[0-9][0-9]) continue ;;
      heartbeat-*) echo "$wallet: no identity in this market root; the heartbeat has no account on this chain"; continue ;;
      *) fail "$wallet identity missing: $identity" ;;
    esac
  fi
  account="$(jq -er '.account_id' "$identity")" || fail "$identity names no account_id"
  held="$(balance "$account")" || fail "the sequencer did not answer getAccountBalance for $wallet"
  [[ "$held" =~ ^[0-9]+$ ]] || fail "the sequencer answered no balance for $wallet"
  if [[ "$held" == 0 && " $DEFER_FUNDING " == *" $wallet "* ]]; then
    echo "$wallet: $account holds nothing; its funding is deferred (LEZ_BOOTSTRAP_DEFER_FUNDING)"
    continue
  fi
  if [[ "$held" == 0 ]]; then
    # given nothing by the genesis (its funding deferred on an earlier run):
    # funder-01 pays it its allocation, the transfer's receipt must report
    # success and the indexer must serve it (final). An identity minted after
    # the chain was made has no account on it, and a transfer to it reverts.
    funder_key="$MARKET_ROOT/identities/$FUNDER_WALLET/lez-signer.key"
    [[ -f "$funder_key" && -x "$TRANSFER" ]] ||
      fail "$wallet ($account) holds nothing on this chain and there is no $FUNDER_WALLET to fund it: mint the identities before the chain (from-scratch.sh --only build:identities, start.sh or lanes.sh mint) and recreate the LEZ chain (up.sh --fresh-lez)"
    "$TRANSFER" --sequencer-url "$SEQUENCER_URL" --indexer-url "$INDEXER_URL" --private-key-file "$funder_key" \
      --recipient-account-id "$(jq -er '.account_id_hex' "$identity")" --amount "$WALLET_ALLOCATION" --zone-id "$zone_id" \
      >"$MARKET_ROOT/bootstrap/$wallet-funding.json.partial" ||
      fail "$FUNDER_WALLET could not fund $wallet ($account): a wallet minted after the chain was made has no account on it; recreate the LEZ chain (up.sh --fresh-lez)"
    jq -e --argjson amount "$WALLET_ALLOCATION" '.amount == $amount and .receipt.success == true and .finalized == true' \
      "$MARKET_ROOT/bootstrap/$wallet-funding.json.partial" >/dev/null || fail "$wallet funding record invalid"
    mv "$MARKET_ROOT/bootstrap/$wallet-funding.json.partial" "$MARKET_ROOT/bootstrap/$wallet-funding.json"
    held="$(balance "$account")"
    echo "$wallet: funded by $FUNDER_WALLET ($(jq -r '.transaction_id' "$MARKET_ROOT/bootstrap/$wallet-funding.json")), holds $held"
    continue
  fi
  echo "$wallet: $account holds $held"
done

# ── 3. escrow program deployment (once per chain) ──────────────────────────
deployment="$MARKET_ROOT/bootstrap/deployment.json"
verification="$MARKET_ROOT/bootstrap/verification.json"
# A record of another chain (one recreated since, by down.sh --wipe or up.sh
# --fresh-lez, or a market root carried to another stack) does not count:
# retire it with the manifest written from it and deploy again.
if [[ -s "$deployment" ]] && ! jq -e --arg zone "$zone_id" --arg genesis "$genesis_block_hash" \
     '.zone_id == $zone and .genesis_block_hash == $genesis' "$deployment" >/dev/null 2>&1; then
  stamp="$(date +%s)"
  echo "the escrow deployment in $deployment is for another chain (zone $(jq -r '.zone_id' "$deployment" 2>/dev/null)); retiring it"
  mv "$deployment" "$deployment.chain-$stamp.bak"
  [[ ! -f "$verification" ]] || mv "$verification" "$verification.chain-$stamp.bak"
  [[ ! -f "$MARKET_ROOT/market-bootstrap.env" ]] || mv "$MARKET_ROOT/market-bootstrap.env" "$MARKET_ROOT/market-bootstrap.env.chain-$stamp.bak"
fi
payer_key="$MARKET_ROOT/identities/$DEPLOYER_WALLET/lez-signer.key"
[[ -f "$payer_key" ]] || fail "$DEPLOYER_WALLET signing key missing"
# The deployer derives the program's address from the payer's secret and the
# image id, sends only the loader transactions still missing (none when the
# payer's deployment is complete) and checks the header before it reports.
"$DEPLOYER" deploy --rpc-url "$SEQUENCER_URL" --payer-secret-file "$payer_key" --timeout-seconds 900 \
  >"$deployment.run" || fail "lez-escrow-deployer deploy failed"
jq -e --arg image "$ESCROW_IMAGE_ID" --arg channel "$channel_id" '
  .program.image_id == $image and .program.immutable == true and .channel_id == $channel
  and (.program.program_account_id_hex | test("^[0-9a-f]{64}$"))' "$deployment.run" >/dev/null ||
  fail "the deployment report does not name an immutable deployment of image $ESCROW_IMAGE_ID on channel $channel_id: $(cat "$deployment.run")"
if [[ -s "$deployment" ]] && jq -e --slurpfile run "$deployment.run" '.program == $run[0].program' "$deployment" >/dev/null; then
  # (this run confirmed the recorded deployment and sent nothing new)
  rm -f "$deployment.run"
else
  jq --arg zone "$zone_id" --arg genesis "$genesis_block_hash" '. + {zone_id: $zone, genesis_block_hash: $genesis}' \
    "$deployment.run" >"$deployment.partial"
  mv "$deployment.partial" "$deployment"; rm -f "$deployment.run"
fi
program="$(jq -r '.program.program_account_id' "$deployment")"
program_hex="$(jq -r '.program.program_account_id_hex' "$deployment")"
echo "escrow program $program ($program_hex), image $ESCROW_IMAGE_ID, deployed by $(jq -r '.payer_account_id' "$deployment") ($(jq -r '.transactions | length' "$deployment") loader transactions)"

# ── 4. verification ────────────────────────────────────────────────────────
"$DEPLOYER" verify --rpc-url "$SEQUENCER_URL" --program-account-id "$program" >"$verification.partial" ||
  fail "lez-escrow-deployer verify refused $program"
jq -e --arg image "$ESCROW_IMAGE_ID" --arg hex "$program_hex" \
  '.image_id == $image and .immutable == true and .program_account_id_hex == $hex' "$verification.partial" >/dev/null ||
  fail "the verification of $program does not match the pinned image: $(cat "$verification.partial")"
mv "$verification.partial" "$verification"
echo "escrow program verified: image $ESCROW_IMAGE_ID, immutable"

# ── 5. bootstrap manifest (what the Nodes read) ────────────────────────────
manifest="$MARKET_ROOT/market-bootstrap.env"
cat >"$manifest.partial" <<EOF
M3_POC_LEZ_ESCROW_PROGRAM_ID=$program_hex
M3_POC_LEZ_ESCROW_PROGRAM_ACCOUNT_ID=$program
M3_POC_LEZ_ESCROW_IMAGE_ID=$ESCROW_IMAGE_ID
M3_POC_LEZ_ZONE_ID=$zone_id
M3_POC_LEZ_CHANNEL_ID=$channel_id
M3_POC_LEZ_GENESIS_BLOCK_HASH=$genesis_block_hash
EOF
chmod 0600 "$manifest.partial"
mv "$manifest.partial" "$manifest"

echo "market bootstrap complete"
echo "  bootstrap manifest: $manifest"
