#!/usr/bin/env bash
# stage-assets.sh — reconstruct the binary payloads that are not committed
# (see .gitignore). Each block documents the exact provenance. Run from
# deploy/ on the arm64 host; adjust source paths if your build tree differs.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

log() { printf '[stage %s] %s\n' "$(date -u +%H:%M:%S)" "$*"; }

# ---- bitcoin-core/bin: official Core 31.1 release archive for this host -----
# Core publishes per-architecture archives; stage the one matching the images
# this host builds, or bitcoind lands as a foreign binary and never starts.
case "$(uname -m)" in
    x86_64 | amd64) btc_arch=x86_64 ;;
    *) btc_arch=aarch64 ;;
esac
if [[ ! -x images/bitcoin-core/bin/bitcoind ]] \
   || ! file -b images/bitcoin-core/bin/bitcoind | grep -qiE "$([[ $btc_arch == x86_64 ]] && echo x86-64 || echo aarch64)"; then
    log "fetching Bitcoin Core 31.1 $btc_arch"
    rm -f images/bitcoin-core/bin/bitcoind images/bitcoin-core/bin/bitcoin-cli
    tmp="$(mktemp -d /tmp/lez-stage-btc.XXXXXX)"
    curl -fsSL -o "$tmp/btc.tar.gz" \
        "https://bitcoincore.org/bin/bitcoin-core-31.1/bitcoin-31.1-${btc_arch}-linux-gnu.tar.gz"
    mkdir -p images/bitcoin-core/bin
    tar -xzf "$tmp/btc.tar.gz" -C "$tmp" \
        bitcoin-31.1/bin/bitcoind bitcoin-31.1/bin/bitcoin-cli
    mv "$tmp"/bitcoin-31.1/bin/* images/bitcoin-core/bin/
    rm -rf "$tmp"
fi

# ---- monerod/bin: the pinned Monero release, LEZ_MONERO=1 only ---------------
# tests/e2e/monero/provenance.env pins it (0.18.5.1: linux-x64 and
# linux-armv8); like Bitcoin Core above, the archive of this host's
# architecture, the one its images are built for.
# scripts/verify-monero-release.sh checks the signed hash manifest against the
# pinned signer, the archive's sha256 and size and the source tag, extracts
# monerod and monero-wallet-rpc and runs their --version: in a throwaway
# container, as upstream binaries never run on the host. The archive stays in
# the lez-build-monero-cache volume, the evidence in images/monerod/provenance.json
# (consumed_archive.architecture: a binary staged for another architecture is
# staged again).
case "$(uname -m)" in
    x86_64 | amd64) monero_arch=x86_64 ;;
    *) monero_arch=aarch64 ;;
esac
if [[ "${LEZ_MONERO:-0}" == 1 ]] &&
   { [[ ! -x images/monerod/bin/monerod || ! -x images/monerod/bin/monero-wallet-rpc ]] ||
     ! grep -qF "\"architecture\": \"$monero_arch\"" images/monerod/provenance.json 2>/dev/null; }; then
    log "fetching and verifying Monero $monero_arch (tests/e2e/monero/provenance.env)"
    rm -rf images/monerod/bin images/monerod/verified images/monerod/provenance.json
    mkdir -p images/monerod
    docker run --rm --platform "linux/$([[ $monero_arch == x86_64 ]] && echo amd64 || echo arm64)" -e MONERO_ARCH="$monero_arch" \
        -v "$PWD/..:/workspace:ro" -v "$PWD/images/monerod:/out" -v lez-build-monero-cache:/cache \
        debian:trixie-slim@sha256:f6b08b09a05725f9431502d3b5714f5c4576e82c1a84fa1debe0c24a7e0c3ec4 bash -c '
        set -euo pipefail
        apt-get update -qq && apt-get install -qq -y --no-install-recommends \
            bzip2 ca-certificates curl git gnupg jq ripgrep >/dev/null
        # (from a copy outside the checkout: its git ls-remote must not take a
        # worktree'"'"'s .git file for a repository)
        mkdir -p /verify/scripts /verify/tests/e2e
        cp /workspace/scripts/verify-monero-release.sh /verify/scripts/
        cp -r /workspace/tests/e2e/monero /verify/tests/e2e/
        MONERO_CACHE_DIR=/cache MONERO_BUILD_CONTEXT=/out/verified MONERO_PROVENANCE_EVIDENCE=/out/provenance.json \
            /verify/scripts/verify-monero-release.sh
        mv /out/verified/bin /out/bin && rmdir /out/verified
        chown -R "$(stat -c %u:%g /out)" /out/bin /out/provenance.json'
fi
# the image's Dockerfile, the isolated lane's, inside the build context
# (compose.yaml, monerod; up.sh refreshes it before each build)
[[ "${LEZ_MONERO:-0}" != 1 ]] || install -m 0644 ../tests/e2e/monero/Dockerfile images/monerod/Dockerfile

# ---- lez-services: LEZ v0.4.1's sequencer and indexer ----------------------
# Release builds of the pinned tag with its own toolchain (rust 1.98.1, feature
# `prove`), and r0vm at risc0 v3.1.0 (scripts/from-scratch.sh build:lez-services,
# build:r0vm).
if [[ ! -x images/lez-services/sequencer_service || ! -x images/lez-services/indexer_service ]]; then
    cat >&2 <<'MISSING'
Build the LEZ v0.4.1 services first (scripts/from-scratch.sh --only build:lez-services, --only stage):
  git clone --branch v0.4.1 https://github.com/logos-blockchain/logos-execution-zone.git
  cargo +1.98.1 build --locked --release --features prove -p sequencer_service -p indexer_service
  r0vm 3.1.0 (risc0 v3.1.0)
Then copy:
  <target>/release/sequencer_service  -> images/lez-services/
  <target>/release/indexer_service    -> images/lez-services/
  <r0vm>                              -> images/lez-services/
MISSING
    exit 1
fi

# ---- lez-network-module: the Bedrock genesis tool ---------------------------
# logos-blockchain-tools-genesis from logos-blockchain 0.4.0 (from-scratch.sh
# build:bedrock-tools); the node is the released blockchain_module, installed
# into the Basecamp bundle with the release set below.
if [[ ! -x images/lez-network-module/logos-blockchain-tools-genesis ]]; then
    cat >&2 <<'MISSING'
Build the Bedrock genesis tool (scripts/from-scratch.sh --only build:bedrock-tools, --only stage):
  provision/data/bedrock-tools/logos-blockchain-tools-genesis -> images/lez-network-module/
MISSING
    exit 1
fi

# ---- role Nodes: separate native-arm64 image payloads ---------------------
if [[ ! -x images/maker-node/lez-maker-node \
   || ! -x images/maker-node/lez-maker-cli \
   || ! -x images/maker-node/lez-runtime-healthcheck \
   || ! -x images/taker-node/lez-taker-node \
   || ! -x images/taker-node/lez-taker-cli \
   || ! -x images/taker-node/lez-taker-registry-init \
   || ! -x images/taker-node/lez-runtime-healthcheck \
   || ! -x images/maker-node/lez-btc-maker-actor \
   || ! -x images/taker-node/lez-btc-taker-actor \
   || ! -x images/maker-node/lez-bridge-sidecar \
   || ! -x images/maker-node/lez-escrow-claim-probe \
   || ! -x images/maker-node/lez-custody-credit-probe \
   || ! -x images/taker-node/lez-bridge-sidecar \
   || ! -x images/lez-services/lez-runtime-healthcheck ]]; then
    cat >&2 <<'MISSING'
Build the workspace binaries natively (repo root):
  cargo build --locked --bins -p lez-maker-node -p lez-taker-node \
    -p lez-runtime-healthcheck
Then copy target/debug/{lez-maker-cli,lez-maker-node,
lez-runtime-healthcheck} -> images/maker-node/ and
target/debug/{lez-taker-cli,lez-taker-node,
lez-taker-registry-init,lez-runtime-healthcheck} -> images/taker-node/.
Also copy target/debug/lez-runtime-healthcheck -> images/lez-services/.
The Node-owned Bitcoin lifecycle (ADR 0213) also needs the actor programs
(cargo build --locked -p btc-reference-actor --bins ->
images/maker-node/lez-btc-maker-actor, images/taker-node/lez-btc-taker-actor)
and the LEZ role sidecar, which links libpython3.12 and is built in the
ephemeral builder image (scripts/from-scratch.sh --only build ->
provision/data/sidecar/lez-bridge-sidecar -> both node images, and the
test-only provision/data/sidecar/lez-{escrow-claim,custody-credit}-probe -> images/maker-node/).
MISSING
    exit 1
fi

# ---- role Node payload packages: what each role's image installs -----------
# The executables above, packaged with the role's plugin (lez_maker_node,
# lez_taker_node) by scripts/package-role-node.sh (from-scratch.sh --only stage).
if [[ "${LEZ_STAGE_SKIP_BASECAMP_UI:-0}" != 1 ]]; then
    for role in maker taker; do
        if [[ ! -f "images/$role-node/lez_${role}_node.lgx" ]]; then
            cat >&2 <<MISSING
Package the $role Node (the plugin from from-scratch.sh --only build:role-node-modules):
  scripts/package-role-node.sh $role <provision>/lez_${role}_node/lez_${role}_node-plugin.lgx images/$role-node/lez_${role}_node.lgx
MISSING
            exit 1
        fi
    done
fi

# ---- lez-wallet-module: the LEZ wallet module + market bootstrap tools -------
# Staged by from-scratch.sh's stage phase from provision/data; the release
# workflow's images job stages them from its build artifacts the same way.
if [[ ! -f images/lez-wallet-module/lez_core.lgx \
   || ! -x images/lez-wallet-module/lez-escrow-deployer \
   || ! -x images/lez-wallet-module/lez-genesis-identity ]]; then
    cat >&2 <<'MISSING'
Stage the LEZ wallet module and the market bootstrap tools (scripts/from-scratch.sh --only stage):
  provision/data/lez_core/lez_core.lgx                             -> images/lez-wallet-module/
  provision/data/escrow-artifact/debug/lez-escrow-deployer         -> images/lez-wallet-module/
  provision/data/genesis-identity/lez-genesis-identity            -> images/lez-wallet-module/
MISSING
    exit 1
fi

# ---- basecamp-ui/assets: nix outputs (flake, aarch64-linux) ----------------
# LEZ_STAGE_SKIP_BASECAMP_UI=1 lets a host without the Nix outputs stage
# everything else (the release workflow builds basecamp-ui on its own runner).
if [[ "${LEZ_STAGE_SKIP_BASECAMP_UI:-0}" == 1 ]]; then
    log "skipping basecamp-ui assets (LEZ_STAGE_SKIP_BASECAMP_UI=1)"
elif [[ "${LEZ_API_ONLY:-0}" != 1 && ! -d images/basecamp-ui/assets/bundle ]]; then
    cat >&2 <<'MISSING'
Build with the pinned flakes (nix, experimental-features enabled), or run
scripts/from-scratch.sh --only nix and --only stage, which do all of this:
  nix build path:../basecamp#bin-bundle-dir-inspector -o bundle
  nix build path:../basecamp#logos-qt-mcp -o qt-mcp
  nix build path:apps/basecamp#lez-maker-ui-lgx-portable -o maker-lgx
  nix build path:apps/basecamp#lez-taker-ui-lgx-portable -o taker-lgx
  nix build path:apps/basecamp#lez-network-ui-lgx-portable -o network-lgx
  nix build github:logos-co/logos-chat-module/<rev in apps/basecamp/flake.lock>#lgx-portable -o chat-lgx
  nix build github:logos-co/logos-delivery-module/<rev in apps/basecamp/flake.lock>#lgx-portable -o delivery-lgx
Then copy:
  bundle/     -> images/basecamp-ui/assets/bundle
  qt-mcp/     -> images/basecamp-ui/assets/qt-mcp
pin the release set's dependencies and install it (the desks, Chat, Delivery,
lez_core, lez_swap_node, blockchain_module 0.4.0 (logos-modules-release,
sha256-pinned in from-scratch.sh) and both lez_<role>_node packages):
  scripts/pin-package-dependencies.sh --out images/basecamp-ui/assets/packages <every .lgx>
  scripts/stage-basecamp-package.sh images/basecamp-ui/assets/packages/<module>.lgx module
  scripts/stage-basecamp-package.sh images/basecamp-ui/assets/packages/lez_atomic_swap_maker.lgx maker
  scripts/stage-basecamp-package.sh images/basecamp-ui/assets/packages/lez_atomic_swap_taker.lgx taker
  scripts/stage-basecamp-package.sh images/basecamp-ui/assets/packages/lez_network.lgx network
MISSING
    exit 1
fi

log "all payloads staged"
