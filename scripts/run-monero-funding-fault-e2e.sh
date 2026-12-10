#!/usr/bin/env bash
# The Maker's Monero funding when monerod accepts the transaction and its
# answer to the wallet-rpc is lost (issue #212), on the official Monero
# v0.18.5.1 Regtest that scripts/run-monero-e2e.sh verifies and builds.
#
# Each case runs on its own monerod, Maker wallet-rpc and observer wallet-rpc
# (containers of the verified release image, host network, loopback only)
# with a fresh wallet and a fresh shared address. The Maker's wallet-rpc
# reaches monerod through tests/e2e/monero/daemon-fault-proxy.py, which runs
# on the host. The funding tool's own transfer
# (crates/xmr-reference-actor/examples/monero-funding-fault.rs:
# send_maker_funding, the adapter's transfer, lookup and attempts) pays the
# shared address once; whatever the outcome, the pool is then mined and an
# observer wallet restored from the shared view key counts the confirmed
# payments to it.
#
# Cases (fault × the Maker's unlocked funds):
#   control-two, control-one     every call passes
#   close-two, close-one         monerod's answer to the first
#                                /sendrawtransaction is replaced by a closed
#                                connection
#   http500-two, http500-one     ... by an HTTP 500
# `two`: three coinbase outputs, each covering one payment and its fee;
# `one`: one output, for one payment and its fee only.
#
# A case passes when the transaction was accepted (the proxy saw it in the
# pool before it dropped the answer), at most one payment is confirmed, a
# `not_sent` classification has no payment, and a fault case is classified
# `in_doubt` (the Maker actor then observes the funding instead of reporting
# `expired`) with exactly one payment. Results: .e2e/<RUN_ID>/monero-funding-fault/.
#
# Environment: RUN_ID (8..64 of [a-z0-9_-]); MONERO_CACHE_DIR (the verified
# release archive cache, default .e2e/cache/monero-<version>);
# MONERO_FAULT_CASES (a space-separated subset of the cases above).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

export LC_ALL=C
umask 077

readonly provenance_file="tests/e2e/monero/provenance.env"
readonly dockerfile="tests/e2e/monero/Dockerfile"
readonly proxy_script="tests/e2e/monero/daemon-fault-proxy.py"
# shellcheck source=tests/e2e/monero/provenance.env
source "$provenance_file"

run_id="${RUN_ID:-local-$(date -u +%Y%m%d%H%M%S)-$$}"
if [[ ! "$run_id" =~ ^[a-z0-9][a-z0-9_-]{7,63}$ ]]; then
  echo "RUN_ID must be 8..64 lowercase letters, numbers, underscores, or hyphens" >&2
  exit 1
fi
cases="${MONERO_FAULT_CASES:-control-two close-two http500-two control-one close-one http500-one}"
for case_name in $cases; do
  [[ "$case_name" =~ ^(control|close|http500)-(one|two)$ ]] || {
    echo "unknown case: ${case_name}" >&2
    exit 1
  }
done

readonly prefix="lez-monero-fault-${run_id}"
readonly image="lez-atomic-swaps-monero:${run_id}-fault"
repo_root="$(pwd)"
readonly repo_root
readonly run_dir="${repo_root}/.e2e/${run_id}/monero-funding-fault"
readonly cache_dir="${MONERO_CACHE_DIR:-${repo_root}/.e2e/cache/monero-${MONERO_VERSION}}"
readonly build_context="${run_dir}/build-context"
readonly results="${run_dir}/cases.jsonl"
# Twenty XMR: one Regtest coinbase output this early (about 35.2 XMR) covers
# one payment and its fee, not two.
readonly amount=20000000000000

for command_name in cargo curl docker jq openssl perl python3; do
  command -v "$command_name" >/dev/null || {
    echo "missing tool: ${command_name}" >&2
    exit 1
  }
done
docker info >/dev/null
if [[ -e "$run_dir" ]]; then
  echo "refusing to reuse run state: ${run_dir}" >&2
  exit 1
fi
if docker image inspect "$image" >/dev/null 2>&1; then
  echo "refusing to reuse image: ${image}" >&2
  exit 1
fi
mkdir -p "$run_dir"
chmod 0700 "$run_dir"

containers=()
proxy_pid=""
image_built=0
stop_case() {
  if [[ -n "$proxy_pid" ]]; then
    kill "$proxy_pid" 2>/dev/null || true
    wait "$proxy_pid" 2>/dev/null || true
    proxy_pid=""
  fi
  local container
  for container in "${containers[@]}"; do
    docker rm --force "$container" >/dev/null 2>&1 || true
  done
  containers=()
}
cleanup() {
  local status=$?
  trap - EXIT
  set +e
  stop_case
  rm -rf -- "$build_context" "${build_context}.partial"
  if [[ "$image_built" == "1" ]]; then
    docker image rm "$image" >/dev/null 2>&1 || status=1
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

MONERO_CACHE_DIR="$cache_dir" MONERO_BUILD_CONTEXT="$build_context" \
  MONERO_PROVENANCE_EVIDENCE="${run_dir}/provenance.json" \
  ./scripts/verify-monero-release.sh
docker build --quiet --file "$dockerfile" \
  --label "org.logos-co.atomic-swaps.run=${run_id}" \
  --label 'org.logos-co.atomic-swaps.scope=monero-funding-fault-e2e' \
  --tag "$image" "$build_context" >/dev/null
image_built=1

cargo build --locked --quiet -p xmr-reference-actor --example monero-funding-fault
target_dir="$(cargo metadata --format-version 1 --no-deps | jq -er '.target_directory')"
readonly harness="${target_dir}/debug/examples/monero-funding-fault"

allocate_ports() {
  perl -MIO::Socket::INET -e '
    @s = map {
      IO::Socket::INET->new(LocalAddr => "127.0.0.1", LocalPort => 0,
        Proto => "tcp", Listen => 1) or die "port allocation failed: $!\n"
    } 1..5;
    print join(" ", map { $_->sockport } @s), "\n";
  '
}

# rpc LOGIN_FILE PORT METHOD [PARAMS]: one JSON-RPC call, Digest login.
rpc() {
  local login="$1" port="$2" method="$3" params="${4:-{\}}"
  jq -cn --arg method "$method" --argjson params "$params" \
    '{jsonrpc: "2.0", id: "0", method: $method, params: $params}' |
    curl --silent --show-error --fail-with-body --max-time 60 --digest \
      --user "$(cat "$login")" --header 'content-type: application/json' \
      --data-binary @- "http://127.0.0.1:${port}/json_rpc"
}

# daemon_other LOGIN_FILE PORT PATH: a daemon call outside JSON-RPC.
daemon_other() {
  curl --silent --show-error --fail-with-body --max-time 60 --digest \
    --user "$(cat "$1")" --header 'content-type: application/json' \
    --data-binary '{}' "http://127.0.0.1:${2}${3}"
}

wait_for() {
  local login="$1" port="$2" method="$3"
  for _ in {1..90}; do
    if rpc "$login" "$port" "$method" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  echo "no answer from ${method} on port ${port}" >&2
  return 1
}

start_container() {
  local name="$1" config="$2"
  shift 2
  docker run --detach --name "$name" --network host --read-only \
    --cap-drop ALL --security-opt no-new-privileges:true --user 65532:65532 \
    --label "org.logos-co.atomic-swaps.run=${run_id}" \
    --label 'org.logos-co.atomic-swaps.scope=monero-funding-fault-e2e' \
    --tmpfs /tmp:rw,noexec,nosuid,size=128m,mode=1777 \
    --tmpfs /var/lib/monero:rw,noexec,nosuid,uid=65532,gid=65532,mode=0700,size=1g \
    --tmpfs /var/lib/monero-wallet:rw,noexec,nosuid,uid=65532,gid=65532,mode=0700,size=256m \
    --volume "${config}:/run-config/config.conf:ro" \
    --entrypoint "$1" "$image" --config-file=/run-config/config.conf "${@:2}" >/dev/null
  containers+=("$name")
}

run_case() {
  local case_name="$1" key_byte="$2"
  local fault="${case_name%-*}" funds="${case_name#*-}"
  local dir="${run_dir}/${case_name}"
  mkdir -p "${dir}/credentials"
  local daemon_port p2p_port proxy_port maker_port observer_port
  read -r daemon_port p2p_port proxy_port maker_port observer_port < <(allocate_ports)
  local daemon_login="${dir}/credentials/daemon.login"
  local maker_login="${dir}/credentials/maker.login"
  local observer_login="${dir}/credentials/observer.login"
  printf 'daemon:%s\n' "$(openssl rand -hex 24)" >"$daemon_login"
  printf 'maker:%s\n' "$(openssl rand -hex 24)" >"$maker_login"
  printf 'observer:%s\n' "$(openssl rand -hex 24)" >"$observer_login"
  chmod 0644 "$daemon_login" "$maker_login" "$observer_login"
  chmod 0755 "$dir" "${dir}/credentials"

  printf '%s\n' regtest=1 offline=1 fixed-difficulty=1 data-dir=/var/lib/monero \
    p2p-bind-ip=127.0.0.1 "p2p-bind-port=${p2p_port}" rpc-bind-ip=127.0.0.1 \
    "rpc-bind-port=${daemon_port}" "rpc-login=$(cat "$daemon_login")" \
    rpc-ssl=disabled no-zmq=1 disable-dns-checkpoints=1 check-updates=disabled \
    no-igd=1 log-file=/dev/stdout log-level=1 >"${dir}/monerod.conf"
  wallet_config() {
    printf '%s\n' wallet-dir=/var/lib/monero-wallet rpc-bind-ip=127.0.0.1 \
      "rpc-bind-port=$1" "rpc-login=$(cat "$2")" rpc-ssl=disabled \
      "daemon-address=127.0.0.1:$3" "daemon-login=$(cat "$daemon_login")" \
      daemon-ssl=disabled trusted-daemon=1 allow-mismatched-daemon-version=1 \
      non-interactive=1 log-file=/dev/stdout log-level=1
  }
  wallet_config "$maker_port" "$maker_login" "$proxy_port" >"${dir}/maker-wallet.conf"
  wallet_config "$observer_port" "$observer_login" "$daemon_port" >"${dir}/observer-wallet.conf"
  chmod 0644 "${dir}"/*.conf

  start_container "${prefix}-${case_name}-monerod" "${dir}/monerod.conf" \
    /usr/local/bin/monerod --non-interactive
  wait_for "$daemon_login" "$daemon_port" get_info
  python3 -I "$proxy_script" --listen "127.0.0.1:${proxy_port}" \
    --upstream "127.0.0.1:${daemon_port}" --daemon-login "$daemon_login" \
    --fault "$([[ "$fault" == control ]] && echo none || echo "$fault")" \
    --log "${dir}/proxy.jsonl" &
  proxy_pid=$!
  start_container "${prefix}-${case_name}-maker-wallet" "${dir}/maker-wallet.conf" \
    /usr/local/bin/monero-wallet-rpc
  start_container "${prefix}-${case_name}-observer-wallet" "${dir}/observer-wallet.conf" \
    /usr/local/bin/monero-wallet-rpc
  wait_for "$maker_login" "$maker_port" get_version
  wait_for "$observer_login" "$observer_port" get_version

  rpc "$maker_login" "$maker_port" create_wallet \
    '{"filename":"maker","password":"","language":"English"}' | jq -e '.error == null' >/dev/null
  rpc "$observer_login" "$observer_port" create_wallet \
    '{"filename":"miner","password":"","language":"English"}' | jq -e '.error == null' >/dev/null
  local maker_address miner_address
  maker_address="$(rpc "$maker_login" "$maker_port" get_address | jq -er '.result.address')"
  miner_address="$(rpc "$observer_login" "$observer_port" get_address | jq -er '.result.address')"
  mine() {
    rpc "$daemon_login" "$daemon_port" generateblocks \
      "$(jq -cn --arg address "$2" --argjson blocks "$1" \
        '{amount_of_blocks: $blocks, wallet_address: $address, starting_nonce: 0}')" |
      jq -e '.error == null and .result.status == "OK"' >/dev/null
  }
  # The Maker's unlocked coinbase outputs, then decoys and the unlock window.
  mine "$([[ "$funds" == two ]] && echo 3 || echo 1)" "$maker_address"
  mine 100 "$miner_address"
  rpc "$maker_login" "$maker_port" refresh | jq -e '.error == null' >/dev/null
  rpc "$maker_login" "$maker_port" get_balance >"${dir}/maker-balance-before.json"
  rpc "$maker_login" "$maker_port" incoming_transfers \
    '{"transfer_type":"available","account_index":0}' >"${dir}/maker-inputs-before.json"
  # The harness opens the role wallet itself, as the funding tool does.
  rpc "$maker_login" "$maker_port" close_wallet | jq -e '.error == null' >/dev/null

  LEZ_XMR_FAULT_DAEMON_URL="http://127.0.0.1:${daemon_port}" \
    LEZ_XMR_FAULT_WALLET_URL="http://127.0.0.1:${maker_port}" \
    LEZ_XMR_FAULT_DAEMON_LOGIN_FILE="$daemon_login" \
    LEZ_XMR_FAULT_WALLET_LOGIN_FILE="$maker_login" \
    LEZ_XMR_FAULT_WALLET=maker LEZ_XMR_FAULT_AMOUNT="$amount" \
    LEZ_XMR_FAULT_KEY_BYTE="$key_byte" \
    "$harness" >"${dir}/funding.json" 2>"${dir}/funding.stderr"
  cat "${dir}/funding.stderr" >&2

  # Whatever the funding said: the pool as it is, then mined.
  daemon_other "$daemon_login" "$daemon_port" /get_transaction_pool >"${dir}/pool-after-funding.json"
  mine 10 "$miner_address"
  daemon_other "$daemon_login" "$daemon_port" /get_transaction_pool_hashes >"${dir}/pool-after-mining.json"
  rpc "$maker_login" "$maker_port" open_wallet '{"filename":"maker","password":""}' >/dev/null 2>&1 || true
  rpc "$maker_login" "$maker_port" refresh >/dev/null
  rpc "$maker_login" "$maker_port" get_transfers \
    '{"out":true,"pending":true,"pool":true,"failed":true,"account_index":0}' >"${dir}/maker-transfers-after.json"
  rpc "$maker_login" "$maker_port" incoming_transfers \
    '{"transfer_type":"all","account_index":0,"verbose":true}' >"${dir}/maker-inputs-after.json"

  # The observer: a view-only wallet of the shared address counts payments.
  local shared_address shared_view_key
  shared_address="$(jq -er '.shared_address' "${dir}/funding.json")"
  shared_view_key="$(jq -er '.shared_view_key' "${dir}/funding.json")"
  rpc "$observer_login" "$observer_port" close_wallet >/dev/null
  rpc "$observer_login" "$observer_port" generate_from_keys \
    "$(jq -cn --arg address "$shared_address" --arg viewkey "$shared_view_key" \
      '{filename: "shared", address: $address, viewkey: $viewkey, password: "", restore_height: 0}')" |
    jq -e '.error == null' >/dev/null
  rpc "$observer_login" "$observer_port" refresh '{"start_height":0}' | jq -e '.error == null' >/dev/null
  rpc "$observer_login" "$observer_port" get_transfers \
    '{"in":true,"pool":true,"account_index":0}' >"${dir}/shared-transfers.json"

  local verdict
  verdict="$(jq -cn \
    --arg case "$case_name" --arg fault "$fault" --arg funds "$funds" \
    --argjson amount "$amount" \
    --slurpfile funding "${dir}/funding.json" \
    --slurpfile proxy "${dir}/proxy.jsonl" \
    --slurpfile pool "${dir}/pool-after-funding.json" \
    --slurpfile shared "${dir}/shared-transfers.json" '
    ($funding[0]) as $f
    | [$proxy[] | select(.path == "/sendrawtransaction")] as $sends
    | [$sends[] | select(.wallet_got == "close" or .wallet_got == "http500")] as $faulted
    | [$shared[0].result.in // [] | .[] | select(.amount == $amount)] as $payments
    | {
        case: $case, fault: $fault, funds: $funds,
        classification: $f.classification, transaction: $f.transaction,
        error: $f.error, elapsed_ms: $f.elapsed_ms,
        actor_funding: $f.actor_funding, actor_status: $f.actor_status,
        sendrawtransaction: [$sends[] | {status: .daemon_answer.status, wallet_got,
          pool_after_daemon_answer}],
        fault_injected_after_acceptance: (($faulted | length) == 1
          and $faulted[0].daemon_answer.status == "OK"
          and ($faulted[0].pool_after_daemon_answer | length) >= 1),
        pool_after_funding: [$pool[0].transactions // [] | .[] | .id_hash],
        confirmed_payments: ($payments | length),
        payment_txids: [$payments[] | .txid]
      }
    | .passed = (
        .confirmed_payments <= 1
        and (.classification != "not_sent" or .confirmed_payments == 0)
        and (.classification != "funded"
             or (.confirmed_payments == 1 and .payment_txids == [.transaction]))
        and (if $fault == "control" then .classification == "funded"
             else .fault_injected_after_acceptance and .classification == "in_doubt"
               and .confirmed_payments == 1 end))')"
  printf '%s\n' "$verdict" | tee -a "$results"
  for container in "${prefix}-${case_name}-monerod" "${prefix}-${case_name}-maker-wallet"; do
    docker logs "$container" >"${dir}/${container##*-"${case_name}"-}.log" 2>&1 || true
  done
  stop_case
  rm -rf -- "${dir}/credentials" "${dir}"/*.conf
  jq -e '.passed' <<<"$verdict" >/dev/null
}

failed=0
key_byte=1
for case_name in $cases; do
  run_case "$case_name" "$key_byte" || failed=1
  key_byte=$((key_byte + 1))
done
if [[ "$failed" != "0" ]]; then
  echo "Monero funding fault E2E failed; see ${results}" >&2
  exit 1
fi
echo "Monero funding fault E2E passed: ${results}"
