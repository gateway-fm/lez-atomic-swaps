#!/usr/bin/env bash
# start.sh — bring the prebuilt LEZ ↔ BTC swap stack up from a release bundle
# (or from a checkout) without building anything: pull the release images,
# mint the four wallet identities, generate the runtime, start the stack,
# bootstrap the settlement market and verify each party's desk against its
# Node. Rerunning it is safe: every step skips what already exists.
#
#   ./scripts/start.sh           pull → identities → config → stack → bootstrap → desk suites
#   ./scripts/start.sh --quick   the same without the desk suites
#   ./scripts/start.sh --swap    … then one full BTC → LEZ swap through the two desks
#   LEZ_MONERO=1 ./scripts/start.sh   … with Monero regtest as well (off by default;
#                                the release's monerod image, deploy/README.md "Monero")
#
# The image names come from release.env next to compose.yaml (written into
# the bundle by scripts/package-dist.sh) or from the environment:
#   LEZ_IMAGE_PREFIX   registry path prefix, e.g. ghcr.io/gateway-fm/lez-atomic-swaps/lez
#   LEZ_IMAGE_TAG      release tag, e.g. v0.2.1
#   LEZ_ESCROW_IMAGE_ID  the image id of the pinned escrow guest the deployer in
#                      the tools service (wallet-module image) carries (the bundle records it; a
#                      checkout reads it from lez/escrow/methods/guest/deployment-manifest.toml)
# State lives next to this file: runtime/ (chains, configs, secrets) and
# market/ (wallet identities, the escrow deployment manifest). Keep
# market/identities, the funded wallets, across wipes; market/bootstrap and
# market/market-bootstrap.env belong to one LEZ chain: ./scripts/down.sh --wipe
# removes runtime/ and the named volumes and retires those two.
set -euo pipefail

DEPLOY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$DEPLOY_ROOT"
# The stack's names and ports (scripts/lane.sh; lez-* and the usual ports by default).
# shellcheck source=lane.sh
source scripts/lane.sh

QUICK=0
RUN_SWAP=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --quick) QUICK=1; shift ;;
    --swap) RUN_SWAP=1; shift ;;
    -h|--help) sed -n 2,25p "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 64 ;;
  esac
done

log() { printf '\n[%s start] %s\n' "$(date -u +%H:%M:%S)" "$*"; }
fail() { echo "start.sh failed: $*" >&2; exit 1; }

# ---- host --------------------------------------------------------------------
# (images already present, LEZ_IMAGES=present, are the host's own build)
if [[ "${LEZ_IMAGES:-}" != present && "$(uname -m)" != "arm64" && "$(uname -m)" != "aarch64" ]]; then
  fail "the prebuilt images are linux/arm64 (Apple silicon or an arm64 Linux host)"
fi
for tool in docker jq openssl xxd python3; do
  command -v "$tool" >/dev/null || fail "install $tool first"
done
docker info >/dev/null 2>&1 || fail "the Docker daemon is not reachable"
docker compose version >/dev/null 2>&1 || fail "docker compose plugin is required"

# ---- release pins ---------------------------------------------------------------
if [[ -f release.env ]]; then
  set -a
  # shellcheck source=/dev/null
  source release.env
  set +a
fi
[[ -n "${LEZ_IMAGE_PREFIX:-}" && -n "${LEZ_IMAGE_TAG:-}" ]] ||
  fail "LEZ_IMAGE_PREFIX and LEZ_IMAGE_TAG select the release images (release.env in a bundle)"
if [[ -z "${LEZ_ESCROW_IMAGE_ID:-}" && -f ../lez/escrow/methods/guest/deployment-manifest.toml ]]; then
  LEZ_ESCROW_IMAGE_ID="$(sed -n 's/^image_id = "\([0-9a-f]\{64\}\)"$/\1/p' ../lez/escrow/methods/guest/deployment-manifest.toml | head -1)"
fi
[[ "${LEZ_ESCROW_IMAGE_ID:-}" =~ ^[0-9a-f]{64}$ ]] || fail "LEZ_ESCROW_IMAGE_ID must name the pinned escrow guest's image id"
export LEZ_IMAGE_PREFIX LEZ_IMAGE_TAG LEZ_ESCROW_IMAGE_ID
# Images tagged `local` are a developer's own build: use them as they are
# (LEZ_IMAGES=present does the same for another tag).
if [[ -z "${LEZ_IMAGES:-}" ]]; then
  if [[ "$LEZ_IMAGE_TAG" == local ]]; then LEZ_IMAGES=present; else LEZ_IMAGES=pull; fi
fi
[[ "$LEZ_IMAGES" == present || "$LEZ_IMAGES" == pull ]] || fail "LEZ_IMAGES must be present or pull for a release's images"
export LEZ_IMAGES

# ---- market root: wallet identities + the escrow deployment manifest -------------
export LEZ_MARKET_ROOT="${LEZ_MARKET_ROOT:-$DEPLOY_ROOT/market}"
export LEZ_WALLET_IDENTITIES="$LEZ_MARKET_ROOT/identities"
mkdir -p "$LEZ_WALLET_IDENTITIES"
chmod 0700 "$LEZ_MARKET_ROOT" "$LEZ_WALLET_IDENTITIES"
LEZ_HOST_UID="$(id -u)"; LEZ_HOST_GID="$(id -g)"
export LEZ_HOST_UID LEZ_HOST_GID
# compose interpolation needs a password before gen-config.sh has minted one
export BTC_RPC_PASSWORD="${BTC_RPC_PASSWORD:-pending}"

# one throwaway container of the tools service (the wallet-module image) on the stack network
tools() { docker compose --profile tools run --rm --no-deps --quiet-pull tools "$*"; }

if [[ "$LEZ_IMAGES" == present ]]; then
  docker image inspect "${LEZ_IMAGE_PREFIX}-wallet-module:${LEZ_IMAGE_TAG}" >/dev/null 2>&1 || fail "${LEZ_IMAGE_PREFIX}-wallet-module:${LEZ_IMAGE_TAG} is not present locally"
else
  # Every image, before up.sh: its gen-config.sh reads the Taker image (the
  # Maker's Zcash address zebra mines to) and the LEZ network image (the Bedrock
  # genesis ceremony, each new chain's genesis) and, without them, would give
  # zebra the template miner and make no LEZ chain at all.
  # The explorers' images too: verify-all.sh starts them, and on a bundle it
  # builds nothing.
  log "pulling ${LEZ_IMAGE_PREFIX}-*:${LEZ_IMAGE_TAG}"
  # Monero's image as well when the stack runs it (LEZ_MONERO=1, here or as
  # runtime.env recorded it).
  monero_profile=()
  if [[ "${LEZ_MONERO:-$(sed -n 's/^LEZ_MONERO=//p' runtime/runtime.env 2>/dev/null | head -1)}" == 1 ]]; then
    monero_profile=(--profile monero)
  fi
  docker compose --profile tools --profile explorers ${monero_profile[@]+"${monero_profile[@]}"} pull --quiet
fi
# The accounts the genesis funds (gen-config.sh): the four wallets, the
# heartbeat's two, the escrow deployment's payer and funder-01, each minted by
# lez-genesis-identity (builder/genesis-identity) before the chain exists.
for wallet in maker-munich-01 maker-basel-02 taker-zurich-01 taker-limmat-02 heartbeat-pulse-01 heartbeat-echo-02 escrow-deployer-01 funder-01; do
  [[ -f "$LEZ_WALLET_IDENTITIES/$wallet/identity.json" ]] && continue
  log "minting the $wallet identity"
  rm -rf "${LEZ_WALLET_IDENTITIES:?}/$wallet"
  tools "lez-genesis-identity --mint /market/identities/$wallet" >/dev/null
  cp "$LEZ_WALLET_IDENTITIES/$wallet/identity.json" "$LEZ_WALLET_IDENTITIES/$wallet.json"
done

# ---- stack -------------------------------------------------------------------------
log "runtime config, image pull, stack start"
SKIP_UI_VERIFY=1 LEZ_NO_BANNER=1 bash scripts/up.sh
set -a
# shellcheck source=/dev/null
source runtime/runtime.env
set +a
bash scripts/repair-indexer.sh

# ---- market bootstrap (genesis funding, escrow program, bootstrap manifest) ------
# lez-escrow-deployer accepts only literal-loopback URLs, so the container
# forwards 127.0.0.1:3040/8779 to sequencer/indexer for the run.
log "market bootstrap (idempotent)"
# up.sh started the Nodes before the market existed; a Node without the
# bootstrap manifest reports itself ready with no routes, so a failed bootstrap
# stops them rather than leave a stack that looks healthy and cannot trade.
if ! tools 'socat TCP-LISTEN:3040,bind=127.0.0.1,fork,reuseaddr TCP:sequencer:3040 &
  socat TCP-LISTEN:8779,bind=127.0.0.1,fork,reuseaddr TCP:indexer:8779 &
  sleep 1; bash /scripts/market-bootstrap.sh' >runtime/market-bootstrap.log 2>&1; then
  cat runtime/market-bootstrap.log >&2
  reason="$(grep -m1 '^market bootstrap failed:' runtime/market-bootstrap.log || true)"
  docker compose stop maker-node taker-node >/dev/null 2>&1 || true
  echo "start.sh failed: ${reason:-the market bootstrap failed (output above, also in runtime/market-bootstrap.log)}" >&2
  echo "  both Nodes are stopped: no escrow deployment on this chain, so no offer can be made or taken" >&2
  exit 2
fi
tail -4 runtime/market-bootstrap.log
# The first start precedes the deployment; entrypoints read the manifest once,
# so both roles restart with its public fields in the runtime.
cat "$LEZ_MARKET_ROOT/market-bootstrap.env" > runtime/market-bootstrap.env
chmod 0644 runtime/market-bootstrap.env
# --no-build, as in up.sh: the role images name another service's image as a
# build context (service:basecamp-ui), and for those `compose up` builds on
# every call; a bundle has no images/ directory, so that build fails.
docker compose up -d --no-build --no-deps --force-recreate --wait --wait-timeout 180 maker-node taker-node
# A recreated Node reports its container healthy before its owner socket
# serves, and it reports itself degraded until Delivery and Chat are back; the
# desk suites press "Check Node" once and expect "Node ready". Wait for both
# Nodes to answer their owner health call ready and not degraded (a slow
# runner took longer than the desk's budget on the v0.2.2 release smoke).
wait_nodes_ready() { # wait_nodes_ready <seconds>
  local deadline=$(( $(date +%s) + $1 ))
  node_ready() { # node_ready <role> <method> <params>
    docker exec "$LEZ_CONTAINER_PREFIX-$1-node" curl -sS --max-time 120 --unix-socket "/run/lez/$1/node.sock" \
      -H 'content-type: application/json' \
      --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":[$3]}" http://localhost/ 2>/dev/null |
      python3 -c 'import json,sys; r=json.load(sys.stdin).get("result",{}); sys.exit(0 if r.get("ready") is True and r.get("degraded") is not True else 1)' 2>/dev/null
  }
  until node_ready maker maker_health '{}' && node_ready taker taker_health '{"schema_version":1}'; do
    (( $(date +%s) < deadline )) || fail "the Nodes did not report ready within $1 s after their restart"
    sleep 3
  done
}
log "waiting for both Nodes to report ready"
wait_nodes_ready 300
# ---- verification --------------------------------------------------------------------
if [[ "$QUICK" != 1 ]]; then
  log "desk suites in each party's Basecamp (the Maker suite also seeds the order book)"
  for role in maker taker; do
    docker exec "$LEZ_CONTAINER_PREFIX-$role-node" node /ui-tests/verify.mjs "$role" 2>&1 | grep -E '✓|✗|passed|^    [A-Za-z]' || fail "$role desk suite failed"
  done
  # The Maker lists a route once it has an offer on it, not before: a freshly
  # bootstrapped Maker answers `routes: []` until its desk suite, just above,
  # has seeded the order book (so this cannot be asked right after the
  # bootstrap, where it failed every start, nor with --quick). A Maker that
  # still lists none after publishing has no market on this chain (#113).
  maker_route_count() {
    docker exec "$LEZ_CONTAINER_PREFIX-maker-node" curl -sS --max-time 120 --unix-socket /run/lez/maker/node.sock \
      -H 'content-type: application/json' \
      --data '{"jsonrpc":"2.0","id":1,"method":"maker_health","params":[{}]}' http://localhost/ 2>/dev/null |
      jq -r '.result.routes // [] | length' 2>/dev/null || echo 0
  }
  maker_routes="$(maker_route_count)"
  routes_deadline=$(( $(date +%s) + 60 ))
  until [[ "$maker_routes" =~ ^[1-9][0-9]*$ ]] || (( $(date +%s) >= routes_deadline )); do
    sleep 3
    maker_routes="$(maker_route_count)"
  done
  [[ "$maker_routes" =~ ^[1-9][0-9]*$ ]] ||
    fail "the Maker lists no routes after its desk published an offer (maker_health.routes is empty): check runtime/market-bootstrap.log and runtime/market-bootstrap.env"
  bash scripts/verify-all.sh 2>&1 | grep -E 'OK|FAIL|checks|failed|✓|✗|^    [A-Za-z]' || fail "verify-all.sh reported a failed stage"
fi
if [[ "$RUN_SWAP" == 1 ]]; then
  log "one full BTC → LEZ swap through the two desks"
  bash scripts/swap-through-ui.sh
fi

vnc_password="${VNC_PASSWORD:-lezswap}"
cat <<BANNER

──────────────────────────────────────────────────────────────────
 LEZ swap stack is up from ${LEZ_IMAGE_PREFIX}-*:${LEZ_IMAGE_TAG}

   Maker's Basecamp      vnc://127.0.0.1:$LEZ_MAKER_VNC_PORT     (VNC password: ${vnc_password}; the Maker desk)
   Taker's Basecamp      vnc://127.0.0.1:$LEZ_TAKER_VNC_PORT     (VNC password: ${vnc_password}; the Taker desk)
   Bitcoin regtest RPC   http://127.0.0.1:$LEZ_BTC_RPC_PORT   (auto-mining)
   explorers             BTC http://127.0.0.1:$LEZ_BTC_EXPLORER_PORT, LEZ + proof http://127.0.0.1:$LEZ_LEZ_EXPLORER_PORT/#/evidence
                         (off unless verify-all.sh ran; docker compose --env-file runtime/runtime.env --profile explorers up -d)
   swap                  ./scripts/swap-through-ui.sh   (or click through the two desks)
   verify                ./scripts/verify-all.sh
   logs                  docker compose --env-file runtime/runtime.env logs -f <service>
   stop                  ./scripts/down.sh            (--wipe removes chains and Node state)

 wallet identities and the escrow deployment live in ${LEZ_MARKET_ROOT}
──────────────────────────────────────────────────────────────────
BANNER
