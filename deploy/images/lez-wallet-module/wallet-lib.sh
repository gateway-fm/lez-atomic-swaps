#!/bin/bash
# Shared by lez-wallet-heartbeat and lez-wallet-signer: the LEZ wallet as the
# Logos lez_core module (0.8.0 + deploy/builder/patches/logos-execution-zone-module)
# in a headless logoscore. Each run gets a throwaway wallet (fresh storage and
# password under $TMPDIR) holding one imported account, so no wallet state
# outlives the container and the key file stays the only copy of the key.
L=/opt/logoscore/AppRun

wallet_fail() { echo "lez-wallet: $*" >&2; exit 2; }

# wallet_key_file <path>: the owner-only regular file with the 64 hex digits
# of a public account's secret (builder/genesis-identity's lez-signer.key).
wallet_key_file() {
  local path="$1" mode
  [[ -f "$path" && ! -L "$path" ]] || wallet_fail "private key must be a regular file: $path"
  mode="$(stat -c '%a' "$path")"
  (( (8#$mode & 8#077) == 0 )) || wallet_fail "private key file must not be accessible by group or others: $path"
  [[ "$(stat -c '%h' "$path")" == 1 ]] || wallet_fail "private key file must have one link: $path"
  [[ "$(tr -d '[:space:]' < "$path")" =~ ^[0-9a-fA-F]{64}$ ]] || wallet_fail "private key file must contain exactly 64 hex characters: $path"
}

# wallet_call <method> [args…]: one lez_core call; prints the call's JSON.
# Arguments are logoscore's: `str:<text>` for a string, `true`/`false` for a
# bool, a bare number for an integer.
wallet_call() { "$L" call lez_core "$@" 2>/dev/null; }

# wallet_result <json>: the call's result, or empty when the call failed.
wallet_result() { jq -r 'select(.status == "ok") | .result | if type == "string" then . else tojson end' <<<"$1"; }

# rpc <url> <method> <params json>: one JSON-RPC call; prints the result.
rpc() {
  curl -sf -m "${RPC_TIMEOUT:-10}" -H 'content-type: application/json' \
    -d "$(jq -cn --arg m "$2" --argjson p "$3" '{jsonrpc: "2.0", id: 1, method: $m, params: $p}')" "$1" |
    jq -c '.result'
}

# sequencer_zone <sequencer url>: the chain's zone (getZoneId, 64 lower-case
# hex digits), which every LEZ v0.4.1 signature is bound to; empty when the
# sequencer does not answer.
sequencer_zone() {
  local zone
  zone="$(rpc "$1" getZoneId '[]' 2>/dev/null | jq -r 'if type == "string" then . else empty end' 2>/dev/null | tr 'A-F' 'a-f')"
  [[ "$zone" =~ ^[0-9a-f]{64}$ ]] && printf '%s' "$zone"
}

# wallet_start <sequencer url> <key file> [zone]: the daemon, the module, a new
# wallet on that sequencer and the key imported; sets WALLET_ACCOUNT
# (lower-case hex), WALLET_ZONE and WALLET_VERSION. The wallet signs for the
# zone the sequencer serves (getZoneId), written into its config (zone_id);
# with a zone given (the one the stack recorded), a sequencer serving another
# zone (another chain) is refused.
wallet_start() {
  local sequencer="$1" key="$2" expected="${3:-}" out before after
  for _ in $(seq 1 60); do
    WALLET_ZONE="$(sequencer_zone "$sequencer")"
    [[ -n "$WALLET_ZONE" ]] && break
    sleep 2
  done
  [[ -n "$WALLET_ZONE" ]] || wallet_fail "the sequencer at $sequencer serves no zone (getZoneId)"
  [[ -z "$expected" || "${expected,,}" == "$WALLET_ZONE" ]] ||
    wallet_fail "the sequencer at $sequencer serves zone $WALLET_ZONE, not $expected"
  WALLET_DIR="$(mktemp -d "${TMPDIR:-/tmp}/lez-wallet.XXXXXX")"
  "$L" daemon --modules-dir /opt/lez-modules --persistence-path "$WALLET_DIR/logoscore" >"$WALLET_DIR/daemon.log" 2>&1 &
  WALLET_DAEMON=$!
  trap wallet_stop EXIT
  for _ in $(seq 1 60); do
    out="$("$L" load-module lez_core 2>&1 || true)"
    [[ "$out" == *'"status":"ok"'* ]] && break
    sleep 1
  done
  [[ "$out" == *'"status":"ok"'* ]] || wallet_fail "lez_core did not load: $out"
  # The module's own version (its manifest, e.g. 0.8.0-sign.1).
  # shellcheck disable=SC2034 # read by the tools that source this library
  WALLET_VERSION="$(jq -r '.version // empty' <<<"$out" 2>/dev/null)"
  # LEZ v0.4.1's wallet config (lez/wallet/src/config.rs): the sequencer, the
  # zone, the polling bounds; the fee fields keep the wallet's defaults.
  jq -n --arg s "$sequencer" --arg z "$WALLET_ZONE" '{sequencer: {sequencer_addr: $s}, zone_id: $z,
    seq_poll_timeout: "12s", seq_tx_poll_max_blocks: 5, seq_poll_max_retries: 5,
    seq_block_poll_max_amount: 100}' >"$WALLET_DIR/wallet_config.json"
  # force_rpc: the wallet talks to that sequencer over its JSON-RPC (no
  # sequencer runs inside this module)
  out="$(wallet_call create_new "str:$WALLET_DIR/wallet_config.json" "str:$WALLET_DIR/storage.json" \
    "str:$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')" true)"
  [[ -n "$(wallet_result "$out")" ]] || wallet_fail "create_new failed"
  before="$(wallet_result "$(wallet_call list_accounts)" | jq -r '.[] | select(.is_public) | .account_id' | sort)"
  out="$(wallet_result "$(wallet_call import_public_account "str:$(tr -d '[:space:]' < "$key")")")"
  [[ "$out" == 0 ]] || wallet_fail "import_public_account failed (wallet FFI error ${out:-none})"
  after="$(wallet_result "$(wallet_call list_accounts)" | jq -r '.[] | select(.is_public) | .account_id' | sort)"
  WALLET_ACCOUNT="$(comm -13 <(echo "$before") <(echo "$after") | tr 'A-F' 'a-f')"
  [[ "$WALLET_ACCOUNT" =~ ^[0-9a-f]{64}$ ]] || wallet_fail "the imported account is not in the wallet"
}

wallet_stop() {
  [[ -n "${WALLET_DAEMON:-}" ]] && { kill -INT "$WALLET_DAEMON" 2>/dev/null; wait "$WALLET_DAEMON" 2>/dev/null; }
  [[ -n "${WALLET_DIR:-}" ]] && rm -rf "$WALLET_DIR"
  WALLET_DAEMON=""; WALLET_DIR=""
}

# le16 <decimal>: the 16-byte little-endian hex lez_core takes for an amount.
le16() {
  local n="$1" out=""
  [[ "$n" =~ ^[0-9]{1,18}$ ]] || wallet_fail "amount out of range: $n"
  for _ in $(seq 1 16); do out+="$(printf '%02x' $(( n & 255 )))"; n=$(( n >> 8 )); done
  printf '%s' "$out"
}
