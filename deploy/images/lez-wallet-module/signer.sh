#!/bin/bash
# lez-wallet-signer --socket <path> --private-key-file <key> --sequencer-url <url> [--zone-id <hex>]
# A role's LEZ signer as the Logos lez_core wallet module: the role's key is
# imported into a throwaway wallet, and an owner-only unix socket answers one
# signing request per connection for that one account, the protocol of
# lez_swap_node's signer socket (the sidecar's WalletModuleSigner): a JSON line
# {"account_id", "message"} (the hex of a LEZ public transaction message's
# borsh bytes) gets the wallet's witness entry {"auth_data", "next"}
# (lez_core sign_public_transaction_message: the wallet requires the account
# to be the message's only signer, derives the key at its nonce and the next
# key and signs for the chain's zone), or {"error"}. The wallet builds and
# submits nothing here; the sidecar plans, records and submits every
# transaction.
set -euo pipefail
# shellcheck source=wallet-lib.sh
source /usr/local/lib/lez-wallet-lib.sh

if [[ "${1:-}" == --serve-one ]]; then
  # One connection (socat EXEC): one request line in, one answer line out.
  account="$2"
  reply() { jq -cn "$@"; }
  IFS= read -r -t 10 line || { reply '{error: "no request"}'; exit 0; }
  requested="$(jq -er '.account_id | select(type == "string")' <<<"$line" 2>/dev/null | tr 'A-F' 'a-f')" || requested=""
  message="$(jq -er '.message | select(type == "string")' <<<"$line" 2>/dev/null | tr 'A-F' 'a-f')" || message=""
  [[ "$requested" =~ ^[0-9a-f]{64}$ && "$message" =~ ^([0-9a-f]{2})+$ ]] ||
    { reply '{error: "the request must be {\"account_id\": 64 hex characters, \"message\": the hex of a transaction message}"}'; exit 0; }
  [[ "$requested" == "$account" ]] || { reply '{error: "this signer holds another account"}'; exit 0; }
  result="$(wallet_result "$(wallet_call sign_public_transaction_message "str:$account" "str:$message")")"
  if jq -e '(.auth_data | test("^([0-9a-f]{2})+$")) and (.next | test("^[0-9a-f]{66}$"))' <<<"$result" >/dev/null 2>&1; then
    jq -c '{auth_data, next}' <<<"$result"
    echo "lez-wallet-signer: signed a ${#message}-hex-digit message for ${account:0:16}…" >&2
  else
    reply --arg e "$(jq -r '.error // "the wallet did not sign"' <<<"$result" 2>/dev/null || echo "the wallet did not sign")" '{error: $e}'
  fi
  exit 0
fi

socket="" key="" sequencer="" zone=""
while (( $# )); do
  case "$1" in
    --socket) socket="$2" ;;
    --private-key-file) key="$2" ;;
    --sequencer-url) sequencer="$2" ;;
    --zone-id) zone="$2" ;;
    *) wallet_fail "unknown argument: $1" ;;
  esac
  shift 2
done
for v in socket key sequencer; do [[ -n "${!v}" ]] || wallet_fail "--${v//_/-} is required"; done
wallet_key_file "$key"
wallet_start "$sequencer" "$key" "$zone"
umask 077
rm -f "$socket"
echo "lez-wallet-signer: lez_core ${WALLET_VERSION:-?} signs for $WALLET_ACCOUNT in zone $WALLET_ZONE on $socket" >&2
trap 'rm -f "$socket"; wallet_stop; exit 0' INT TERM
socat "UNIX-LISTEN:$socket,fork,mode=0600,unlink-early" "EXEC:/usr/local/bin/lez-wallet-signer --serve-one $WALLET_ACCOUNT" &
wait $!
