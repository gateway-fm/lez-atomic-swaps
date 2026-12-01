#!/bin/bash
# lez-wallet-heartbeat: the devnet finality heartbeat through the LEZ wallet
# module: every --interval-seconds one native transfer of one LEZ unit from the
# sender (the key file's account, imported into lez_core) to
# --recipient-account-id, then the sequencer tip and the indexer's finalized
# height; a stall is finality flat for --stall-seconds while the tip moves
# (one loud line, repeated every five minutes while it lasts, and
# `stalled: true` in --status-file, which the devnet's runners read). lez_core
# signs (for the chain's zone, getZoneId) and submits the transfer with its
# own native transfer call (transfer_public; the wallet sets the fee); the
# heartbeat reads the transaction's receipt from the sequencer once it is
# included, and records whether the previous tick's transaction is final at
# the indexer.
set -uo pipefail
# shellcheck source=wallet-lib.sh
source /usr/local/lib/lez-wallet-lib.sh

sequencer="" indexer="" key="" recipient="" zone="" interval=20 stall=120 status=""
while (( $# )); do
  case "$1" in
    --sequencer-url) sequencer="$2" ;;
    --indexer-url) indexer="$2" ;;
    --private-key-file) key="$2" ;;
    --recipient-account-id) recipient="$2" ;;
    --zone-id) zone="$2" ;;
    --interval-seconds) interval="$2" ;;
    --stall-seconds) stall="$2" ;;
    --status-file) status="$2" ;;
    *) wallet_fail "unknown argument: $1" ;;
  esac
  shift 2
done
for v in sequencer indexer key recipient status; do
  [[ -n "${!v}" ]] || wallet_fail "--${v//_/-} is required"
done
(( interval >= 20 && interval <= 600 )) || wallet_fail "interval must be 20..=600 seconds (the inclusion wait is 15 s)"
(( stall >= 30 && stall <= 3600 )) || wallet_fail "stall threshold must be 30..=3600 seconds"
recipient="${recipient,,}"
[[ "$recipient" =~ ^[0-9a-f]{64}$ ]] || wallet_fail "invalid recipient account id"
wallet_key_file "$key"

wallet_start "$sequencer" "$key" "$zone"
sender="$WALLET_ACCOUNT"
[[ "$sender" != "$recipient" ]] || wallet_fail "the recipient must differ from the sender"
echo "heartbeat: one unit from $sender to $recipient every $interval s in zone $WALLET_ZONE; a stall is finality flat for $stall s while the tip moves (lez_core ${WALLET_VERSION:-?})" >&2
trap 'wallet_stop; exit 0' INT TERM

tick=0 last_finalized="" moved_at="$(date +%s)" tip_when_moved="" stalled_since="" last_stall_line=0
previous_tx="" previous_final=null
one_unit="$(le16 1)"
while :; do
  tick=$((tick + 1))
  # The transaction: balance first (a sender with nothing samples without one),
  # one submission through the wallet, a bounded wait for inclusion.
  tx="" included=null inclusion_ms=null receipt=null
  balance="$(wallet_result "$(wallet_call get_balance "str:$sender" true)")"
  if [[ ! "$balance" =~ ^[0-9]+$ ]]; then
    echo "heartbeat: sender account unavailable" >&2; balance=null
  elif [[ "$balance" == 0 ]]; then
    echo "heartbeat: the sender holds no LEZ; sampling without a transaction" >&2
  else
    submitted="$(date +%s%3N)"
    # (empty fee parameters: the wallet's own; not a dry run)
    result="$(wallet_result "$(wallet_call transfer_public "str:$sender" "str:$recipient" "str:$one_unit" "str:" false)")"
    tx="$(jq -r '.tx_hash // empty' <<<"$result" 2>/dev/null | tr 'A-F' 'a-f')"
    if [[ "$tx" =~ ^[0-9a-f]{64}$ ]]; then
      included=false
      while (( $(date +%s%3N) - submitted < 15000 )); do
        found="$(rpc "$sequencer" getTransactionReceipt "[\"$tx\"]" 2>/dev/null)"
        if [[ -n "$found" && "$found" != null ]]; then
          included=true; inclusion_ms=$(( $(date +%s%3N) - submitted )); receipt="$(jq -c '{success, fee}' <<<"$found")"; break
        fi
        sleep 0.5
      done
    else
      echo "heartbeat: submit refused: $(jq -r '.error // empty' <<<"$result" 2>/dev/null); a fresh nonce next tick" >&2
      included=false
    fi
  fi
  # The previous tick's transaction, final once the indexer serves its receipt.
  if [[ -n "$previous_tx" ]]; then
    found="$(rpc "$indexer" getTransactionReceipt "[\"$previous_tx\"]" 2>/dev/null)"
    if [[ -n "$found" && "$found" != null ]]; then previous_final=true; else previous_final=false; fi
  else
    previous_final=null
  fi
  tip="$(rpc "$sequencer" getLastBlockId '[]' 2>/dev/null)"; [[ "$tip" =~ ^[0-9]+$ ]] || tip=""
  finalized="$(rpc "$indexer" getLastFinalizedBlockId '[]' 2>/dev/null)"; [[ "$finalized" =~ ^[0-9]+$ ]] || finalized=""
  now="$(date +%s)"
  if [[ -n "$finalized" && "$finalized" != "$last_finalized" ]]; then
    last_finalized="$finalized"; moved_at="$now"; tip_when_moved="$tip"
    if [[ -n "$stalled_since" ]]; then
      echo "heartbeat: finality moves again at $finalized after $(( now - stalled_since )) s" >&2
      stalled_since=""; last_stall_line=0
    fi
  fi
  flat=$(( now - moved_at ))
  if (( flat >= stall )) && [[ -n "$tip" && -n "$tip_when_moved" ]] && (( tip > tip_when_moved )); then
    [[ -n "$stalled_since" ]] || stalled_since="$now"
    if (( last_stall_line == 0 || now - last_stall_line >= 300 )); then
      echo "heartbeat: STALL finalized ${last_finalized:-0} flat $flat s, tip $tip (was $tip_when_moved when finality last moved)" >&2
      last_stall_line="$now"
    fi
  fi
  case "$included" in
    true) outcome="included in $inclusion_ms ms, receipt success $(jq -r '.success' <<<"$receipt")" ;;
    false) [[ -n "$tx" ]] && outcome="not included within 15 s" || outcome="not sent" ;;
    *) outcome="not sent" ;;
  esac
  echo "heartbeat: tick $tick tx ${tx:--} ($outcome) tip ${tip:--} finalized ${finalized:--} (flat $flat s; previous transaction final: $previous_final)${stalled_since:+ STALLED}" >&2
  jq -n --argjson tick "$tick" --argjson at "$now" --arg tip "$tip" --arg finalized "$finalized" \
    --argjson moved "$moved_at" --argjson flat "$flat" --arg since "$stalled_since" --arg tx "$tx" \
    --argjson included "$included" --argjson ms "$inclusion_ms" --arg balance "$balance" \
    --argjson receipt "$receipt" --arg previous "$previous_tx" --argjson previous_final "$previous_final" --arg zone "$WALLET_ZONE" '{
      schema_version: 2, tick: $tick, at_unix: $at, zone_id: $zone,
      tip: ($tip | if . == "" then null else tonumber end),
      finalized: ($finalized | if . == "" then null else tonumber end),
      finality_moved_at_unix: $moved, finality_flat_seconds: $flat,
      stalled: ($since != ""), stalled_since_unix: ($since | if . == "" then null else tonumber end),
      last_transaction_id: ($tx | if . == "" then null else . end),
      last_transaction_included: (if $tx == "" and $included == false then false else $included end),
      last_inclusion_ms: $ms,
      last_transaction_receipt: $receipt,
      previous_transaction_id: ($previous | if . == "" then null else . end),
      previous_transaction_final: $previous_final,
      sender_balance: ($balance | if . == "null" or . == "" then null else tonumber end)
    }' >"$status.tmp" && chmod 0644 "$status.tmp" && mv "$status.tmp" "$status" ||
    echo "heartbeat: status file not written" >&2
  [[ "$included" != true ]] || previous_tx="$tx"
  sleep "$interval"
done
