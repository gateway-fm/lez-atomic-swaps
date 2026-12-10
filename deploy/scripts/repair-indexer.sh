#!/usr/bin/env bash
# repair-indexer.sh — rebuild the LEZ indexer's store when it can no longer
# serve historical account reads.
#
# The indexer (upstream's indexer_service, the stack's <prefix>-indexer:
# scripts/lane.sh) takes a state breakpoint every 100 blocks and serves
# getAccountAtBlock by replaying from the last one. Its store is derived from
# the channel on Bedrock, so a store that fails such a read is thrown away and
# built again: the indexer is stopped, runtime/indexer emptied, and the indexer
# started; it reads the channel from the Bedrock node, which keeps running,
# and the sequencer keeps producing blocks meanwhile.
#
#   scripts/repair-indexer.sh [--check]    --check only reports, exit 1 when broken
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1
# shellcheck source=lane.sh
source scripts/lane.sh

indexer_url="$LEZ_STACK_INDEXER_URL"
rpc() { curl -sf -m "${2:-10}" -H 'content-type: application/json' -d "$1" "$indexer_url"; }
tip() { rpc '{"jsonrpc":"2.0","id":1,"method":"getLastFinalizedBlockId","params":[]}' | jq -r '.result // empty'; }
# Any account id serves as the probe: the read replays the chain's state up to
# the block, whichever account is asked for. This one is 32 zero bytes.
readonly probe_account=11111111111111111111111111111111
historical_read_ok() {
  rpc "$(jq -cn --arg a "$probe_account" --argjson h "$1" '{jsonrpc:"2.0",id:1,method:"getAccountAtBlock",params:[$a,$h]}')" 60 |
    jq -e '.error == null and has("result")' >/dev/null 2>&1
}

current="$(tip)"
if [[ -n "$current" && "$current" -gt 1 ]] && historical_read_ok "$((current - 1))"; then
  echo "indexer serves historical reads at the tip ($current)"
  exit 0
fi
# A chain provisioned from scratch sits at the genesis block until something
# writes to the zone, and the first writer is the market bootstrap in the next
# phase. There is no history to repair yet, and re-indexing cannot create any,
# so waiting here would deadlock the bring-up against a step that runs later.
if [[ "$current" == 1 ]]; then
  echo "indexer is at the genesis block; nothing to repair on a fresh chain"
  exit 0
fi
echo "indexer cannot serve a historical read at its tip (${current:-unreachable})"
[[ "${1:-}" != "--check" ]] || exit 1

echo "re-indexing from the node…"
# compose interpolation needs the variables the stack was started with
if [[ -f runtime/runtime.env ]]; then set -a; source runtime/runtime.env; set +a; fi
export BTC_RPC_PASSWORD="${BTC_RPC_PASSWORD:-repair}" LEZ_MARKET_ROOT="${LEZ_MARKET_ROOT:-$PWD/market}"
docker compose stop indexer >/dev/null
# (the store is the host user's: the indexer runs as the host user)
find runtime/indexer -mindepth 1 -delete
docker compose up -d --no-build --no-deps indexer >/dev/null ||
  { echo "the indexer did not start again" >&2; exit 1; }
previous=0
for _ in $(seq 1 360); do
  sleep 10
  current="$(tip || true)"
  [[ -n "$current" ]] || continue
  # Caught up: the height moves at the chain's pace again, not at a replay's
  # (the devnet makes a block a second, so a caught-up indexer moves ~10 in
  # these 10 s).
  if [[ "$current" -gt 1 && $((current - previous)) -lt 25 ]] && historical_read_ok "$((current - 1))"; then
    echo "re-indexed to $current; historical reads restored"
    exit 0
  fi
  previous="$current"
done
echo "indexer did not catch up in time" >&2
exit 1
