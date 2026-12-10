#!/bin/bash
# lez-wallet-transfer --sequencer-url <url> --indexer-url <url> --private-key-file <key>
#                     --recipient-account-id <hex> --amount <units> [--zone-id <hex>]
# One native transfer through the LEZ wallet module: the key file's account
# (imported into a throwaway lez_core wallet) pays <amount> LEZ units to the
# recipient with lez_core's own transfer call (transfer_public; the wallet
# signs for the chain's zone and sets the fee), the transfer's receipt is read
# from the sequencer once it is included and must report success, and the
# transfer counts as done once the indexer serves its receipt (final). Prints
# one JSON object: transaction_id, sender, recipient, amount, zone_id,
# receipt, finalized. Exits non-zero, printing nothing on stdout, when the
# transfer is refused, reverts, or is not final within --timeout-seconds
# (default 300).
set -uo pipefail
# shellcheck source=wallet-lib.sh
source /usr/local/lib/lez-wallet-lib.sh

sequencer="" indexer="" key="" recipient="" amount="" zone="" timeout=300
while (( $# )); do
  case "$1" in
    --sequencer-url) sequencer="$2" ;;
    --indexer-url) indexer="$2" ;;
    --private-key-file) key="$2" ;;
    --recipient-account-id) recipient="$2" ;;
    --amount) amount="$2" ;;
    --zone-id) zone="$2" ;;
    --timeout-seconds) timeout="$2" ;;
    *) wallet_fail "unknown argument: $1" ;;
  esac
  shift 2
done
for v in sequencer indexer key recipient amount; do
  [[ -n "${!v}" ]] || wallet_fail "--${v//_/-} is required"
done
recipient="${recipient,,}"
[[ "$recipient" =~ ^[0-9a-f]{64}$ ]] || wallet_fail "invalid recipient account id"
[[ "$amount" =~ ^[1-9][0-9]{0,17}$ ]] || wallet_fail "the amount must be a positive number of units below 10^18"
wallet_key_file "$key"
wallet_start "$sequencer" "$key" "$zone"
[[ "$WALLET_ACCOUNT" != "$recipient" ]] || wallet_fail "the recipient must differ from the sender"

result="$(wallet_result "$(wallet_call transfer_public "str:$WALLET_ACCOUNT" "str:$recipient" "str:$(le16 "$amount")" "str:" false)")"
tx="$(jq -r '.tx_hash // empty' <<<"$result" 2>/dev/null | tr 'A-F' 'a-f')"
[[ "$tx" =~ ^[0-9a-f]{64}$ ]] || wallet_fail "the transfer was not sent: $(jq -r '.error // empty' <<<"$result" 2>/dev/null)"
deadline=$(( $(date +%s) + timeout ))
receipt=""
while (( $(date +%s) < deadline )); do
  receipt="$(rpc "$sequencer" getTransactionReceipt "[\"$tx\"]" 2>/dev/null)"
  [[ -z "$receipt" || "$receipt" == null ]] || break
  sleep 1
done
[[ -n "$receipt" && "$receipt" != null ]] || wallet_fail "transfer $tx not included within ${timeout} s"
[[ "$(jq -r '.success' <<<"$receipt")" == true ]] || wallet_fail "transfer $tx reverted: $receipt"
while (( $(date +%s) < deadline )); do
  final="$(rpc "$indexer" getTransactionReceipt "[\"$tx\"]" 2>/dev/null)"
  [[ -z "$final" || "$final" == null ]] || break
  sleep 1
done
[[ -n "${final:-}" && "$final" != null ]] || wallet_fail "transfer $tx not final at the indexer within ${timeout} s"
jq -n --arg tx "$tx" --arg from "$WALLET_ACCOUNT" --arg to "$recipient" --argjson amount "$amount" --arg zone "$WALLET_ZONE" \
  --argjson receipt "$receipt" '{transaction_id: $tx, sender: $from, recipient: $to, amount: $amount, zone_id: $zone,
    receipt: $receipt, finalized: true}'
