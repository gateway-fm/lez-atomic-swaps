#!/usr/bin/env bash
# Generates the runtime config tree for the local LEZ v0.4.1 devnet + Bitcoin
# regtest stack: the Bedrock node's settings and each new chain's genesis, the
# sequencer's and the indexer's configs with the genesis allocations, the
# Bitcoin, Zcash and Monero settings, and runtime.env.
set -euo pipefail

DEPLOY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly DEPLOY_ROOT
# shellcheck source=host.sh
source "$DEPLOY_ROOT/scripts/host.sh"
# In a release bundle, the images its release.env names (the Taker image for
# zebra's miner address, the LEZ network image for the Bedrock genesis), also when this
# runs on its own or from node-e2e.py rather than from start.sh or up.sh (#190).
# shellcheck source=release-env.sh
source "$DEPLOY_ROOT/scripts/release-env.sh"
RUNTIME="${1:-$DEPLOY_ROOT/runtime}"
readonly RUNTIME
readonly LEZ_SOURCE="$DEPLOY_ROOT/assets/lez-source"

readonly channel_id="b6adb2d238911395adde0b2f40b880ec03ffd1a3a8d97e7df8cacadf08873748"
# Every account the genesis funds is named by its identity in the market root
# (LEZ_MARKET_ROOT/identities, or LEZ_WALLET_IDENTITIES): <wallet>.json holds
# the account's `initial_key`, the 66 hex digits of its nonce-0 key state
# (builder/genesis-identity prints it from the account's secret). A LEZ v0.4.1
# genesis funds a public account by that key (supply_account
# recipient.identified.key): it derives the account id from it and installs
# the key, so the account can sign its first transaction. An identity without
# one was minted for another LEZ release and stops this script; a wallet whose
# identity file is missing is not funded.
wallet_initial_key() { # wallet_initial_key <wallet>: prints the key, or nothing when there is no identity
  local identity="${LEZ_WALLET_IDENTITIES:-}/$1.json" key
  [[ -n "${LEZ_WALLET_IDENTITIES:-}" && -f "$identity" ]] || return 0
  key="$(jq -r '.initial_key // empty' "$identity")"
  [[ "$key" =~ ^[0-9a-f]{66}$ ]] || {
    echo "$identity names no initial_key (66 hex digits): it was minted for another LEZ release; mint the identities again (from-scratch.sh --only build:identities)" >&2
    return 1
  }
  echo "$key"
}
# Native balance of every funded account: 10^12. Every LEZ v0.4.1 transaction
# pays a fee: its reserve is gas_limit x the execution base fee (8 a unit at
# least) plus its bytes x the storage base fee, and a reverted transaction is
# charged its whole gas limit. At a gas limit of 100 000 and 64 a unit that is
# 6.4 x 10^6 a transaction, so 10^12 pays for more than 150 000 of them: a
# whole scenario matrix on one chain, beside the amounts the swaps move.
readonly genesis_allocation=1000000000000
genesis_actions="[]"
# LEZ_BOOTSTRAP_DEFER_FUNDING names wallets (separated by spaces) the genesis
# funds with nothing: their accounts hold nothing on the new chain, which is how the
# LEZ depositor's balance refusal is shown on a devnet, until the market
# bootstrap runs again without them named and funder-01 pays each its
# allocation (market-bootstrap.sh). What the chain's genesis deferred is
# recorded in runtime.env as LEZ_GENESIS_DEFERRED_FUNDING (another name: the
# harness exports runtime.env, and the bootstrap must not read the record as
# an instruction to keep deferring), its names separated by commas (bash
# sources runtime.env: a space would end the value), and dropped with the chain.
defer_funding="${LEZ_BOOTSTRAP_DEFER_FUNDING-}"
# (a standing chain keeps what its genesis deferred, whatever this run is given)
if [[ -s "$RUNTIME/runtime.env" ]] && grep -q '^LEZ_GENESIS_TIME=' "$RUNTIME/runtime.env"; then
  defer_funding="$(sed -n 's/^LEZ_GENESIS_DEFERRED_FUNDING=//p' "$RUNTIME/runtime.env" | head -1 | tr ',' ' ')"
fi
defer_pattern='^[a-z0-9 -]*$'
[[ "$defer_funding" =~ $defer_pattern ]] || { echo "LEZ_BOOTSTRAP_DEFER_FUNDING must name wallets separated by spaces" >&2; exit 1; }
fund_wallets() { # fund_wallets <wallet>...: a supply_account for each that has an identity; sets funded_count
  local wallet key
  funded_count=0
  for wallet in "$@"; do
    key="$(wallet_initial_key "$wallet")" || exit 1
    [[ -n "$key" ]] || continue
    if [[ " $defer_funding " == *" $wallet "* ]]; then
      # The account is created all the same, with nothing: a LEZ v0.4.1 public
      # account comes into being with its initial key (supply_account names
      # it), and a native transfer to an account that does not exist reverts
      # ("wallet FFI error 26", WouldRevert), so funder-01 could not pay it.
      echo "$wallet: funded with nothing at genesis (LEZ_BOOTSTRAP_DEFER_FUNDING)"
      genesis_actions="$(jq -c --arg key "$key" '. + [{"supply_account": {"recipient": {"identified": {"key": $key}}, "balance": 0}}]' <<<"$genesis_actions")"
      continue
    fi
    genesis_actions="$(jq -c --arg key "$key" --argjson balance "$genesis_allocation" \
      '. + [{"supply_account": {"recipient": {"identified": {"key": $key}}, "balance": $balance}}]' <<<"$genesis_actions")"
    funded_count=$(( funded_count + 1 ))
  done
}
# The four persistent settlement wallets: the Nodes of lane 1 settle as
# maker-munich-01 and taker-zurich-01, lane 2 as maker-basel-02 and
# taker-limmat-02. Swaps run on a long-standing chain and these accounts
# accumulate real balances across swaps, the local analog of funded wallets on
# a real network.
fund_wallets maker-munich-01 maker-basel-02 taker-zurich-01 taker-limmat-02
readonly wallets_funded="$funded_count"
(( wallets_funded + $(wc -w <<<"$defer_funding") >= 4 )) || echo "warning: $wallets_funded of the 4 market wallets have an identity (LEZ_WALLET_IDENTITIES=${LEZ_WALLET_IDENTITIES:-}); the genesis funds only those" >&2
readonly wallet_maker_allocation="$genesis_allocation"
readonly wallet_taker_allocation="$genesis_allocation"
# The account that pays for the escrow program's deployment (the market
# bootstrap), never a role's or a wallet's account.
fund_wallets escrow-deployer-01
readonly deployer_allocation=$(( funded_count * genesis_allocation ))
# funder-01 pays a wallet the genesis left out its allocation later (the market
# bootstrap): ten allocations, enough for every market and lane wallet a
# regression defers on one chain.
readonly funder_allocation=$(( 10 * genesis_allocation ))
funder_key="$(wallet_initial_key funder-01)" || exit 1
if [[ -n "$funder_key" ]]; then
  genesis_actions="$(jq -c --arg key "$funder_key" --argjson balance "$funder_allocation" \
    '. + [{"supply_account": {"recipient": {"identified": {"key": $key}}, "balance": $balance}}]' <<<"$genesis_actions")"
fi
# The finality heartbeat's two accounts (sender, recipient): funded only when
# both identities exist in the market root (from-scratch.sh / start.sh mint
# them). LEZ_HEARTBEAT_SECONDS (0 disables the service) and
# LEZ_HEARTBEAT_STALL_SECONDS reach up.sh and the service through runtime.env.
heartbeat_allocation=0
if [[ -n "$(wallet_initial_key heartbeat-pulse-01)" && -n "$(wallet_initial_key heartbeat-echo-02)" ]]; then
  fund_wallets heartbeat-pulse-01 heartbeat-echo-02
  heartbeat_allocation="$genesis_allocation"
fi
readonly heartbeat_allocation
# Regression lanes 3..9 (scripts/lane.sh) settle as wallets of their own,
# maker-laneNN and taker-laneNN, funded like the market wallets once their
# identities exist (scripts/lanes.sh mint); lane 2 uses basel/limmat above.
lane_wallets=()
for lane in 3 4 5 6 7 8 9; do
  lane_wallets+=("$(printf 'maker-lane%02d' "$lane")" "$(printf 'taker-lane%02d' "$lane")")
done
fund_wallets "${lane_wallets[@]}"
readonly genesis_actions
[[ "$(jq '[.[].supply_account.recipient.identified.key] | unique | length' <<<"$genesis_actions")" == "$(jq length <<<"$genesis_actions")" ]] ||
  { echo "two identities in ${LEZ_WALLET_IDENTITIES:-} name the same initial key" >&2; exit 1; }
heartbeat_seconds="${LEZ_HEARTBEAT_SECONDS:-20}"
heartbeat_stall_seconds="${LEZ_HEARTBEAT_STALL_SECONDS:-60}"
[[ "$heartbeat_seconds" =~ ^[0-9]+$ && "$heartbeat_stall_seconds" =~ ^[0-9]+$ ]] || { echo "LEZ_HEARTBEAT_SECONDS and LEZ_HEARTBEAT_STALL_SECONDS must be integers" >&2; exit 1; }
# Monero on every lane (LEZ_MONERO=1: compose profile "monero", role_files
# below), kept across reruns like the timing profile; off unless asked for.
monero="${LEZ_MONERO:-}"
[[ -n "$monero" || ! -s "$RUNTIME/runtime.env" ]] || monero="$(sed -n 's/^LEZ_MONERO=//p' "$RUNTIME/runtime.env" | head -1)"
monero="${monero:-0}"
[[ "$monero" =~ ^[01]$ ]] || { echo "LEZ_MONERO must be 0 or 1" >&2; exit 1; }
# The Monero network of the Nodes' swaps (LEZ_MONERO_NETWORK, kept like
# LEZ_MONERO): regtest, the lane's own offline chain, or stagenet, public
# Monero Stagenet through the operator's own monerod and two wallet-rpcs
# (docs/monero-stagenet-guide.md). On Stagenet no lane chain is started: the
# Nodes' logins come from LEZ_XMR_STAGENET_LOGINS (monerod.login,
# maker-wallet-rpc.login, taker-wallet-rpc.login, each user:password), and
# compose.stagenet.yaml forwards to the hosts it names. Mainnet and testnet
# are refused.
monero_network="${LEZ_MONERO_NETWORK:-}"
[[ -n "$monero_network" || ! -s "$RUNTIME/runtime.env" ]] || monero_network="$(sed -n 's/^LEZ_MONERO_NETWORK=//p' "$RUNTIME/runtime.env" | head -1)"
monero_network="${monero_network:-regtest}"
case "$monero_network" in
  regtest) ;;
  stagenet)
    [[ "$monero" == 1 ]] || { echo "LEZ_MONERO_NETWORK=stagenet needs LEZ_MONERO=1" >&2; exit 1; }
    [[ "${LEZ_LANE:-1}" == 1 ]] || { echo "Monero Stagenet runs on lane 1 only" >&2; exit 1; } ;;
  mainnet|testnet) echo "LEZ_MONERO_NETWORK=$monero_network: Monero mainnet and testnet are refused; regtest or stagenet" >&2; exit 1 ;;
  *) echo "LEZ_MONERO_NETWORK must be regtest or stagenet" >&2; exit 1 ;;
esac

# The stack this runtime belongs to (scripts/lane.sh derives its names and
# ports): a prefix or port offset other than the default is recorded in
# runtime.env, so every script run from this deploy directory acts on this
# stack, and a runtime made for one stack never serves another.
stack_prefix=lez; stack_offset=0
if [[ -f "$RUNTIME/runtime.env" ]]; then
  stack_prefix="$(sed -n 's/^LEZ_STACK_PREFIX=//p' "$RUNTIME/runtime.env" | head -1)"; stack_prefix="${stack_prefix:-lez}"
  stack_offset="$(sed -n 's/^LEZ_STACK_PORT_OFFSET=//p' "$RUNTIME/runtime.env" | head -1)"; stack_offset="${stack_offset:-0}"
fi
if [[ -n "${LEZ_STACK_PREFIX:-}" && "$LEZ_STACK_PREFIX" != "$stack_prefix" && -f "$RUNTIME/runtime.env" ]]; then
  echo "$RUNTIME belongs to the stack '$stack_prefix', not '$LEZ_STACK_PREFIX': a second stack runs from a deploy directory of its own" >&2
  exit 1
fi
stack_prefix="${LEZ_STACK_PREFIX:-$stack_prefix}"; stack_offset="${LEZ_STACK_PORT_OFFSET:-$stack_offset}"
[[ "$stack_prefix" =~ ^[a-z][a-z0-9]*(-[a-z0-9]+)*$ && "$stack_offset" =~ ^(0|[1-9][0-9]{0,4})$ ]] ||
  { echo "invalid LEZ_STACK_PREFIX or LEZ_STACK_PORT_OFFSET" >&2; exit 1; }
stack_lines=()
[[ "$stack_prefix" == lez ]] || stack_lines+=("LEZ_STACK_PREFIX=$stack_prefix")
[[ "$stack_offset" == 0 ]] || stack_lines+=("LEZ_STACK_PORT_OFFSET=$stack_offset")

# Preserve the selected volume namespace on ordinary restarts too; another
# stack's volumes are named after its prefix.
volume_prefix="${LEZ_VOLUME_PREFIX:-}"
if [[ -z "$volume_prefix" && -f "$RUNTIME/runtime.env" ]]; then
  volume_prefix="$(sed -n 's/^LEZ_VOLUME_PREFIX=//p' "$RUNTIME/runtime.env" | head -1)"
fi
volume_prefix="${volume_prefix:-$stack_prefix}"
[[ "$volume_prefix" =~ ^[a-zA-Z0-9][a-zA-Z0-9_.-]*$ ]] || { echo "invalid LEZ_VOLUME_PREFIX" >&2; exit 1; }

umask 077

# --- maker/taker runtime ----------------------------------------------------
# role_files <dir> <maker wallet> <taker wallet> <label>: the two Nodes' identities and
# keys under <dir>/lez/<role> and their Zebra's config under <dir>/zebra: the
# stack's own in runtime/, a regression lane's in runtime/lanes/<k>
# (scripts/lane.sh).
role_files() {
  local dir="$1" label="$4" pair role wallet
  identities_root="${LEZ_WALLET_IDENTITIES:-$market_root/identities}"
  # The role keys reach the Nodes (uid 4713) through a bind mount, which keeps host
  # ownership. On Linux the role container also carries the host user's group
  # (compose.yaml group_add, LEZ_HOST_GID), so the copies are group-readable only;
  # Docker Desktop on macOS shares files under its own access rules, so there they
  # stay world-readable (README, devnet caveat).
  if [[ "$(uname -s)" == Linux ]]; then key_mode=0640 key_dir_mode=0750; else key_mode=0644 key_dir_mode=0755; fi
  for pair in "maker:$2" "taker:$3"; do
    role="${pair%%:*}"; wallet="${pair##*:}"
    mkdir -p "$dir/lez/$role"
    chmod "$key_dir_mode" "$dir/lez/$role"
    if [[ -n "$identities_root" && -f "$identities_root/$wallet/lez-signer.key" ]]; then
      cp "$identities_root/$wallet/lez-signer.key" "$dir/lez/$role/lez-signer.key"
      cp "$identities_root/$wallet/identity.json" "$dir/lez/$role/identity.json"
    else
      echo "warning: $wallet identity unavailable; $role Node runs without the Bitcoin lifecycle" >&2
    fi
    # The entrypoint copies these owner-private into the Node's state volume.
    chmod "$key_mode" "$dir/lez/$role"/* 2>/dev/null || true
  done
  # Each role's Zcash key, minted once beside its LEZ identity and kept across
  # reruns: the Maker's is also its Delivery signing key (the entrypoint installs
  # it; a Zcash agreement binds Delivery identity, Chat key and Zcash key into one
  # key) and zebra mines to its transparent address, so the Maker owns the
  # coinbase outputs it funds Zcash from; the Taker's key funds Zcash in
  # TakerSellsForeign (node-e2e.py pays it from the Maker's before such a take).
  # The devnet supplies both keys, as an operator may, although each launcher
  # creates its own where none is supplied (node-entrypoint.sh): the Maker's
  # has to exist before zebra's settings are rendered below (its address is
  # zebra's miner address), and scripts/run-maker-node-systemd-vm.sh installs
  # lane 1's two keys from here as the systemd Nodes' credentials and reads
  # the Taker's address from its file.
  # Nothing here is a constant: a fresh runtime mints fresh keys. The address
  # comes from zec-local-poc-identity, staged on the host by from-scratch.sh
  # --only rust or, once the stage is gone, run from the Taker image.
  zcash_transparent_address() { # zcash_transparent_address <owner-private key file>
    local key="$1" tool="$DEPLOY_ROOT/images/taker-node/zec-local-poc-identity" identity
    if [[ -x "$tool" && "$(uname -s)" == Linux ]]; then
      identity="$("$tool" --zcash-key-file "$key")"
    elif [[ -x "$tool" ]]; then
      # The staged tool is a Linux binary: macOS runs it in the Node images'
      # base (Docker Desktop), before any Taker image exists.
      identity="$(docker run --rm --network none --user "$(id -u):$(id -g)" -v "$tool:/zec-local-poc-identity:ro" \
        -v "$key:/in/zcash.key:ro" --entrypoint /zec-local-poc-identity debian:bookworm-slim \
        --zcash-key-file /in/zcash.key </dev/null)"
    else
      identity="$(docker run --rm --user "$(id -u):$(id -g)" -v "$key:/in/zcash.key:ro" \
        --entrypoint zec-local-poc-identity "${LEZ_IMAGE_PREFIX:-lez}-taker-node:${LEZ_IMAGE_TAG:-local}" \
        --zcash-key-file /in/zcash.key </dev/null)"
    fi || { echo "zec-local-poc-identity failed: stage it (from-scratch.sh --only rust) or build the Taker image first" >&2; return 1; }
    python3 -c 'import json, sys; print(json.load(sys.stdin)["transparent_address"])' <<<"$identity"
  }
  for role in maker taker; do
    if [[ ! -s "$dir/lez/$role/zcash.key" ]]; then
      (umask 077; openssl rand -hex 32 >"$dir/lez/$role/zcash.key")
      echo "minted the $role Zcash key: $label/lez/$role/zcash.key"
    fi
  done
  # The identity tool reads owner-private files only; the mounted copy is
  # readable by the Node like lez-signer.key (the entrypoint re-installs it 0600),
  # so derive from a private copy under runtime/secrets.
  # (an absolute path: the identity tool refuses a relative key path, and up.sh
  # passes the runtime directory as a relative one)
  # Without the tool (neither staged nor in a built Taker image, e.g. a checkout
  # that has not built anything yet) the ZEC lane cannot run, like a missing LEZ
  # identity above: zebra keeps the template's miner address and says so. A tool
  # that is present but fails stops the script.
  zec_identity_tool_available() {
    [[ -x "$DEPLOY_ROOT/images/taker-node/zec-local-poc-identity" ]] && return 0
    command -v docker >/dev/null 2>&1 &&
      docker image inspect "${LEZ_IMAGE_PREFIX:-lez}-taker-node:${LEZ_IMAGE_TAG:-local}" >/dev/null 2>&1
  }
  chmod "$key_mode" "$dir/lez/maker/zcash.key" "$dir/lez/taker/zcash.key"
  mkdir -p "$dir/zebra"
  if zec_identity_tool_available; then
    maker_zcash_private="$(mktemp "$(cd "$RUNTIME" && pwd -P)/secrets/zcash-key.XXXXXX")"
    trap 'rm -f "$maker_zcash_private"' EXIT
    install -m 0600 "$dir/lez/maker/zcash.key" "$maker_zcash_private"
    zebra_miner_address="$(zcash_transparent_address "$maker_zcash_private")" || exit 1
    rm -f "$maker_zcash_private"
    trap - EXIT
    sed "s|__LEZ_MAKER_ZCASH_ADDRESS__|$zebra_miner_address|" "$DEPLOY_ROOT/assets/zebra/zebrad-module.json" >"$dir/zebra/zebrad-module.json"
    echo "zebra mines to the Maker's Zcash key ($zebra_miner_address): $label/zebra/zebrad-module.json"
  else
    cp "$DEPLOY_ROOT/assets/zebra/zebrad-module.json" "$dir/zebra/zebrad-module.json"
    echo "warning: zec-local-poc-identity unavailable (stage it with from-scratch.sh --only rust or build the Taker image); zebra keeps the template miner address and the ZEC lane cannot run" >&2
  fi
  # The settings the zebra service's Zcash Node desk hands zebrad_module
  # (compose.yaml: LEZ_ZEBRA_CONFIG); an earlier stack's zebrad.toml goes.
  rm -f "$dir/zebra/zebrad.toml"
  chmod 0644 "$dir/zebra/zebrad-module.json"
  # Monero (LEZ_MONERO=1): the lane's monerod and its funding, Maker and Taker
  # wallet-rpc each take a Digest RPC login, minted once under <dir>/monero and
  # kept across reruns, and their configs carry them (0644 like bitcoin.conf:
  # the containers read them as uid 65532; regtest only). Each role's Node gets
  # monerod's login and its own wallet-rpc's beside its identity
  # (node-entrypoint.sh: a Node without them has no Monero route); with Monero
  # off they are taken away again.
  local name
  if [[ "$monero" == 1 && "$monero_network" == stagenet ]]; then
    local logins="${LEZ_XMR_STAGENET_LOGINS:?LEZ_MONERO_NETWORK=stagenet needs LEZ_XMR_STAGENET_LOGINS, the directory of monerod.login, maker-wallet-rpc.login and taker-wallet-rpc.login}"
    for role in maker taker; do
      [[ -s "$logins/monerod.login" && -s "$logins/$role-wallet-rpc.login" ]] ||
        { echo "LEZ_XMR_STAGENET_LOGINS ($logins) lacks monerod.login or $role-wallet-rpc.login" >&2; exit 1; }
      install -m "$key_mode" "$logins/monerod.login" "$dir/lez/$role/monerod.login"
      install -m "$key_mode" "$logins/$role-wallet-rpc.login" "$dir/lez/$role/monero-wallet-rpc.login"
    done
    echo "Monero: Stagenet, the operator's logins from $logins"
  elif [[ "$monero" == 1 ]]; then
    mkdir -p "$dir/monero"
    for name in daemon funding maker taker; do
      [[ -s "$dir/monero/$name.login" ]] || printf '%s:%s\n' "$name" "$(openssl rand -hex 16)" >"$dir/monero/$name.login"
    done
    # (the settings of the isolated lane, scripts/run-monero-e2e.sh; and
    # keep-fakechain: a regtest monerod deletes its chain when it starts
    # without it, so a restarted monerod would start a new one under the
    # wallets and the swaps)
    printf '%s\n' regtest=1 keep-fakechain=1 offline=1 fixed-difficulty=1 data-dir=/var/lib/monero \
      p2p-bind-ip=127.0.0.1 p2p-bind-port=18080 rpc-bind-ip=0.0.0.0 rpc-bind-port=18081 confirm-external-bind=1 \
      "rpc-login=$(cat "$dir/monero/daemon.login")" rpc-ssl=disabled no-zmq=1 disable-dns-checkpoints=1 \
      check-updates=disabled no-igd=1 max-concurrency=1 log-file=/dev/stdout log-level=1 >"$dir/monero/monerod.conf"
    for name in funding maker taker; do
      printf '%s\n' wallet-dir=/var/lib/monero-wallet rpc-bind-ip=0.0.0.0 rpc-bind-port=18083 confirm-external-bind=1 \
        "rpc-login=$(cat "$dir/monero/$name.login")" rpc-ssl=disabled daemon-address=monerod:18081 \
        "daemon-login=$(cat "$dir/monero/daemon.login")" daemon-ssl=disabled trusted-daemon=1 \
        allow-mismatched-daemon-version=1 no-initial-sync=1 non-interactive=1 max-concurrency=1 \
        log-file=/dev/stdout log-level=1 >"$dir/monero/wallet-$name.conf"
    done
    chmod 0644 "$dir/monero/"*.conf
    for role in maker taker; do
      cp "$dir/monero/daemon.login" "$dir/lez/$role/monerod.login"
      cp "$dir/monero/$role.login" "$dir/lez/$role/monero-wallet-rpc.login"
      chmod "$key_mode" "$dir/lez/$role/monerod.login" "$dir/lez/$role/monero-wallet-rpc.login"
    done
    echo "Monero: $label/monero (monerod and the funding, Maker and Taker wallet-rpc)"
  else
    rm -f "$dir"/lez/{maker,taker}/{monerod,monero-wallet-rpc}.login
  fi
}

# A regression lane (LEZ_LANE >= 2, scripts/lane.sh) renders its own role files
# only: its wallets' identities, its Zcash keys and its Zebra's miner address,
# under runtime/lanes/<k>. Everything else stays lane 1's.
if [[ "${LEZ_LANE:-1}" != 1 ]]; then
  # shellcheck source=lane.sh
  source "$DEPLOY_ROOT/scripts/lane.sh"
  [[ -s "$RUNTIME/runtime.env" ]] || { echo "lane $LEZ_LANE needs lane 1's runtime first (gen-config.sh runtime)" >&2; exit 1; }
  market_root="$(sed -n 's/^LEZ_MARKET_ROOT=//p' "$RUNTIME/runtime.env" | head -1)"
  [[ -n "$market_root" && -d "$market_root" ]] || { echo "lane $LEZ_LANE: runtime.env names no market root" >&2; exit 1; }
  lane_dir="$RUNTIME/lanes/$LEZ_LANE"
  mkdir -p "$lane_dir"
  role_files "$lane_dir" "$LEZ_LANE_MAKER_WALLET" "$LEZ_LANE_TAKER_WALLET" "runtime/lanes/$LEZ_LANE"
  echo "lane $LEZ_LANE generated at $lane_dir ($LEZ_LANE_MAKER_WALLET, $LEZ_LANE_TAKER_WALLET)"
  exit 0
fi

echo "runtime root: $RUNTIME"
# The LEZ network and the sequencer run as the host user (compose.yaml), so
# their state directories are the host user's own.
mkdir -p "$RUNTIME"/{config,bedrock,indexer,sequencer,sockets,btc,secrets}

# The proof view and the explorer's evidence index start from the certified
# sample until export-node-evidence.py publishes a swap the Nodes settled.
mkdir -p "$RUNTIME/evidence"
if [[ ! -s "$RUNTIME/m3-btc-ui-evidence.json" ]]; then
  cp "$DEPLOY_ROOT/assets/certified-evidence-m5arm-08180005-ui.json" \
    "$RUNTIME/m3-btc-ui-evidence.json"
  chmod 0666 "$RUNTIME/m3-btc-ui-evidence.json"
fi
[[ -s "$RUNTIME/evidence/certified-m5arm-08180005.json" ]] \
  || cp "$DEPLOY_ROOT/assets/certified-evidence-m5arm-08180005-ui.json" "$RUNTIME/evidence/certified-m5arm-08180005.json"
chmod 0644 "$RUNTIME/evidence/"*.json  # the explorer reads them as another uid
chmod 0666 "$RUNTIME/m3-btc-ui-evidence.json"
jq -e '
  .kind == "m3_btc_ui_evidence"
  and .result == "passed"
  and .terminal == {phase:"completed",revision:4}
  and (.effects | length) == 5
  and .private_material_disclosed == false
' "$RUNTIME/m3-btc-ui-evidence.json" >/dev/null

# --- LEZ: deployment settings ------------------------------------------------
# The timing profile is kept across reruns (read here, before the old file is
# replaced): a rerun without LEZ_TIMING_PROFILE must not silently move the
# Nodes back to `local`. So is the Bitcoin actors' trace (LEZ_BTC_ACTOR_TRACE),
# on unless set to 0: one line per effect decision, about 3 KB in eight swaps
# of each Node's log, and the only account of why an actor refused a step.
previous_timing_profile=""
previous_actor_trace=""
previous_lez_timing=()
if [[ -s "$RUNTIME/runtime.env" ]]; then
  previous_timing_profile="$(sed -n 's/^LEZ_TIMING_PROFILE=//p' "$RUNTIME/runtime.env" | head -1)"
  previous_actor_trace="$(sed -n 's/^LEZ_BTC_ACTOR_TRACE=//p' "$RUNTIME/runtime.env" | head -1)"
  for key in LEZ_LEZ_BLOCK_SECONDS LEZ_LEZ_STEP_SECONDS LEZ_LEZ_STALL_SECONDS LEZ_BTC_BLOCK_SECONDS; do
    previous_lez_timing+=("$(sed -n "s/^$key=//p" "$RUNTIME/runtime.env" | head -1)")
  done
fi

# --- Bedrock: node settings and the chain's genesis ---------------------------
# The Bedrock node (logos-blockchain 0.4.0, the release LEZ v0.4.1 is
# built against) takes two files: its own settings (keys, wallet, API), and the
# deployment settings every node of a chain shares (consensus parameters and
# the genesis block). Both come from the files LEZ v0.4.1 ships for its own
# local Bedrock (assets/lez-source/bedrock), with the devnet's changes:
#
# node-config.yaml: the HTTP API answers under the names the stack calls it by
# (the Compose alias `bedrock`; upstream allows only its own Compose service
# name, and the node refuses any other Host header).
#
# deployment-settings.yaml: upstream's consensus parameters (its `eras`) with
# - one-second slots (slot_duration_in_seconds, upstream 4; whole seconds only)
#   and finality depth 2 (security_param, upstream 3). Bedrock's last
#   irreversible block then trails its tip by two blocks, and the LEZ indexer
#   serves a LEZ block once the Bedrock block carrying it is irreversible. 1 is
#   refused: Cryptarchia's s_gen (k / 4f, f = 1/2) is then 0;
# and a genesis block of the devnet's own, made for each new chain:
# - its genesis time is when the chain is made. Bedrock counts slots from it,
#   and the LEZ indexer's cold start reads every slot from 0 to the last
#   irreversible one before it serves the first LEZ block;
# - the block producer (the node's leader key 2e03..) holds 8 notes of 10^12
#   and the node's SDP key ed26.. holds 40: the sequencer pays its inscriptions
#   from those 40 (SEQUENCER_FUNDING_PUBLIC_KEY, compose.yaml) and never
#   spends a note the leader needs to win a slot with;
# - the service provider declaration, the consensus-excluded key and the
#   reward pool are upstream's.
# The genesis block (its body root, the declaration's locked note id) depends
# on all of these, so it is computed, by upstream's own genesis ceremony
# (logos-blockchain-tools-genesis, built from the node's release tag:
# from-scratch.sh --only build:bedrock-tools): for a new chain, one whose
# genesis time runtime.env does not record yet (LEZ_GENESIS_TIME; up.sh
# --fresh-lez drops it with the old chain). A later run keeps the chain's
# deployment settings as they are, and renders them again from the recorded
# time only when the file is gone.
readonly bedrock_source="$LEZ_SOURCE/bedrock"
readonly bedrock_api_hosts="bedrock"
readonly devnet_slot_seconds=1
readonly devnet_security_param=2
readonly devnet_note_value=1000000000000
readonly devnet_leader_notes=8
readonly devnet_sequencer_notes=40
# Public keys and ids of LEZ's own local Bedrock (bedrock/node-config.yaml and
# the genesis of bedrock/deployment-settings.yaml there), not secrets: the
# node's leader key, its SDP key, the service provider's declaration and the
# consensus-excluded key. Checked below against the files they come from.
readonly leader_note_owner=2e03b2eff5a45478e7e79668d2a146cf2c5c7925bce927f2b1c67f2ab4fc0d26
readonly sequencer_note_owner=ed266e6e887b9b97059dc1aa1b7b2e19b934291753c6336a163fe4ebaa28e717
readonly provider_id=59c662860b737f4e2515599adb3434856db8070b373a449ff66955ad3da6b473
readonly provider_zk_id=6b2bcd3029fba573cff0c332dc4de7430faf5e261383d693d8dbb5b97665660a
readonly provider_stake=100000
readonly provider_locator=/ip4/65.109.51.37/udp/3400/quic-v1
readonly excluded_zk_id=c2a6a4a0981d5bdcf8ddeb8d7934fd8c5510efeb1053f613b45871670b6f7b19
readonly excluded_funds=18446744073709551615
readonly pow_reward_pool=1000000000
upstream_has() { # upstream_has <file> <fixed string>...
  local file="$1" needle; shift
  for needle in "$@"; do
    grep -qF -- "$needle" "$bedrock_source/$file" ||
      { echo "assets/lez-source/bedrock/$file is not the upstream file the devnet's Bedrock settings were written for (no '$needle')" >&2; exit 1; }
  done
}
upstream_has node-config.yaml "funding_pk: \"$leader_note_owner\"" "funding_pk: $sequencer_note_owner" \
  "$leader_note_owner: !Zk" "$sequencer_note_owner: !Zk"
upstream_has deployment-settings.yaml "provider_id: '$provider_id'" "zk_id: '$provider_zk_id'" "- $provider_locator" \
  "pk: $excluded_zk_id" "value: $excluded_funds" "pk: '$provider_zk_id'"
[[ "$(grep -c '^    allowed_hosts: \[logos-blockchain-node-0\]$' "$bedrock_source/node-config.yaml")" == 1 ]] ||
  { echo "assets/lez-source/bedrock/node-config.yaml is not the upstream file the devnet's Bedrock settings were written for (allowed_hosts)" >&2; exit 1; }
sed "s/^    allowed_hosts: \[logos-blockchain-node-0\]$/    allowed_hosts: [$bedrock_api_hosts]/" \
  "$bedrock_source/node-config.yaml" >"$RUNTIME/config/node-config.yaml"

# The LEZ genesis salt (sequencer_config.json genesis.salt, 32 bytes) is made
# with the chain too: LEZ v0.4.1 derives the chain's zone, which every
# signature is bound to, from the channel and the LEZ genesis block, and the
# salt gives each new chain on the devnet's fixed channel a genesis block, so
# a zone, of its own (a signature made for an earlier chain does not replay).
# It is recorded with the genesis time (LEZ_GENESIS_SALT) and dropped with it.
previous_genesis_time=""; previous_genesis_salt=""
if [[ -s "$RUNTIME/runtime.env" ]]; then
  previous_genesis_time="$(sed -n 's/^LEZ_GENESIS_TIME=//p' "$RUNTIME/runtime.env" | head -1)"
  previous_genesis_salt="$(sed -n 's/^LEZ_GENESIS_SALT=//p' "$RUNTIME/runtime.env" | head -1)"
fi
if [[ -n "$previous_genesis_time" ]]; then
  genesis_time="$previous_genesis_time"
  genesis_salt="$previous_genesis_salt"
elif [[ -n "$(ls -A "$RUNTIME/bedrock" 2>/dev/null)" ]]; then
  echo "runtime/bedrock holds a chain whose genesis time runtime.env does not record: start a new chain (scripts/up.sh --fresh-lez)" >&2
  exit 1
else
  genesis_time="$(date +%s)"
  genesis_salt="$(openssl rand -hex 32)"
  rm -f "$RUNTIME/config/deployment-settings.yaml"
fi
[[ "$genesis_time" =~ ^[1-9][0-9]{9}$ ]] || { echo "runtime.env's LEZ_GENESIS_TIME is not a unix time in seconds: '$genesis_time'" >&2; exit 1; }
[[ "$genesis_salt" =~ ^[0-9a-f]{64}$ ]] ||
  { echo "runtime.env records the chain's genesis time but no LEZ_GENESIS_SALT (a chain made for another LEZ release): start a new chain (scripts/up.sh --fresh-lez)" >&2; exit 1; }
readonly genesis_time genesis_salt

# The genesis ceremony, with the directory of its input files as its working
# directory. LEZ_BEDROCK_GENESIS_TOOL names a logos-blockchain-tools-genesis
# this host can run; otherwise it runs in a container: the tool from-scratch.sh
# staged (images/lez-network-module), in a pinned Debian (the distribution the
# release node is built for), before the LEZ network image is built, or else
# the LEZ network image itself (a release bundle has no staged tool).
network_image="${LEZ_IMAGE_PREFIX:-lez}-network-module:${LEZ_IMAGE_TAG:-local}"
readonly genesis_tool_base="debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0"
genesis_ceremony() { # genesis_ceremony <directory> <ceremony arguments...>
  local dir="$1" staged="$DEPLOY_ROOT/images/lez-network-module/logos-blockchain-tools-genesis"; shift
  if [[ -n "${LEZ_BEDROCK_GENESIS_TOOL:-}" ]]; then
    (cd "$dir" && "$LEZ_BEDROCK_GENESIS_TOOL" ceremony "$@")
  elif [[ -x "$staged" ]]; then
    docker run --rm --network none --user "$(id -u):$(id -g)" -v "$staged:/logos-blockchain-tools-genesis:ro" \
      -v "$dir:/genesis" -w /genesis --entrypoint /logos-blockchain-tools-genesis "$genesis_tool_base" ceremony "$@" </dev/null
  elif command -v docker >/dev/null 2>&1 && docker image inspect "$network_image" >/dev/null 2>&1; then
    docker run --rm --network none --user "$(id -u):$(id -g)" -v "$dir:/genesis" -w /genesis \
      --entrypoint /usr/local/bin/logos-blockchain-tools-genesis "$network_image" ceremony "$@" </dev/null
  else
    echo "no Bedrock genesis tool: stage it (from-scratch.sh --only build:bedrock-tools, then --only stage), build or pull $network_image, or name one in LEZ_BEDROCK_GENESIS_TOOL" >&2
    return 1
  fi
}
if [[ ! -s "$RUNTIME/config/deployment-settings.yaml" ]]; then
  genesis_dir="$(cd "$RUNTIME" && pwd -P)/genesis"
  rm -rf "$genesis_dir"; mkdir -p "$genesis_dir"
  # the consensus parameters: upstream's eras, as the template the ceremony
  # completes (a mapping of eras keyed by the epoch each starts at)
  awk '/^eras:$/ { on = 1; next } /^[^ #]/ { on = 0 } on { sub(/^  /, ""); print }' \
    "$bedrock_source/deployment-settings.yaml" >"$genesis_dir/template.yaml"
  [[ "$(grep -c '^0: !V2$' "$genesis_dir/template.yaml")" == 1 \
     && "$(grep -c '^    security_param: 3$' "$genesis_dir/template.yaml")" == 1 \
     && "$(grep -c '^    slot_duration_in_seconds: 4$' "$genesis_dir/template.yaml")" == 1 ]] ||
    { echo "assets/lez-source/bedrock/deployment-settings.yaml is not the upstream file the devnet's Bedrock settings were written for (eras)" >&2; exit 1; }
  sed -i -e "s/^    security_param: 3$/    security_param: $devnet_security_param/" \
    -e "s/^    slot_duration_in_seconds: 4$/    slot_duration_in_seconds: $devnet_slot_seconds/" "$genesis_dir/template.yaml"
  {
    printf 'chain_id: "lez-devnet/%s"\n' "$genesis_time"
    printf 'genesis_time: "%s"\n' "$(date -u -d "@$genesis_time" +%FT%TZ 2>/dev/null || date -u -r "$genesis_time" +%FT%TZ)"
    printf 'entropy_sources:\n  - "0000000000000000000000000000000000000000000000000000000000000001"\n'
    printf 'pow_reward_pool: %s\n' "$pow_reward_pool"
  } >"$genesis_dir/inscribe.yaml"
  {
    for _ in $(seq 1 "$devnet_leader_notes"); do printf -- '- zk_id: %s\n  stake: %s\n' "$leader_note_owner" "$devnet_note_value"; done
    printf -- '- zk_id: %s\n  stake: %s\n' "$provider_zk_id" "$provider_stake"
    for _ in $(seq 1 "$devnet_sequencer_notes"); do printf -- '- zk_id: %s\n  stake: %s\n' "$sequencer_note_owner" "$devnet_note_value"; done
  } >"$genesis_dir/stakeholders.yaml"
  printf -- '- provider_id: %s\n  zk_id: %s\n  locators:\n    - %s\n  service_type: BN\n' \
    "$provider_id" "$provider_zk_id" "$provider_locator" >"$genesis_dir/providers.yaml"
  printf 'zk_id: %s\nfunds: %s\n' "$excluded_zk_id" "$excluded_funds" >"$genesis_dir/consensus_excluded_keys.yaml"
  genesis_ceremony "$genesis_dir" --inscription-params inscribe.yaml --stake-holders stakeholders.yaml \
    --providers providers.yaml --consensus-excluded-keys consensus_excluded_keys.yaml \
    --template template.yaml >"$genesis_dir/deployment-settings.yaml" ||
    { echo "the Bedrock genesis ceremony failed for genesis time $genesis_time" >&2; exit 1; }
  grep -q '^genesis_block:' "$genesis_dir/deployment-settings.yaml" && grep -q '^eras:' "$genesis_dir/deployment-settings.yaml" ||
    { echo "the Bedrock genesis ceremony printed no deployment settings" >&2; exit 1; }
  # (written in place when the file exists: a bind mount pins the inode)
  cat "$genesis_dir/deployment-settings.yaml" >"$RUNTIME/config/deployment-settings.yaml"
  echo "LEZ genesis time $genesis_time ($(date -u -d "@$genesis_time" +%FT%TZ 2>/dev/null || date -u -r "$genesis_time" +%FT%TZ)): runtime/config/deployment-settings.yaml"
fi

# --- LEZ: the indexer and the sequencer ----------------------------------------
# The indexer (upstream's indexer_service) follows the channel on Bedrock and
# serves what is final there. `archival` keeps every event (getEvents);
# allow_chain_reset lets it start over when the channel under it is another
# chain's (up.sh --fresh-lez moves its store aside anyway).
jq -n --arg channel "$channel_id" '{
    consensus_info_polling_interval: "1s",
    bedrock_config: {addr: "http://bedrock:18080"},
    channel_id: $channel,
    allow_chain_reset: true,
    event_filter: "archival"
  }' >"$RUNTIME/config/indexer_config.json"

# The sequencer makes a LEZ block every second (block_create_timeout) and
# retries a pending one after 2 s; it creates the channel with this genesis
# when Bedrock does not have it yet (SEQUENCER_CREATE_CHANNEL, compose.yaml)
# and, alone on its channel, stakes its own channel signing key.
# posting_timeout (slots a turn may stay idle before it passes on) must stay
# above block_create_timeout and is 10 at least; finality_depth must exceed
# Bedrock's security_param.
# priority_fee_percent (upstream 12): the sequencer funds each inscription for
# the storage price of the tip it builds on plus this share. Bedrock re-prices
# storage at every epoch turn (every 40 s at the devnet's slots), by up to an
# eighth and by at least one unit; from a price of 1 that is a doubling, so an
# inscription in flight across the first turns paid too little ("tx balance
# check balance=2657 total_gas_cost=2896 storage_gas_price=2" in the node's
# debug log), the leader proposed empty blocks from then on and the indexer's
# finality stopped at the LEZ block before (measured with 12 and with 50 on
# fresh chains: finality stopped within 40 s). 200 covers a doubling. The Bedrock key that pays for the inscriptions is
# the sequencer's own option (SEQUENCER_FUNDING_PUBLIC_KEY), not this file's.
jq -n --arg channel "$channel_id" --argjson actions "$genesis_actions" --arg salt "$genesis_salt" \
  --argjson finality_depth $(( devnet_security_param + 1 )) '{
    home: "/var/lib/sequencer_service",
    max_num_tx_in_block: 20,
    mempool_max_size: 10000,
    block_create_timeout: "1s",
    retry_pending_blocks_timeout: "2s",
    bedrock_config: {channel_id: $channel, node_url: "http://bedrock:18080", priority_fee_percent: 200},
    genesis: {
      channel_params: {
        minimum_sequencer_stake: 149,
        posting_timeframe: 300,
        posting_timeout: 25,
        max_block_size: 1048576,
        finality_depth: $finality_depth
      },
      salt: $salt,
      actions: $actions
    }
  }' >"$RUNTIME/config/sequencer_config.json"
# The sequencer's channel signing key (Ed25519, 32 raw bytes), minted with the
# chain: `sequencer_service start` reads <home>/channel_signing_key and does
# not make one. up.sh --fresh-lez moves the old chain's away with its state.
if [[ ! -s "$RUNTIME/sequencer/channel_signing_key" ]]; then
  (umask 077; openssl rand 32 >"$RUNTIME/sequencer/channel_signing_key")
fi

# --- Bitcoin regtest --------------------------------------------------------
# NOTE: rewrite files IN PLACE (never rm+recreate): docker bind-mounts pin
# the inode, so replacing the file would leave already-running containers
# reading a stale password forever.
if [[ -s "$RUNTIME/btc/bitcoin.conf" ]] && grep -q '^rpcpassword=' "$RUNTIME/btc/bitcoin.conf"; then
  btc_rpc_password="$(grep -E '^rpcpassword=' "$RUNTIME/btc/bitcoin.conf" | head -1 | cut -d= -f2)"
  echo "reusing existing bitcoin RPC password"
else
  btc_rpc_password="$(openssl rand -hex 16)"
fi
cat >"$RUNTIME/btc/bitcoin.conf" <<EOF
regtest=1
proxy=0
networkactive=0
dnsseed=0
listen=0

txindex=1
txospenderindex=1

[regtest]
rpcuser=lezrpc
rpcpassword=${btc_rpc_password}
rpcbind=0.0.0.0:18443
rpcallowip=0.0.0.0/0
server=1
fallbackfee=0.0002
EOF
chmod 0644 "$RUNTIME/btc/bitcoin.conf" || exit 1
# NOTE: 0644 not 0600 — the distroless bitcoin-core container reads this file
# as uid 65532 while the bind mount preserves host ownership. The RPC password
# inside is local-regtest-only.

# deterministic regtest mining key (well-known test key, local-only)
rm -f "$RUNTIME/secrets/mining.key"
cat >"$RUNTIME/secrets/mining.key" <<'EOF'
0000000000000000000000000000000000000000000000000000000000000001
EOF
chmod 0600 "$RUNTIME/secrets/mining.key" || exit 1
# Bitcoin Core credentials in cookie form for the Nodes and their actors
# (rewritten in place: bind mounts pin the inode).
printf 'lezrpc:%s\n' "$btc_rpc_password" >"$RUNTIME/secrets/btc-rpc-cookie"
chmod 0644 "$RUNTIME/secrets/btc-rpc-cookie"

# Per-role LEZ identities for the Node-owned Bitcoin lifecycle (ADR 0213): the
# Maker settles as maker-munich-01 and the Taker as taker-zurich-01, the two
# funded market wallets, so their balances move on the standing chain (a
# regression lane as its own pair, lane.sh).
# The market root holds the wallet identities and market-bootstrap.env (the
# escrow deployment the Nodes read); market-bootstrap.sh writes it once.
market_root="${LEZ_MARKET_ROOT:-}"
if [[ -z "$market_root" ]]; then
  for candidate in "$DEPLOY_ROOT/../../market" "$DEPLOY_ROOT/../market" "$DEPLOY_ROOT/../../runner-work/market" "$DEPLOY_ROOT/../runner-work/market"; do
    [[ -d "$candidate" ]] && { market_root="$(cd "$candidate" && pwd -P)"; break; }
  done
fi
[[ -n "$market_root" && -d "$market_root" ]] || {
  echo "LEZ_MARKET_ROOT must select the market root (wallet identities, market-bootstrap.env)" >&2
  exit 1
}
# A market root's escrow deployment and manifest belong to one stack's LEZ
# chain, so each stack has a root of its own (its identities may be copies): a
# stack other than the default one marks its root (market_root/stack) and takes
# no root that already carries a deployment or another stack's mark.
market_stack="$(cat "$market_root/stack" 2>/dev/null || true)"
if [[ -n "$market_stack" && "$market_stack" != "$stack_prefix" ]]; then
  echo "the market root $market_root belongs to the stack '$market_stack', not '$stack_prefix' (LEZ_MARKET_ROOT: a root of its own)" >&2
  exit 1
elif [[ -z "$market_stack" && "$stack_prefix" != lez ]]; then
  [[ ! -e "$market_root/bootstrap/deployment.json" && ! -e "$market_root/market-bootstrap.env" ]] || {
    echo "the market root $market_root carries another chain's escrow deployment; the stack '$stack_prefix' needs a root of its own (LEZ_MARKET_ROOT)" >&2
    exit 1
  }
  echo "$stack_prefix" >"$market_root/stack"
fi
# Only public deployment IDs are mounted from the market. Its private root
# is mode 0700 and cannot be traversed by the Nodes' uid on Linux.
if [[ -s "$market_root/market-bootstrap.env" ]]; then
  cat "$market_root/market-bootstrap.env" > "$RUNTIME/market-bootstrap.env"
else
  : > "$RUNTIME/market-bootstrap.env"
fi
chmod 0644 "$RUNTIME/market-bootstrap.env"
role_files "$RUNTIME" maker-munich-01 taker-zurich-01 runtime
mkdir -p "$RUNTIME/sockets"
# Recovery timing profile for the Node-owned Bitcoin lifecycle. `local` keeps
# network-like deadlines; `fast` shortens them so refund and abandonment paths
# can be exercised in minutes (Bitcoin CSV maturity is a block count, mined on
# demand on regtest; the LEZ deadlines are wall-clock). The Maker's second-lock
# cutoff must outlast a Bitcoin confirmation (one block every two minutes), and
# a Node refuses a profile whose refund delays, in blocks, break the order its
# times promise. The first value is the delay when Bitcoin is the first lock,
# the seventh when it is the second; the last two are seconds per block at the
# fastest and slowest pace: the regtest miner's own pace (MINE_INTERVAL below),
# two minutes on `local`; `fast` mines every LEZ_BTC_BLOCK_SECONDS, since every confirmation a
# swap waits for is one miner interval (a scenario that needs a transaction to
# stay unconfirmed stops the miner).
# The sixth value is the LEZ discovery window, in seconds here and in blocks
# in runtime.env: a Maker lock can only appear before the cutoff, and a
# refund asserts its absence only once that whole window is finalized, so the
# window must cover the cutoff at the fastest pace the devnet can make LEZ
# blocks, LEZ_LEZ_BLOCK_SECONDS (the sequencer's block_create_timeout, 1 s:
# the fast 240 s = 240 blocks), and nothing more than needed. Bedrock includes
# one about every 2.2 s, so the fast window's 300 blocks are ~11 minutes of
# wall clock. A faster pace than observed cannot make a window too short: the
# sequencer never makes blocks faster than its timeout, and the window is
# counted at that pace; a slower one only makes it longer in wall clock.
#
# `refund` is the devnet's refund scenarios' profile (regress.sh switches to it
# for them), derived from the LEZ chain's measured step latency rather than
# fixed: LEZ_LEZ_STEP_SECONDS is one LEZ step as the counterpart Node sees it
# (submit, inclusion, finality, the Nodes' polling: the Taker's observer sweeps
# every 3 s, the Maker's actor is requeued every 2 s), LEZ_LEZ_STALL_SECONDS
# the finality stall a step must survive. Nobody claims, so:
#   cutoff  = 2 steps (the Taker's lock, then the Maker's) + 20 s of desk + stall
#   earlier = cutoff + margin       (the least the agreement accepts)
#   second-lock CSV = earlier + margin, in regtest blocks
#   later   = cutoff + second-lock CSV + margin   (the least the order allows)
#   first-lock CSV  = later, in blocks; discovery window = cutoff + 30 s
# The regtest pace, LEZ_BTC_BLOCK_SECONDS (2 s), is the miner's interval and
# both block_seconds bounds on `fast` and `refund`; their CSV delays are the
# fewest blocks of that pace the refund order allows, so every confirmation a
# swap waits for is one short interval. Bitcoin's median time, the clock a
# Bitcoin cutoff is read on, then trails the wall clock by ~6 blocks (12 s),
# and a scenario's `mine(csv + 1)` (~420 blocks on `fast`) runs it ahead by
# about one second per six blocks, after the Maker's lock is in.
timing_profile="${LEZ_TIMING_PROFILE:-$previous_timing_profile}"
[[ -n "${LEZ_TIMING_PROFILE:-}" || -z "$timing_profile" ]] || echo "reusing existing timing profile ${timing_profile}"
timing_profile="${timing_profile:-local}"
lez_block_seconds="${LEZ_LEZ_BLOCK_SECONDS:-${previous_lez_timing[0]:-1}}"
lez_step_seconds="${LEZ_LEZ_STEP_SECONDS:-${previous_lez_timing[1]:-20}}"
lez_stall_seconds="${LEZ_LEZ_STALL_SECONDS:-${previous_lez_timing[2]:-40}}"
btc_block_seconds="${LEZ_BTC_BLOCK_SECONDS:-${previous_lez_timing[3]:-2}}"
for v in "$lez_block_seconds" "$lez_step_seconds" "$lez_stall_seconds" "$btc_block_seconds"; do
  [[ "$v" =~ ^[1-9][0-9]*$ ]] || { echo "LEZ_LEZ_BLOCK_SECONDS, LEZ_LEZ_STEP_SECONDS, LEZ_LEZ_STALL_SECONDS and LEZ_BTC_BLOCK_SECONDS must be positive integers" >&2; exit 1; }
done
csv() { echo $(( ($1 + btc_block_seconds - 1) / btc_block_seconds )); } # csv <seconds>: blocks at the regtest pace
case "$timing_profile" in
  local)  timing=(60 1800 3600 7200 300 3600 33 120 120) ;;
  fast)   timing=("$(csv 840)" 240 420 840 60 300 "$(csv 480)" "$btc_block_seconds" "$btc_block_seconds") ;;
  refund)
    cutoff=$(( 2 * lez_step_seconds + 20 + lez_stall_seconds )); margin=15
    earlier=$(( cutoff + margin ))
    second="$(csv $(( earlier + margin )))"
    later=$(( cutoff + second * btc_block_seconds + margin ))
    timing=("$(csv "$later")" "$cutoff" "$earlier" "$later" "$margin" $(( cutoff + 30 )) "$second" "$btc_block_seconds" "$btc_block_seconds")
    echo "refund timing: cutoff ${cutoff} s, refunds at ${earlier} and ${later} s (LEZ step ${lez_step_seconds} s, stall ${lez_stall_seconds} s)" ;;
  *) echo "LEZ_TIMING_PROFILE must be local, fast or refund" >&2; exit 1 ;;
esac
timing[5]=$(( (timing[5] + lez_block_seconds - 1) / lez_block_seconds ))
# The Monero leg's windows (XmrWindowsV1, seconds after the take), for the
# take-time agreement on Monero: the Maker's XMR funding cutoff, the Taker's
# LEZ refund, the Maker's punishment. The funding must stand at the
# agreement's fixed ten confirmations (REQUIRED_MONERO_CONFIRMATIONS), which
# the devnet's regtest mines on demand (ten blocks and a wallet's refresh took
# under 2 s on 2026-11-13; xmr_depth allows 2 s a block), so the cutoff is the
# Bitcoin Maker lock cutoff plus that depth, and at least what the second of
# two swaps taken one after the other needs: the windows start when the take
# does, and its funding drive must start before C after the take (33 to 50 s
# under three-lane load on 2026-11-16, xmr_take rounds that up) and three of
# its drives' spacing (the worker finishing the first swap's drive, the drive
# that records the Taker's lock, the one that funds: the two swaps' drives
# alternate, 69 to 103 s apart for one swap that day). The Maker claims only on
# a claim authorization it sees final before R - (R - C)/2 (lez-xmr-maker-actor),
# and a Maker that does not act in time forfeits the claim to the Taker's refund, so
# each half of R - C holds the Taker's look at the funding at depth, a LEZ step
# and two of the Maker's drives: the Maker Node's one actor worker drives all
# its swaps in turn, a Monero drive runs a sidecar scan or a wallet tool, and
# one swap's drives came 37 to 84 s apart under three-lane load on 2026-11-14.
# With the three heaviest Monero tests at once on three lanes, five times on
# 2026-11-17 (the Maker's attempts also run the Bitcoin and Zcash swaps of
# node:xmr:mixed-three-pair), one swap's drives started at most 50 s apart, a
# take took at most 44 s and a swap's funding stood at depth at most 143 s
# after its take started: xmr_drive allows 80 s, 1.5 times that spacing rounded
# up, and C on `fast` (+320 s) is 2.2 times the latest funding. The
# punishment opens once the Taker's refund has had a step, a stall, the margin
# and two such drives. Regtest accepts any windows 10 s apart (agreement_v1.rs).
xmr_depth=$(( 10 * 2 ))
xmr_drive=80
xmr_take=60
xmr_cutoff=$(( timing[1] + xmr_depth ))
(( xmr_cutoff >= xmr_take + 3 * xmr_drive + xmr_depth )) || xmr_cutoff=$(( xmr_take + 3 * xmr_drive + xmr_depth ))
xmr_refund=$(( xmr_cutoff + 2 * (xmr_depth + lez_step_seconds + 2 * xmr_drive) ))
xmr_punish=$(( xmr_refund + lez_step_seconds + lez_stall_seconds + timing[4] + 2 * xmr_drive ))
# On Stagenet the windows are sized for its 2-minute blocks, whatever the
# timing profile (docs/monero-stagenet-guide.md, "The windows"): C at +10 min
# (the Taker's lock final and the Maker's submit-only funding), R - C twice
# 55 min (eleven blocks and both roles' LEZ steps; PublicStagenet admits 100
# min), P - R 2 h (the Taker's safety window for its refund, through an
# outage of its Node; PublicStagenet admits no less).
if [[ "$monero_network" == stagenet ]]; then
  xmr_cutoff=600
  xmr_refund=$(( xmr_cutoff + 2 * 55 * 60 ))
  xmr_punish=$(( xmr_refund + 2 * 60 * 60 ))
fi
# The Maker's actor supervisor observes a live swap's actor 5 s after each
# attempt and retries a failed one after 30 s (the Node's defaults, kept on
# `local`). On the devnet's own profiles a step it waits for (the Taker's lock,
# a confirmation, finality) is seconds away, so it looks again after 2 s and
# retries after 10 s. The attempt deadline stays the Node's 30 s: one
# historical indexer read can take ~16 s (repair-indexer.sh).
# The Taker's observer drives its Node-owned Bitcoin swaps that wait on a chain
# once per sweep and sleeps 15 s between sweeps (the Node's default, kept on
# `local`); on the devnet's profiles it sleeps 3 s, about one regtest block.
# A sweep is sequential, one swap after the other: per swap waiting on a chain
# one status read (the actor's own database) and one observing drive (a few
# Bitcoin Core reads, and the sidecar's sequencer reads while a LEZ leg is
# watched); a finished swap costs only its status read. The pause starts
# after a sweep ends, so a slow indexer read lengthens the sweep and never
# overlaps the next one.
case "$timing_profile" in
  local) maker_actor=("" "") taker_sweep="" ;;
  *)     maker_actor=(2 10) taker_sweep=3 ;;
esac
# Both Nodes report the LEZ chain's progress in their health methods and turn
# degraded (`lez_finality_stalled`, #112) once the finalized block id stands
# still while the sequencer's tip moves; the Nodes' default threshold, 600 s,
# is ten blocks of the public testnet. The devnet makes a block a second, and
# its finality heartbeat already calls a chain stalled after
# LEZ_HEARTBEAT_STALL_SECONDS of that, so the Nodes take the same threshold on
# every profile: one definition of a stall on the devnet.
node_finality_stall="$heartbeat_stall_seconds"
(( node_finality_stall >= 10 && node_finality_stall <= 86400 )) ||
  { echo "LEZ_HEARTBEAT_STALL_SECONDS must be 10..=86400 for the Nodes' stall threshold" >&2; exit 1; }
# On Stagenet compose.stagenet.yaml comes on top (COMPOSE_FILE, which every
# script exports with runtime.env).
stagenet_compose=()
[[ "$monero_network" != stagenet ]] || stagenet_compose=("COMPOSE_FILE=compose.yaml:compose.stagenet.yaml")
printf '%s\n' \
  ${stack_lines[@]+"${stack_lines[@]}"} \
  "LEZ_VOLUME_PREFIX=$volume_prefix" \
  "LEZ_HOST_UID=$(id -u)" \
  "LEZ_HOST_GID=$(id -g)" \
  "LEZ_TIMING_PROFILE=$timing_profile" \
  "LEZ_BTC_REFUND_CSV_BLOCKS=${timing[0]}" \
  "LEZ_BTC_SECOND_LOCK_REFUND_CSV_BLOCKS=${timing[6]}" \
  "MINE_INTERVAL=${timing[7]}" \
  "LEZ_BTC_BLOCK_SECONDS_FASTEST=${timing[7]}" \
  "LEZ_BTC_BLOCK_SECONDS_SLOWEST=${timing[8]}" \
  "LEZ_BTC_MAKER_LOCK_CUTOFF_SECONDS=${timing[1]}" \
  "LEZ_BTC_EARLIER_REFUND_SECONDS=${timing[2]}" \
  "LEZ_BTC_LATER_REFUND_SECONDS=${timing[3]}" \
  "LEZ_BTC_REFUND_MARGIN_SECONDS=${timing[4]}" \
  "LEZ_LEZ_DISCOVERY_MAX_BLOCKS=${timing[5]}" \
  "LEZ_LEZ_BLOCK_SECONDS=$lez_block_seconds" \
  "LEZ_LEZ_STEP_SECONDS=$lez_step_seconds" \
  "LEZ_LEZ_STALL_SECONDS=$lez_stall_seconds" \
  "LEZ_BTC_BLOCK_SECONDS=$btc_block_seconds" \
  "LEZ_BTC_ACTOR_TRACE=${LEZ_BTC_ACTOR_TRACE:-${previous_actor_trace:-1}}" \
  "LEZ_MAKER_ACTOR_REQUEUE_SECONDS=${maker_actor[0]}" \
  "LEZ_MAKER_ACTOR_FAILURE_BACKOFF_SECONDS=${maker_actor[1]}" \
  "LEZ_TAKER_OBSERVER_SWEEP_SECONDS=$taker_sweep" \
  "LEZ_NODE_FINALITY_STALL_SECONDS=$node_finality_stall" \
  "LEZ_GENESIS_TIME=$genesis_time" \
  "LEZ_GENESIS_SALT=$genesis_salt" \
  "LEZ_GENESIS_DEFERRED_FUNDING=$(tr -s ' ' ',' <<<"$defer_funding" | sed 's/^,//; s/,$//')" \
  "LEZ_CHANNEL_ID=$channel_id" \
  "LEZ_SEQUENCER_FUNDING_PUBLIC_KEY=$sequencer_note_owner" \
  "BTC_RPC_USER=lezrpc" \
  "BTC_RPC_PASSWORD=$btc_rpc_password" \
  "LEZ_MARKET_ROOT=$market_root" \
  "LEZ_WALLET_MAKER_ALLOCATION=$wallet_maker_allocation" \
  "LEZ_WALLET_TAKER_ALLOCATION=$wallet_taker_allocation" \
  "LEZ_HEARTBEAT_ALLOCATION=$heartbeat_allocation" \
  "LEZ_DEPLOYER_ALLOCATION=$deployer_allocation" \
  "LEZ_HEARTBEAT_SECONDS=$heartbeat_seconds" \
  "LEZ_HEARTBEAT_STALL_SECONDS=$heartbeat_stall_seconds" \
  "LEZ_MONERO=$monero" \
  "LEZ_MONERO_NETWORK=$monero_network" \
  ${stagenet_compose[@]+"${stagenet_compose[@]}"} \
  "LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS=$xmr_cutoff" \
  "LEZ_XMR_REFUND_SECONDS=$xmr_refund" \
  "LEZ_XMR_PUNISH_SECONDS=$xmr_punish" \
  >"$RUNTIME/runtime.env.tmp"
chmod 0600 "$RUNTIME/runtime.env.tmp"
# Replaced in one step: every harness script (and a running regression lane)
# sources it, and must never find it missing or half written.
mv -f "$RUNTIME/runtime.env.tmp" "$RUNTIME/runtime.env"

# Configs contain public chain settings and are mounted as individual files.
chmod 0644 "$RUNTIME/config/"*.json "$RUNTIME/config/"*.yaml

echo "runtime generated at $RUNTIME"
