#!/usr/bin/env bash
# bootstrap-market.sh — check the genesis funding, deploy and verify the escrow
# program on the running LEZ chain, then publish the bootstrap manifest the
# Nodes render into their role configuration. Idempotent: market-bootstrap.sh
# sends nothing for a deployment that is complete on this chain.
#
#   scripts/bootstrap-market.sh            (run from deploy/, after the LEZ
#                                           services are healthy)
#
# Inputs, all resolved from the workspace next to this repository:
#   runtime/runtime.env        LEZ_MARKET_ROOT (wallet identities, bootstrap)
#   <prefix>-wallet-module     the tools image: lez-escrow-deployer
#   lez/escrow/methods/guest/deployment-manifest.toml   the pinned image id
set -euo pipefail
DEPLOY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "$DEPLOY_ROOT/.." && pwd)"
cd "$DEPLOY_ROOT"
# The stack's Docker network (scripts/lane.sh).
# shellcheck source=lane.sh
source scripts/lane.sh

market_root="$(sed -n 's/^LEZ_MARKET_ROOT=//p' runtime/runtime.env | head -1)"
[[ -d "$market_root/identities" ]] || { echo "LEZ_MARKET_ROOT in runtime/runtime.env must hold the wallet identities" >&2; exit 65; }
if [[ "${LEZ_IMAGES:-build}" == pull || "${LEZ_IMAGES:-build}" == present ]]; then
  # A release bundle (scripts/lane.sh read its release.env): no repository; the
  # image id is the one release.env names.
  escrow_image_id="${LEZ_ESCROW_IMAGE_ID:-}"
else
  escrow_image_id="$(sed -n 's/^image_id = "\([0-9a-f]\{64\}\)"$/\1/p' "$REPO_ROOT/lez/escrow/methods/guest/deployment-manifest.toml" | head -1)"
fi
[[ "$escrow_image_id" =~ ^[0-9a-f]{64}$ ]] || { echo "cannot read the escrow guest's pinned image id" >&2; exit 65; }

# The bootstrap runs in the tools image (the LEZ wallet module's), which
# carries lez-escrow-deployer. The deployer talks to a sequencer on a literal
# loopback address only: socat forwards the container's loopback ports to the
# stack's sequencer and indexer.
# A bundle (LEZ_IMAGES pull or present) builds nothing: the image is the release's.
if ! docker image inspect "${LEZ_IMAGE_PREFIX:-lez}-wallet-module:${LEZ_IMAGE_TAG:-local}" >/dev/null 2>&1; then
  [[ "${LEZ_IMAGES:-build}" == build ]] ||
    { echo "${LEZ_IMAGE_PREFIX:-lez}-wallet-module:${LEZ_IMAGE_TAG:-local} is not present (start.sh pulls it)" >&2; exit 65; }
  docker compose build heartbeat >/dev/null
fi
docker run --rm --network "$LEZ_STACK_NETWORK" --user "$(id -u):$(id -g)" \
  -v "$market_root:/market" -v "$DEPLOY_ROOT/scripts:/scripts:ro" \
  -e MARKET_ROOT=/market -e ESCROW_IMAGE_ID="$escrow_image_id" -e DEPLOYER=/usr/local/bin/lez-escrow-deployer \
  -e LEZ_BOOTSTRAP_DEFER_FUNDING="${LEZ_BOOTSTRAP_DEFER_FUNDING:-}" \
  -e LEZ_WALLET_ALLOCATION="$(sed -n 's/^LEZ_WALLET_MAKER_ALLOCATION=//p' runtime/runtime.env | head -1)" \
  --entrypoint bash "${LEZ_IMAGE_PREFIX:-lez}-wallet-module:${LEZ_IMAGE_TAG:-local}" -c 'socat TCP-LISTEN:3040,bind=127.0.0.1,fork,reuseaddr TCP:sequencer:3040 &
    socat TCP-LISTEN:8779,bind=127.0.0.1,fork,reuseaddr TCP:indexer:8779 &
    sleep 1; bash /scripts/market-bootstrap.sh'

# The Nodes read the manifest once at start; up.sh recreates them when it changed.
# Written in place, and only when it differs: Compose mounts this one file into
# the Node containers, and replacing it (a new inode, as `install` makes) takes
# it away from a running container on Docker Desktop for Mac. The Node then
# exits 2 on its next start, reading /run-market/market-bootstrap.env.
if ! cmp -s "$market_root/market-bootstrap.env" runtime/market-bootstrap.env; then
  cat "$market_root/market-bootstrap.env" > runtime/market-bootstrap.env
  chmod 0644 runtime/market-bootstrap.env
fi
