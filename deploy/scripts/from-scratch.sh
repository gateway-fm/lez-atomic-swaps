#!/usr/bin/env bash
# from-scratch.sh — bring the whole local LEZ ↔ BTC swap environment up from
# nothing, reproducibly, on an arm64 host (macOS with Docker Desktop, or Linux
# with Docker) or an x86_64 Linux host: prerequisites, pinned sources, every image payload built in
# throwaway containers, the settlement market, the stack, and each party's desk.
#
#   deploy/scripts/from-scratch.sh [--workspace DIR] [--swap] [--evidence] [--only PHASE]
#
# PHASE is one of the phases below, or one build step on its own
# (`--only build:rapidsnark`, `build:lez-services`, `build:r0vm`,
# `build:escrow`, `build:sidecar`, `build:wallet-module`, `build:zebrad-module`, `build:swap-node-module`,
# `build:role-node-modules`, `build:bedrock-tools`, `build:blockchain-module`, `build:genesis-identity`, `build:identities`); that is how the
# release workflow spreads the cold build over several runners.
#
# Every phase is idempotent: it checks what already exists and does only the
# missing work, so a rerun after a failure continues where it stopped.
#
#   host      docker, jq, git, curl, openssl, xxd (Homebrew on macOS, with its
#             bash and coreutils: scripts/host.sh)
#   sources   pinned checkouts next to this repo (the "workspace")
#   nix       Basecamp bundle, qt-mcp, the release packages (lgx-portable) of
#             the role desks, the LEZ Network desk, the Zcash Node desk, Chat
#             and Delivery
#   rust      Node binaries and Bitcoin actors in the pinned rust image
#   build     LEZ services, the Bedrock genesis tool, r0vm, rapidsnark, the
#             escrow artifact and deployer, the LEZ sidecar and the wallet
#             identities, each in one `docker run --rm` of the ephemeral
#             builder image (deploy/builder); the released blockchain_module
#   stage     Bitcoin Core, LEZ services, the genesis tool, r0vm, sidecar into the image contexts;
#             each role's Node payload package (package-role-node.sh); the
#             release set with pinned dependencies (pin-package-dependencies.sh)
#             installed into the Basecamp contexts (stage-basecamp-package.sh)
#   stack     gen-config → compose build → up → market bootstrap → UI suites
#   --evidence skips UI/Nix, uses fast timing, and prepares the API scenarios.
#   swap      (--swap) one full BTC → LEZ swap through the two Basecamp apps
#
# Long cold steps on Apple silicon: Nix closures (~15 min from the Logos cache),
# LEZ services (~40 min), the Bedrock genesis tool (~10 min), the guest ELF
# (~10 min); the prover toolchain comes with the builder image. Registries and build targets live in named Docker volumes
# (lez-build-*), outputs in the provision directory, so a rerun takes minutes.
# No long-lived container is left behind and nothing holds the host Docker
# socket except the reproducible guest build, for the duration of that run.
#
# LEZ_TEST_HOOKS=1 builds the Taker Node and the LEZ sidecar with their devnet
# test hooks (feature test-hooks: a skewed clock, a cheating Taker, a punish
# nonce thief, holds of a claim's preparation and submission), which the
# adversarial XMR scenarios and zec-kill-maker-claim need; off by default.
# LEZ_RELEASE_BUILD (set by the release workflows) refuses it, and a crate built
# with test-hooks while LEZ_RELEASE_BUILD is set does not compile.
set -euo pipefail

DEPLOY_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REPO_ROOT="$(cd "$DEPLOY_ROOT/.." && pwd)"
WORKSPACE="$(cd "$REPO_ROOT/.." && pwd)"
# shellcheck source=host.sh
source "$DEPLOY_ROOT/scripts/host.sh"
RUN_SWAP=0
EVIDENCE_MODE=0
ONLY=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --workspace) WORKSPACE="$(mkdir -p "$2" && cd "$2" && pwd)"; shift 2 ;;
    --swap) RUN_SWAP=1; shift ;;
    --evidence) EVIDENCE_MODE=1; export LEZ_API_ONLY=1 LEZ_TIMING_PROFILE=fast; shift ;;
    --only) ONLY="$2"; shift 2 ;;
    -h|--help) sed -n 2,26p "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 64 ;;
  esac
done
if [[ "$EVIDENCE_MODE" == 1 ]] && ! git -C "$REPO_ROOT" diff --quiet HEAD --; then
  echo "commit tracked changes before building swap evidence" >&2
  exit 1
fi
if [[ "$EVIDENCE_MODE" == 1 && ( "$RUN_SWAP" == 1 || "$ONLY" == swap ) ]]; then
  echo "--evidence runs API scenarios; --swap requires the full UI stack" >&2
  exit 64
fi

# ---- pins -------------------------------------------------------------------
# The LEZ release the sequencer, the indexer, the escrow guest and the sidecar
# are on, and the Rust toolchain its rust-toolchain.toml names.
readonly LEZ_SOURCE_TAG=v0.4.1
readonly LEZ_SOURCE_COMMIT=347821138182b9daf09b5a8472ef003d959f51b2
readonly LEZ_RUST=1.98.1
readonly BASECAMP_TAG=0.2.0
readonly BASECAMP_COMMIT=48b26c0d33573b5dd3695ae5868b04328f79e5c6
readonly NIX_IMAGE="nixos/nix:2.30.2@sha256:7894650fb65234b35c80010e6ca44149b70a4a216118a6b7e5c6f6ae377c8d21"
readonly RUST_IMAGE="rust:1.96.0-bookworm"
# RISC Zero as LEZ v0.4.1 builds with it (lez/docker/risc0-base.Dockerfile
# there): r0vm and cargo-risczero at the tag, the guest Rust toolchain. The
# builder image carries all three (deploy/builder/Dockerfile, the same pins).
readonly RISC0_TAG=v3.1.0
readonly RISC0_RUST_VERSION=1.94.1
# Bedrock, the chain LEZ inscribes its blocks on: logos-blockchain 0.4.0, the
# release LEZ v0.4.1's Cargo.lock resolves (tag 0.4.0, 445493b0). Its node
# runs as the released blockchain_module 0.4.0 (below, BLOCKCHAIN_MODULE_*);
# the release ships no genesis tool, so build:bedrock-tools builds only
# logos-blockchain-tools-genesis from the tag, with the Rust toolchain the
# tag's rust-toolchain.toml names.
readonly LOGOS_BLOCKCHAIN_TAG=0.4.0
readonly LOGOS_BLOCKCHAIN_COMMIT=445493b010c45601f4f38fb99e4b124f0668aa1c
readonly LOGOS_BLOCKCHAIN_RUST=1.100.0
# The Bedrock node as a Logos module: the released blockchain_module a Basecamp
# user installs (logos-co/logos-modules-release blockchain_module-v0.4.0, node
# 0.4.0), a runtime module of the LEZ Network desk's Basecamp. Fetched once,
# checked against this digest, unpacked, never executed on the host.
readonly BLOCKCHAIN_MODULE_VERSION=0.4.0
readonly BLOCKCHAIN_MODULE_SHA256=e10d8cca1a11cd5e3886c9d7ca44a00d5f2aafd2a3c490509607901571d1aa5b
# The Logos rapidsnark release of this host's architecture, the two assets and
# digests deploy/builder/Dockerfile pins (tests/test_from_scratch_host.py holds
# the two files to the same values).
readonly RAPIDSNARK_RELEASE="https://github.com/logos-blockchain/logos-blockchain-rust-rapidsnark/releases/download/rapidsnark-pic-v0.0.8"
case "$(uname -m)" in
  x86_64|amd64)
    readonly RAPIDSNARK_URL="$RAPIDSNARK_RELEASE/rapidsnark-linux-x86_64-pic-v0.0.8.zip"
    readonly RAPIDSNARK_LIB_SHA256="d4133227f845ff5bfa3672eb5b9c018a6a086bfa164b176bdaf76949c7d1f423" ;;
  *)
    readonly RAPIDSNARK_URL="$RAPIDSNARK_RELEASE/rapidsnark-linux-aarch64-pic-v0.0.8.zip"
    readonly RAPIDSNARK_LIB_SHA256="43553a6ae796621c63837829fb8b35c46cd8f0ffdb1d88f3761eb10ddbe59657" ;;
esac
# The escrow guest's pins come from the commit under test
# (lez/escrow/methods/guest/deployment-manifest.toml), so the artifact, the
# market bootstrap and the swaps agree on one program: its image id (what a
# program header must carry) and the SHA-256 of its program binary.
pinned() { sed -n "s/^${1} = \"\([0-9a-f]\{64\}\)\"$/\1/p" "$REPO_ROOT/lez/escrow/methods/guest/deployment-manifest.toml" | head -1; }
ESCROW_IMAGE_ID="$(pinned image_id)"
GUEST_BINARY_SHA256="$(pinned binary_sha256)"
[[ "$ESCROW_IMAGE_ID" =~ ^[0-9a-f]{64}$ && "$GUEST_BINARY_SHA256" =~ ^[0-9a-f]{64}$ ]] || { echo "cannot read the escrow pins" >&2; exit 1; }
readonly ESCROW_IMAGE_ID GUEST_BINARY_SHA256
# The builder image under this host's name for it: another stack's images on
# the same host (LEZ_IMAGE_PREFIX) keep their own builder, which may carry
# another LEZ release's toolchains.
readonly BUILDER_IMAGE="${LEZ_IMAGE_PREFIX:-lez}-builder:local"
readonly BUILDER_LOCK="$DEPLOY_ROOT/builder/image.lock"
# The four settlement wallets, the two accounts of the finality heartbeat
# (sender and recipient; never a role's or a wallet's account) and the account
# that pays for the escrow program's deployment, and funder-01, which pays a
# wallet the genesis left out (LEZ_BOOTSTRAP_DEFER_FUNDING) later. gen-config.sh
# funds each at genesis from the `initial_key` its identity names.
readonly WALLETS=(maker-munich-01 maker-basel-02 taker-zurich-01 taker-limmat-02 heartbeat-pulse-01 heartbeat-echo-02 escrow-deployer-01 funder-01)

# Workspace layout. Hosts provisioned before the ephemeral builder keep their
# market root under runner-work/; a fresh workspace uses market/ directly.
LEZ_SOURCE="$WORKSPACE/lez-source"
[[ -d "$LEZ_SOURCE/.git" ]] || [[ ! -d "$WORKSPACE/runner-work/lez-source/.git" ]] || LEZ_SOURCE="$WORKSPACE/runner-work/lez-source"
MARKET_ROOT="$WORKSPACE/market"
[[ -d "$MARKET_ROOT/identities" ]] || [[ ! -d "$WORKSPACE/runner-work/market/identities" ]] || MARKET_ROOT="$WORKSPACE/runner-work/market"
PROVISION="$WORKSPACE/provision/data"
if [[ "$EVIDENCE_MODE" == 1 ]]; then
  # Fresh workspaces must not inherit another checkout's wallets/Node stores.
  evidence_id="$(printf '%s' "$REPO_ROOT:$WORKSPACE" | shasum -a 256 | cut -c1-12)"
  evidence_prefix="lez-evidence-$evidence_id"
  # Resume this checkout/workspace's existing state regardless of its label.
  if [[ -f "$DEPLOY_ROOT/runtime/runtime.env" ]]; then
    saved_prefix="$(sed -n 's/^LEZ_VOLUME_PREFIX=//p' "$DEPLOY_ROOT/runtime/runtime.env" | head -1)"
    [[ "$saved_prefix" != *"-$evidence_id" ]] || evidence_prefix="$saved_prefix"
  fi
  export LEZ_VOLUME_PREFIX="${LEZ_VOLUME_PREFIX:-$evidence_prefix}"
fi
BASECAMP_SRC="$WORKSPACE/basecamp"
ASSETS="$DEPLOY_ROOT/images/basecamp-ui/assets"

log() { printf '\n[%s %s] %s\n' "$(date -u +%H:%M:%S)" "${PHASE:-}" "$*"; }
fail() { echo "from-scratch failed: $*" >&2; exit 1; }

# The devnet's test hooks: only on request, never in a release build.
case "${LEZ_TEST_HOOKS:-0}" in 0|1) ;; *) fail "LEZ_TEST_HOOKS is 0 or 1, not '${LEZ_TEST_HOOKS}'" ;; esac
if [[ "${LEZ_TEST_HOOKS:-0}" == 1 && -n "${LEZ_RELEASE_BUILD:-}" ]]; then
  fail "LEZ_TEST_HOOKS=1 builds the devnet test hooks, which no release build (LEZ_RELEASE_BUILD) may carry"
fi
# The release mark goes into each build container, where the crates with
# test hooks refuse to compile them under it.
release_build_env=()
[[ -z "${LEZ_RELEASE_BUILD:-}" ]] || release_build_env=(-e "LEZ_RELEASE_BUILD=$LEZ_RELEASE_BUILD")
phase_wanted() { [[ -z "$ONLY" || "$ONLY" == "$1" || ( "$1" == build && "$ONLY" == build:* ) ]]; }
build_step_wanted() { [[ -z "$ONLY" || "$ONLY" == build || "$ONLY" == "build:$1" ]]; }

# ---- host ---------------------------------------------------------------------
phase_host() {
  PHASE=host
  # arm64 (macOS with Docker Desktop, Linux) and x86_64 Linux: the builder
  # image, the Nix packages and the pins below exist for both.
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64|Linux-aarch64|Linux-arm64|Linux-x86_64) ;;
    *) fail "this environment is built for arm64 hosts and for x86_64 Linux, not $(uname -s) $(uname -m)" ;;
  esac
  if [[ "$(uname -s)" == "Darwin" ]]; then
    command -v brew >/dev/null || fail "install Homebrew first: https://brew.sh"
    for formula in jq git curl openssl python3; do
      command -v "$formula" >/dev/null || { log "installing $formula"; brew install "${formula/python3/python}"; }
    done
    # regress.sh bounds every test with coreutils `timeout`; macOS has none
    command -v timeout >/dev/null || { log "installing coreutils"; brew install coreutils; }
    if ! command -v docker >/dev/null; then
      log "installing Docker Desktop"
      brew install --cask docker
    fi
    if ! docker info >/dev/null 2>&1; then
      log "starting Docker Desktop"
      open -a Docker
    fi
  else
    for tool in docker jq git curl openssl xxd python3; do
      command -v "$tool" >/dev/null || fail "install $tool (apt: docker.io jq git curl openssl xxd)"
    done
  fi
  command -v shasum >/dev/null || fail "shasum is required (Debian/Ubuntu: libdigest-sha-perl)"
  command -v xxd >/dev/null || fail "xxd is required (part of vim on macOS)"
  for _ in $(seq 1 60); do docker info >/dev/null 2>&1 && break; sleep 5; done
  docker info >/dev/null 2>&1 || fail "the Docker daemon did not come up"
  docker compose version >/dev/null || fail "docker compose plugin is required"
  log "docker $(docker version -f '{{.Server.Version}}') ready; workspace $WORKSPACE"
}

# ---- sources -------------------------------------------------------------------
clone_pinned() { # clone_pinned <url> <ref> <commit> <dir>
  local url="$1" ref="$2" commit="$3" dir="$4"
  if [[ ! -d "$dir/.git" ]]; then
    log "cloning $url@$ref"
    git clone --quiet --branch "$ref" --single-branch "$url" "$dir"
  fi
  [[ "$(git -C "$dir" rev-parse HEAD)" == "$commit" ]] || fail "$dir is not at $commit"
}

# Fixes this repository carries on top of a pinned checkout
# (deploy/builder/patches/<pin>/*.patch), applied to the working tree in
# order; HEAD stays the pinned commit. Idempotent: an applied patch is skipped.
apply_source_patches() { # apply_source_patches <dir> <patch-dir>
  local dir="$1" patch_dir="$2" patch
  for patch in "$patch_dir"/*.patch; do
    [[ -e "$patch" ]] || continue
    if git -C "$dir" apply --check --reverse "$patch" >/dev/null 2>&1; then continue; fi
    git -C "$dir" apply "$patch" || fail "$(basename "$patch") does not apply to $dir"
    log "applied $(basename "$patch") to $dir"
  done
}

# One digest over the pinned commit and its patch set (there may be none), so
# a build knows the sources it was made from changed: a moved pin must rebuild
# on a host that already holds the previous pin's binaries.
source_patch_stamp() { # source_patch_stamp <patch-dir>
  { echo "$LEZ_SOURCE_COMMIT"; cat -- "$1"/*.patch 2>/dev/null || true; } | sha256sum | cut -c1-16
}

phase_sources() {
  PHASE=sources
  mkdir -p "$PROVISION" "$MARKET_ROOT"
  chmod 0700 "$MARKET_ROOT"
  clone_pinned https://github.com/logos-blockchain/logos-execution-zone.git \
    "$LEZ_SOURCE_TAG" "$LEZ_SOURCE_COMMIT" "$LEZ_SOURCE"
  apply_source_patches "$LEZ_SOURCE" "$DEPLOY_ROOT/builder/patches/lez-$LEZ_SOURCE_TAG"
  if [[ "$EVIDENCE_MODE" != 1 ]]; then
    clone_pinned https://github.com/logos-co/logos-basecamp.git \
      "$BASECAMP_TAG" "$BASECAMP_COMMIT" "$BASECAMP_SRC"
  fi
  log "sources pinned"
}

# ---- nix -----------------------------------------------------------------------
# Builds run in the pinned Nix image with a persistent store volume. The image's
# own /nix seeds the volume on first use; /bin/sh is relinked because the
# image's link can predate the store the volume carries.
# NIX_CONFIG passes through by name to every Nix container: CI sets it to
# `access-tokens = github.com=<the job token>` so github: fetches are not
# rate limited; it never appears on a command line or in the store.
nix_build() { # nix_build <output-link-name> <flake-ref> [extra nix args...]
  local name="$1" ref="$2" cpus=(); shift 2
  # LEZ_BUILD_CPUS caps the build container's CPUs, as for build:zebrad-module.
  [[ -z "${LEZ_BUILD_CPUS:-}" ]] || cpus=(--cpus "$LEZ_BUILD_CPUS")
  docker run --rm "${cpus[@]}" -v lez-nix-store-arm:/nix -v "$REPO_ROOT:/workspace:ro" \
    -v "$BASECAMP_SRC:/src/basecamp:ro" -v "$ASSETS/.nix-out:/out" \
    -e NIX_CURL_FLAGS='--user-agent lez-from-scratch/1.0' -e NIX_CONFIG "$NIX_IMAGE" bash -c '
      set -e
      [[ -x /bin/sh ]] || ln -sf "$(ls -d /nix/store/*-bash-5*/bin/bash | head -1)" /bin/sh
      # Unsandboxed builds refuse to start while a stray HOME from an earlier
      # derivation exists; clear it and retry.
      for attempt in 1 2 3 4; do
        rm -rf /homeless-shelter
        nix --extra-experimental-features "nix-command flakes" \
          --option build-users-group "" --option sandbox false \
          build -L --accept-flake-config --no-update-lock-file "$@" && exit 0
      done
      exit 1' _ "$ref" -o "/out/$name" "$@" 2>&1 | tee "$ASSETS/.nix-out/$name.log" | { grep -v '^warning:' || true; } | tail -5
  # (`grep -v` exits 1 when it selects nothing; a build that is already in the
  # store prints nothing, which must not read as a failure under pipefail.)
  if [[ ! -L "$ASSETS/.nix-out/$name" ]]; then
    # The full build log is kept next to the output link; show its tail so a
    # failure on a CI runner is diagnosable from the job log alone.
    echo "--- last 60 lines of $ASSETS/.nix-out/$name.log ---" >&2
    tail -60 "$ASSETS/.nix-out/$name.log" >&2 || true
    fail "nix build of $ref produced no output link"
  fi
}

nix_export() { # nix_export <output-link-name> <destination-dir>
  local name="$1" dest="$2"
  rm -rf "$dest"; mkdir -p "$dest"
  docker run --rm -v lez-nix-store-arm:/nix -v "$ASSETS/.nix-out:/out:ro" "$NIX_IMAGE" \
    bash -c 'tar -C "$(readlink -f "/out/$1")" -cf - .' _ "$name" | tar -C "$dest" -xf -
  chmod -R u+rwX "$dest"
}

phase_nix() {
  PHASE=nix
  mkdir -p "$ASSETS/.nix-out"
  local chat_rev; chat_rev="$(jq -r '.nodes.chat_module.locked.rev' "$REPO_ROOT/apps/basecamp/flake.lock")"
  if [[ ! -x "$ASSETS/bundle/bin/LogosBasecamp" ]]; then
    log "building the Basecamp inspector bundle (path:/src/basecamp#bin-bundle-dir-inspector)"
    nix_build bundle "path:/src/basecamp#bin-bundle-dir-inspector"
    nix_export bundle "$ASSETS/bundle"
  fi
  if [[ ! -d "$ASSETS/qt-mcp" ]]; then
    log "building qt-mcp"
    nix_build qt-mcp "path:/src/basecamp#logos-qt-mcp"
    nix_export qt-mcp "$ASSETS/qt-mcp"
  fi
  # The desks' release packages (lgx-portable: variant linux-amd64/linux-arm64,
  # what logosctl and Basecamp install) are rebuilt when apps/basecamp changed
  # since they were built (the tree hash of the checkout, plus a digest of
  # uncommitted edits). The stage phase pins their dependencies and installs
  # them into the image contexts (pin-package-dependencies.sh).
  local role sources
  # The package is architecture-specific, so the stamp carries the host
  # architecture too: otherwise a package built on one architecture is kept on
  # another and Basecamp silently drops the role modules.
  sources="$(git -C "$REPO_ROOT" rev-parse "HEAD:apps/basecamp" 2>/dev/null || echo none)-$(git -C "$REPO_ROOT" diff HEAD -- apps/basecamp | sha256sum | cut -c1-12)-$(uname -m)"
  # maker and taker: the role desks; network: the LEZ Network desk, which hosts
  # the LEZ network's Bedrock node (blockchain_module) in its Basecamp; zcash:
  # the Zcash Node desk, which hosts the devnet's Zcash node (zebrad_module) in
  # its Basecamp.
  for role in maker taker network zcash; do
    if ! ls "$ASSETS/.nix-out/$role-lgx-portable"/*.lgx >/dev/null 2>&1 \
       || [[ "$(cat "$ASSETS/.nix-out/$role-lgx-portable/.sources" 2>/dev/null)" != "$sources" ]]; then
      log "building the $role package (lgx-portable)"
      nix_build "$role-lgx" "path:/workspace/apps/basecamp#lez-$role-ui-lgx-portable"
      nix_export "$role-lgx" "$ASSETS/.nix-out/$role-lgx-portable"
      echo "$sources" > "$ASSETS/.nix-out/$role-lgx-portable/.sources"
    fi
  done
  # Chat and its Delivery runtime, the releases the desks are built against
  # (apps/basecamp/flake.lock), as release packages too. Each is built from its
  # own flake so its binary cache (nixConfig) applies.
  # chat_module is built from a scratch copy of its pinned commit with
  # builder/patches/logos-chat-module applied (ChatConfig.delivery_config).
  local module ref delivery_rev chat_src="$ASSETS/.nix-out/chat_module-src"
  local chat_patches="$DEPLOY_ROOT/builder/patches/logos-chat-module"
  delivery_rev="$(jq -r '.nodes["logos-delivery-module"].locked.rev' "$REPO_ROOT/apps/basecamp/flake.lock")"
  for module in chat_module delivery_module; do
    ref="path:/out/chat_module-src#lgx-portable@$chat_rev+$(cat "$chat_patches"/*.patch | sha256sum | cut -c1-16)"
    [[ "$module" == delivery_module ]] && ref="github:logos-co/logos-delivery-module/$delivery_rev#lgx-portable"
    if ! ls "$ASSETS/.nix-out/$module-lgx-portable"/*.lgx >/dev/null 2>&1 \
       || [[ "$(cat "$ASSETS/.nix-out/$module-lgx-portable/.sources" 2>/dev/null)" != "$ref-$(uname -m)" ]]; then
      log "building $module ($ref)"
      if [[ "$module" == chat_module ]]; then
        rm -rf "$chat_src"; git init -q "$chat_src"
        git -C "$chat_src" fetch -q --depth 1 https://github.com/logos-co/logos-chat-module.git "$chat_rev"
        git -C "$chat_src" checkout -q FETCH_HEAD
        apply_source_patches "$chat_src" "$chat_patches"
      fi
      # The out-link and the export directory must not share a name: the
      # export replaces its destination, which would delete the link first.
      nix_build "$module-lgx" "${ref%@*}"
      nix_export "$module-lgx" "$ASSETS/.nix-out/$module-lgx-portable"
      echo "$ref-$(uname -m)" > "$ASSETS/.nix-out/$module-lgx-portable/.sources"
    fi
  done
  log "Basecamp bundle and release packages built"
}

# ---- rust ----------------------------------------------------------------------
phase_rust() {
  PHASE=rust
  # Each role's Node and what it runs, packaged by the stage phase
  # (package-role-node.sh); the Taker image also takes the two zec-local-poc
  # tools: -identity (gen-config.sh: zebra's miner address) and the test payer
  # -transfer (node-e2e.py pays the Taker's Zcash key with it).
  local bins=(maker-node/lez-maker-node maker-node/lez-maker-cli maker-node/lez-maker-chat-gateway maker-node/lez-logos-price-worker
    maker-node/lez-runtime-healthcheck maker-node/lez-btc-maker-actor maker-node/lez-zec-maker-actor
    maker-node/lez-xmr-maker-actor maker-node/xmr-reference-monero-fund maker-node/xmr-reference-tag15
    maker-node/xmr-reference-tag15-finalized maker-node/xmr-reference-monero-refund
    maker-node/xmr-reference-monero-verify maker-node/xmr-reference-tag17
    taker-node/lez-taker-node taker-node/lez-taker-cli taker-node/lez-taker-chat-gateway
    taker-node/lez-taker-registry-init
    taker-node/lez-runtime-healthcheck taker-node/lez-btc-taker-actor taker-node/lez-zec-taker-actor
    taker-node/zec-local-poc-identity taker-node/zec-local-poc-transfer
    zebra-module/lez-runtime-healthcheck
    lez-services/lez-runtime-healthcheck)
  # Always ask Cargo to validate the source; staged executables may belong to
  # a different checkout. Its dependency/target cache still makes reruns cheap.
  # No incremental compilation: a throwaway container builds each checkout
  # once, and the incremental directory would only grow in the cache volume.
  local b role
  for b in "${bins[@]}"; do mkdir -p "$DEPLOY_ROOT/images/${b%/*}"; done
  log "building the role Node binaries and Bitcoin actors in $RUST_IMAGE"
  # LEZ_TEST_HOOKS=1: the devnet test hooks of the Taker Node (a clock offset,
  # a cheating refund; xmr_supervisor::test_hooks) and of the Maker Node (a
  # hold of Zcash actor activations; actor_supervisor::runtime::test_hooks),
  # never in a release build
  local hooks=""
  [[ "${LEZ_TEST_HOOKS:-0}" != 1 ]] || { hooks=",lez-taker-node/test-hooks,lez-maker-node/test-hooks"; log "with the devnet test hooks (LEZ_TEST_HOOKS=1)"; }
  docker run --rm -v "$REPO_ROOT:/workspace" -v lez-rust-cache:/cache -w /workspace \
    -e CARGO_HOME=/cache/cargo-home -e CARGO_TARGET_DIR=/cache/target -e CARGO_INCREMENTAL=0 \
    -e "LEZ_NODE_HOOKS_FEATURE=$hooks" ${release_build_env[@]+"${release_build_env[@]}"} "$RUST_IMAGE" bash -c '
      set -euo pipefail
      cargo build --locked --bins --features "lez-maker-node/pair-zec,lez-taker-node/pair-zec,lez-maker-node/pair-xmr,lez-taker-node/pair-xmr$LEZ_NODE_HOOKS_FEATURE" -p lez-maker-node -p lez-taker-node -p lez-logos-price-c-api -p lez-runtime-healthcheck -p btc-reference-actor -p zec-reference-actor -p xmr-reference-actor 2>&1 | tail -3
      # the test-only Zcash payer (feature test-payer: the harness pays the
      # Taker its Regtest funding), alone, in every build, a release one too:
      # built with the others, feature unification would put it into the
      # zec-reference-actor library the Nodes and actors link.
      cargo build --locked -p zec-reference-actor --features test-payer --bin zec-local-poc-transfer 2>&1 | tail -3
      for b in '"${bins[*]}"'; do
        install -m 0755 "/cache/target/debug/${b#*/}" "deploy/images/$b"
      done
      chown -R "$(stat -c %u:%g deploy)" deploy/images/maker-node deploy/images/taker-node deploy/images/lez-services'
  for role in maker taker; do
    git -C "$REPO_ROOT" rev-parse HEAD > "$DEPLOY_ROOT/images/$role-node/build-source.txt"
    # what sidecar these Node binaries expect beside them (checked by the image build)
    sidecar_tree_stamp > "$DEPLOY_ROOT/images/$role-node/sidecar-expected.txt"
  done
  log "Node binaries staged"
}

# ---- build ---------------------------------------------------------------------
# Every step is one throwaway container of the builder image. Registries and
# build targets persist in named volumes; outputs land in $PROVISION.
builder_run() { # builder_run [docker run flags...] -- <bash script>
  local flags=() triple=aarch64-linux-gnu
  while [[ "$1" != "--" ]]; do flags+=("$1"); shift; done; shift
  # The image is this host's architecture (the pinned image is published for
  # linux/arm64 and linux/amd64: .github/workflows/builder-image.yml).
  case "$(uname -m)" in x86_64|amd64) triple=x86_64-linux-gnu ;; esac
  # LEZ_BUILD_CPUS caps the build container's CPUs, as for the Nix builds.
  # No incremental state and no debug info: a build directory stays a fraction
  # of its size, and none of these builds is rebuilt incrementally.
  [[ -z "${LEZ_BUILD_CPUS:-}" ]] || flags+=(--cpus "$LEZ_BUILD_CPUS")
  docker run --rm -v "$REPO_ROOT:/workspace" -v "$LEZ_SOURCE:/lez-source" -v "$PROVISION:/provision" \
    -v lez-build-cargo:/cache/cargo -v lez-build-target:/cache/target \
    -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR=/cache/target/workspace \
    -e CARGO_INCREMENTAL=0 -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_PROFILE_TEST_DEBUG=0 \
    -e RAPIDSNARK_LIB_DIR=/provision/rapidsnark-arm \
    -e BINDGEN_EXTRA_CLANG_ARGS="-I/usr/lib/gcc/$triple/13/include" \
    -w /workspace "${flags[@]}" "$BUILDER_IMAGE" bash -c "set -euo pipefail; $*"
}
# Outputs are written as root inside the container (on Linux; Docker Desktop
# maps them to the host user already); hand the builder's own directories to
# the host user and leave anything else in the provision root alone.
own_provision() {
  docker run --rm -v "$PROVISION:/provision" "$BUILDER_IMAGE" bash -c \
    'for d in rapidsnark-arm lez-services tools-arm escrow-artifact escrow-tools sidecar risc0 logos-blockchain-src bedrock-tools blockchain_module genesis-identity; do [[ -e /provision/$d ]] && chown -R "$1" "/provision/$d" 2>/dev/null; done; true' _ "$(id -u):$(id -g)"
}

# The builder image is published by digest (deploy/builder/image.lock, written
# by .github/workflows/builder-image.yml) with the prover toolchain baked in;
# it is pulled once and tagged with the local name every step uses. Without a
# lock, without registry access, or with LEZ_BUILDER_IMAGE=local it is built
# here instead (minutes on x86_64, where RISC Zero publishes its binaries;
# hours on arm64, where the toolchain layer is built from source).
# Either way the image must carry the toolchains this file pins: an image
# pulled or kept from before a pin moved is refused by name, never used.
builder_image_matches_pins() {
  docker run --rm "$BUILDER_IMAGE" bash -c '
    [[ "$(/opt/lez-tools/bin/r0vm --version)" == "risc0-r0vm $1" ]] &&
    [[ "$(/opt/lez-tools/bin/cargo-risczero risczero --version)" == "cargo-risczero $1" ]] &&
    [[ -x "$(echo /opt/lez-tools/risc0/toolchains/v"$2"-rust-*/bin/rustc)" ]] &&
    rustup toolchain list | grep -q "^$3-" && rustup toolchain list | grep -q "^$4-"' \
    _ "${RISC0_TAG#v}" "$RISC0_RUST_VERSION" "$LEZ_RUST" "$LOGOS_BLOCKCHAIN_RUST" >/dev/null 2>&1
}
ensure_builder_image() {
  if docker image inspect "$BUILDER_IMAGE" >/dev/null 2>&1; then
    builder_image_matches_pins && return 0
    fail "$BUILDER_IMAGE does not carry the pinned toolchains (risc0 ${RISC0_TAG#v}, guest rust $RISC0_RUST_VERSION, rust $LEZ_RUST and $LOGOS_BLOCKCHAIN_RUST): docker rmi $BUILDER_IMAGE, then run this again"
  fi
  local pinned=""
  [[ ! -f "$BUILDER_LOCK" ]] || pinned="$(tr -d '[:space:]' < "$BUILDER_LOCK")"
  if [[ "${LEZ_BUILDER_IMAGE:-pinned}" != local && -n "$pinned" ]]; then
    log "pulling the pinned builder image ${pinned##*@}"
    if docker pull -q "$pinned" >/dev/null 2>&1; then
      docker tag "$pinned" "$BUILDER_IMAGE"
      builder_image_matches_pins && return 0
      docker rmi "$BUILDER_IMAGE" >/dev/null 2>&1 || true
      log "the pinned builder image predates this file's toolchain pins (deploy/builder/image.lock); building it locally"
    else
      log "the pinned builder image could not be pulled; building it locally"
    fi
  fi
  log "building the ephemeral builder image"
  docker build -q -t "$BUILDER_IMAGE" "$DEPLOY_ROOT/builder" >/dev/null
  builder_image_matches_pins || fail "the builder image built from $DEPLOY_ROOT/builder does not carry the pinned toolchains"
}

# The image's toolchain becomes the provision directory's: r0vm, rzup and
# cargo-risczero into tools-arm, the rapidsnark libraries into rapidsnark-arm.
# The build steps then find them in place and skip their own builds; their
# version and digest checks still run. tools-arm/risc0.tag says which risc0
# tag the tools are: a provision directory seeded for another LEZ release is
# seeded again.
seed_tools_from_image() {
  [[ ! -x "$PROVISION/tools-arm/bin/cargo-risczero" || ! -f "$PROVISION/rapidsnark-arm/librapidsnark.a" \
     || "$(cat "$PROVISION/tools-arm/risc0.tag" 2>/dev/null)" != "$RISC0_TAG" ]] || return 0
  docker run --rm "$BUILDER_IMAGE" test -x /opt/lez-tools/bin/cargo-risczero 2>/dev/null || return 0
  log "seeding the prover toolchain from the builder image"
  builder_run -- "mkdir -p /provision/tools-arm/bin /provision/rapidsnark-arm;
    cp -a /opt/lez-tools/bin/. /provision/tools-arm/bin/; cp -a /opt/lez-tools/rapidsnark/. /provision/rapidsnark-arm/;
    printf '%s\\n' '$RISC0_TAG' > /provision/tools-arm/risc0.tag"
  own_provision
}

# rapidsnark prover libraries (the Logos fork's release for this host's architecture)
build_rapidsnark() {
  if [[ ! -f "$PROVISION/rapidsnark-arm/librapidsnark.a" ]]; then
    log "fetching the rapidsnark libraries for $(uname -m)"
    builder_run -- "tmp=\$(mktemp -d); curl -fsSL '$RAPIDSNARK_URL' -o \$tmp/r.zip; unzip -qo \$tmp/r.zip -d \$tmp/r;
      mkdir -p /provision/rapidsnark-arm; cp \$(find \$tmp/r -name '*.a') /provision/rapidsnark-arm/"
  fi
  printf '%s  %s\n' "$RAPIDSNARK_LIB_SHA256" "$PROVISION/rapidsnark-arm/librapidsnark.a" | shasum -a 256 --check --strict --quiet ||
    fail "rapidsnark library digest mismatch"
}

# The LEZ v0.4.0 sequencer and indexer (sequencer_service, indexer_service),
# native release builds with the tag's own toolchain and lockfile, from the
# pinned checkout with builder/patches/lez-<tag> applied (phase_sources).
# Feature `prove` is what upstream's own images build with: guest programs run
# in-process from a memoized memory image instead of one r0vm process per
# execution. The programs' ELFs are the ones the tag commits (artifacts/).
build_lez_services() {
  local stamp; stamp="$(source_patch_stamp "$DEPLOY_ROOT/builder/patches/lez-$LEZ_SOURCE_TAG")"
  if [[ ! -x "$PROVISION/lez-services/sequencer_service" || ! -x "$PROVISION/lez-services/indexer_service" \
     || "$(cat "$PROVISION/lez-services/source-patches.stamp" 2>/dev/null)" != "$stamp" ]]; then
    log "building the LEZ $LEZ_SOURCE_TAG sequencer and indexer (rust $LEZ_RUST, release, locked; ~40 min cold)"
    builder_run -e CARGO_INCREMENTAL=0 -- "cd /lez-source; CARGO_TARGET_DIR=/cache/target/lez-$LEZ_SOURCE_TAG cargo +$LEZ_RUST build --locked --release \
      --features prove --package sequencer_service --bin sequencer_service 2>&1 | tail -2;
      CARGO_TARGET_DIR=/cache/target/lez-$LEZ_SOURCE_TAG cargo +$LEZ_RUST build --locked --release \
      --features prove --package indexer_service --bin indexer_service 2>&1 | tail -2;
      mkdir -p /provision/lez-services; install -s -m 0755 /cache/target/lez-$LEZ_SOURCE_TAG/release/sequencer_service \
        /cache/target/lez-$LEZ_SOURCE_TAG/release/indexer_service /provision/lez-services/"
    # Written from inside the builder like the binaries: on a CI runner the
    # provision tree the container creates belongs to root and a host-side
    # write into it is refused (seen on the v0.2.2 release run).
    builder_run -- "printf '%s\\n' '$stamp' > /provision/lez-services/source-patches.stamp"
  fi
}

# LEZ Logos modules built from source. Upstream sources are git submodules under
# third_party/, each at its exact upstream commit and never edited; our additions
# are patch files under builder/patches/<module>/ (0001-lez-*.patch applies to
# logos-execution-zone, the others to the module), applied to a scratch copy here.
# Each module's own flake builds the portable .lgx in a pinned nix container; the
# nix store lives in the lez-build-nix volume.
#   logos-execution-zone-module (lez_core, the LEZ wallet): 0.8.0 (0fd84176, the
#     release that pins LEZ v0.4.1) on LEZ v0.4.1, plus
#     import_public_account(secret hex) over wallet_ffi's own call and
#     sign_public_transaction_message
readonly LEZ_MODULES_LEZ_COMMIT=347821138182b9daf09b5a8472ef003d959f51b2
readonly LEZ_WALLET_MODULE_COMMIT=0fd841766ad6b81e3481b873535a9826b3802161
readonly LEZ_NIX_IMAGE="nixos/nix:2.24.10@sha256:a09d508c2e46d3a4c7205ff3fa0d506d626a5a966c31e879df7efe737e22f003"
# RISC Zero's recursion circuit archive, which LEZ's flake fetches as a
# fixed-output derivation (fetchurl by SHA-256) from RISC Zero's bucket. The
# bucket stopped serving it on 2026-11-23; the same bytes are an asset of this
# project's build-inputs-1 release. build_logos_module puts them into the Nix
# store first, checked against this SHA-256 and under the name the flake's
# fetchurl gives them, so the derivation finds its output present and every
# derivation and output stays as it was. deploy/builder/Dockerfile (for
# risc0-circuit-recursion's build.rs) and build-darwin-packages.sh take the
# same pin.
readonly RISC0_RECURSION_ZKR_SHA256=744b999f0a35b3c86753311c7efb2a0054be21727095cf105af6ee7d3f4d8849
readonly RISC0_RECURSION_ZKR_URL=https://github.com/gateway-fm/lez-atomic-swaps/releases/download/build-inputs-1/risc0-recursion-zkr-744b999f0a35b3c86753311c7efb2a0054be21727095cf105af6ee7d3f4d8849.zip
submodule_at() { # submodule_at <path> <commit>: fail closed on a missing or moved submodule
  local got; got="$(git -C "$REPO_ROOT/$1" rev-parse HEAD 2>/dev/null || true)"
  [[ "$got" == "$2" ]] || fail "$1 is at ${got:-nothing}, expected $2 (git submodule update --init $1)"
}
build_logos_module() { # build_logos_module <out-name> <module submodule> <module commit> <patch dir>
  local name="$1" modpath="$2" commit="$3" patches="$DEPLOY_ROOT/builder/patches/$4" out stamp
  out="$PROVISION/$name"
  submodule_at third_party/logos-execution-zone "$LEZ_MODULES_LEZ_COMMIT"
  submodule_at "$modpath" "$commit"
  stamp="$( { echo "$LEZ_MODULES_LEZ_COMMIT $commit"; cat "$patches"/*.patch; } | sha256sum | cut -c1-16)"
  [[ -f "$out/$name.lgx" && "$(cat "$out/source-patches.stamp" 2>/dev/null)" == "$stamp" ]] && return 0
  log "building $name (LEZ $LEZ_SOURCE_TAG + builder/patches/$4) as a portable lgx in nix (~40 min cold)"
  # The provision tree may belong to root (a builder container made it), so the
  # output directory and the stamp are written from inside the container.
  docker run --rm --ulimit nofile=1048576:1048576 -v lez-build-nix:/nix -v "$PROVISION:/provision" -e NIX_CONFIG \
    -v "$REPO_ROOT/third_party/logos-execution-zone:/up/lez:ro" -v "$REPO_ROOT/$modpath:/up/mod:ro" -v "$patches:/patches:ro" \
    "$LEZ_NIX_IMAGE" sh -euc "
      echo 'experimental-features = nix-command flakes' >> /etc/nix/nix.conf; echo 'max-jobs = 4' >> /etc/nix/nix.conf
      rm -rf /tmp/src; mkdir -p /tmp/src
      tar -C /up/lez --exclude=.git -cf - . | (mkdir /tmp/src/lez && tar -C /tmp/src/lez -xf -)
      tar -C /up/mod --exclude=.git -cf - . | (mkdir /tmp/src/mod && tar -C /tmp/src/mod -xf -)
      for p in /patches/*.patch; do
        case \$(basename \$p) in 0001-lez-*) (cd /tmp/src/lez && git apply \$p) ;; *) (cd /tmp/src/mod && git apply \$p) ;; esac
      done
      zkr=\$(nix-store --print-fixed-path sha256 $RISC0_RECURSION_ZKR_SHA256 $RISC0_RECURSION_ZKR_SHA256.zip)
      nix-store --check-validity \$zkr 2>/dev/null || nix store prefetch-file --name $RISC0_RECURSION_ZKR_SHA256.zip \\
        --expected-hash sha256:$RISC0_RECURSION_ZKR_SHA256 $RISC0_RECURSION_ZKR_URL
      # The Cargo git dependencies are fetched one repository at a time and a
      # fetch can fail (\"Cannot find Git revision ... in ref\", seen for
      # iden3/ffiasm and EspressoSystems/jellyfish on an empty store); what was
      # fetched stays in the store, so the next attempt goes further. A failed
      # attempt prints its whole log.
      for attempt in 1 2 3 4; do
        if nix build -L path:/tmp/src/mod#lgx-portable --override-input logos-execution-zone path:/tmp/src/lez --out-link /tmp/lgx >/tmp/nix-build.log 2>&1; then
          tail -3 /tmp/nix-build.log
        else
          echo \"--- nix build of $name, attempt \$attempt, failed; its log: ---\"; cat /tmp/nix-build.log
        fi
        [ -e /tmp/lgx ] && break
        echo \"nix build of $name: attempt \$attempt produced no package\"
      done
      mkdir -p /provision/$name; cp -L /tmp/lgx/*.lgx /provision/$name/$name.lgx
      printf '%s\\n' '$stamp' > /provision/$name/source-patches.stamp"
}
build_wallet_module() {
  build_logos_module lez_core third_party/logos-execution-zone-module "$LEZ_WALLET_MODULE_COMMIT" logos-execution-zone-module
}
# The Zcash node as a Logos module: logos-zebrad-module (zebrad_module, Zebra
# 7.1.0 in-process through logos-zebra-nix's libzebrad_c), unpatched, at its
# pinned commit, built by its own flake as a portable lgx (variant
# linux-arm64 or linux-amd64: this host's). Upstream publishes no release of
# it, so the package must match the sha256 our build of that commit gave on
# the host's architecture: linux-arm64 and linux-amd64 are pinned; on another
# architecture the build stops after printing the sha256 it got.
# A cold build compiles Zebra (16 min on 4 cores of an M-series Mac).
# LEZ_BUILD_CPUS caps the build container's CPUs; the container is named
# <LEZ_BUILD_CONTAINER_PREFIX>-zebrad-module (default lez-build).
readonly ZEBRAD_MODULE_COMMIT=ab43ad345ea9d89ceb08750f46621389262eb508
readonly ZEBRAD_MODULE_SHA256_AARCH64=59047d1e8c0141d2e36a83144f59cd2d121355b031816df58293f66ebcea486c
readonly ZEBRAD_MODULE_SHA256_X86_64=08b6afdb92821117bba85ca733dcb50a978764d1a3605a1acd024055f8d74a46
zebrad_module_pin() {
  case "$(uname -m)" in
    aarch64|arm64) echo "$ZEBRAD_MODULE_SHA256_AARCH64" ;;
    x86_64|amd64) echo "$ZEBRAD_MODULE_SHA256_X86_64" ;;
    *) echo unpinned ;;
  esac
}
build_zebrad_module() {
  local out="$PROVISION/zebrad_module" want got cpus=()
  submodule_at third_party/logos-zebrad-module "$ZEBRAD_MODULE_COMMIT"
  want="$(zebrad_module_pin)"
  got="$(sha256sum "$out/zebrad_module.lgx" 2>/dev/null | cut -c1-64 || true)"
  if [[ "$got" == "$want" && "$(cat "$out/source.stamp" 2>/dev/null)" == "$ZEBRAD_MODULE_COMMIT-$(uname -m)" ]]; then
    return 0
  fi
  [[ -z "${LEZ_BUILD_CPUS:-}" ]] || cpus=(--cpus "$LEZ_BUILD_CPUS")
  log "building zebrad_module (logos-zebrad-module ${ZEBRAD_MODULE_COMMIT:0:7}) as a portable lgx in nix (Zebra from source when cold)"
  docker run --rm --name "${LEZ_BUILD_CONTAINER_PREFIX:-lez-build}-zebrad-module" "${cpus[@]}" \
    --ulimit nofile=1048576:1048576 -v lez-build-nix:/nix -v "$PROVISION:/provision" -e NIX_CONFIG \
    -v "$REPO_ROOT/third_party/logos-zebrad-module:/up/mod:ro" "$LEZ_NIX_IMAGE" sh -euc "
      echo 'experimental-features = nix-command flakes' >> /etc/nix/nix.conf; echo 'max-jobs = 4' >> /etc/nix/nix.conf
      rm -rf /tmp/src; mkdir -p /tmp/src/mod; tar -C /up/mod --exclude=.git -cf - . | tar -C /tmp/src/mod -xf -
      for attempt in 1 2 3; do
        if nix build -L --no-update-lock-file path:/tmp/src/mod#lgx-portable --out-link /tmp/lgx >/tmp/nix-build.log 2>&1; then
          tail -3 /tmp/nix-build.log
        else
          echo \"--- nix build of zebrad_module, attempt \$attempt, failed; the end of its log: ---\"; tail -200 /tmp/nix-build.log
        fi
        [ -e /tmp/lgx ] && break
      done
      mkdir -p /provision/zebrad_module; cp -L /tmp/lgx/*.lgx /provision/zebrad_module/zebrad_module.lgx
      printf '%s\\n' '$ZEBRAD_MODULE_COMMIT-$(uname -m)' > /provision/zebrad_module/source.stamp"
  got="$(sha256sum "$out/zebrad_module.lgx" | cut -c1-64)"
  [[ "$got" == "$want" ]] ||
    fail "zebrad_module.lgx (sha256 $got) does not match its pin for $(uname -m) ($want)"
  log "zebrad_module.lgx sha256 $got"
}
# lez_swap_node, the module that launches and supervises a role's Node inside
# Basecamp: an in-repo module (modules/lez-swap-node), no LEZ sources.
build_swap_node_module() {
  local out="$PROVISION/lez_swap_node" stamp
  stamp="$(cd "$REPO_ROOT/modules/lez-swap-node" && find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum | cut -c1-16)"
  [[ -f "$out/lez_swap_node.lgx" && "$(cat "$out/source.stamp" 2>/dev/null)" == "$stamp" ]] && return 0
  log "building lez_swap_node (modules/lez-swap-node) as a portable lgx in nix"
  docker run --rm --ulimit nofile=1048576:1048576 -v lez-build-nix:/nix -v "$PROVISION:/provision" -e NIX_CONFIG \
    -v "$REPO_ROOT/modules/lez-swap-node:/up/mod:ro" "$LEZ_NIX_IMAGE" sh -euc "
      echo 'experimental-features = nix-command flakes' >> /etc/nix/nix.conf; echo 'max-jobs = 4' >> /etc/nix/nix.conf
      rm -rf /tmp/src; mkdir -p /tmp/src/mod; tar -C /up/mod -cf - . | tar -C /tmp/src/mod -xf -
      nix build -L path:/tmp/src/mod#lgx-portable --out-link /tmp/lgx >/tmp/nix-build.log 2>&1 \\
        || { echo '--- nix build of lez_swap_node failed; its log: ---'; cat /tmp/nix-build.log; exit 1; }
      tail -3 /tmp/nix-build.log
      mkdir -p /provision/lez_swap_node; cp -L /tmp/lgx/*.lgx /provision/lez_swap_node/lez_swap_node.lgx
      printf '%s\\n' '$stamp' > /provision/lez_swap_node/source.stamp"
}

# lez_maker_node and lez_taker_node, the packages that carry each role's Node:
# their plugins (modules/lez-<role>-node), built here; the stage phase adds the
# Node and everything it runs (package-role-node.sh). Same pins as
# lez_swap_node, so a warm store builds them in minutes.
build_role_node_modules() {
  local role name out stamp
  for role in maker taker; do
    name="lez_${role}_node"
    out="$PROVISION/$name"
    stamp="$(cd "$REPO_ROOT/modules/lez-$role-node" && find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum | cut -c1-16)"
    [[ -f "$out/$name-plugin.lgx" && "$(cat "$out/source.stamp" 2>/dev/null)" == "$stamp" ]] && continue
    log "building $name (modules/lez-$role-node) as a portable lgx in nix"
    docker run --rm --ulimit nofile=1048576:1048576 -v lez-build-nix:/nix -v "$PROVISION:/provision" -e NIX_CONFIG \
      -v "$REPO_ROOT/modules/lez-$role-node:/up/mod:ro" "$LEZ_NIX_IMAGE" sh -euc "
        echo 'experimental-features = nix-command flakes' >> /etc/nix/nix.conf; echo 'max-jobs = 4' >> /etc/nix/nix.conf
        rm -rf /tmp/src; mkdir -p /tmp/src/mod; tar -C /up/mod -cf - . | tar -C /tmp/src/mod -xf -
        nix build -L path:/tmp/src/mod#lgx-portable --out-link /tmp/lgx >/tmp/nix-build.log 2>&1 \\
          || { echo '--- nix build of $name failed; its log: ---'; cat /tmp/nix-build.log; exit 1; }
        tail -3 /tmp/nix-build.log
        mkdir -p /provision/$name; cp -L /tmp/lgx/*.lgx /provision/$name/$name-plugin.lgx
        printf '%s\\n' '$stamp' > /provision/$name/source.stamp"
  done
}

# r0vm at the risc0 tag: the builder image's (seed_tools_from_image), or built
# from the tag where the image has none
build_r0vm() {
  if [[ ! -x "$PROVISION/tools-arm/bin/r0vm" ]]; then
    log "building r0vm from risc0 $RISC0_TAG (~30 min cold)"
    builder_run -- "[[ -d /provision/risc0/.git ]] || git clone --quiet --depth 1 --branch $RISC0_TAG https://github.com/risc0/risc0.git /provision/risc0;
      cd /provision/risc0 && CARGO_TARGET_DIR=/cache/target/r0vm-$RISC0_TAG cargo +$LEZ_RUST install --path risc0/r0vm --locked --root /provision/tools-arm 2>&1 | tail -2;
      printf '%s\\n' '$RISC0_TAG' > /provision/tools-arm/risc0.tag"
  fi
  [[ "$(builder_run -- '/provision/tools-arm/bin/r0vm --version')" == "risc0-r0vm ${RISC0_TAG#v}" ]] || fail "r0vm is not ${RISC0_TAG#v}"
}

# The escrow program (lez/escrow) for this commit, built by its gate,
# scripts/verify-lez-escrow.sh, build-only (LEZ_SKIP_TESTS=1: the guest in RISC
# Zero's digest-pinned guest builder image, the methods crate and
# lez-escrow-deployer, with the gate's identity and locked-source checks), in
# the builder image. The guest build is the only step that talks to the
# host's Docker. The gate's tools (rzup, r0vm, cargo-risczero at the pinned
# versions) stay in provision/escrow-tools. With LEZ_ESCROW_PREBUILT_GUEST_ELF
# (a guest that image built where it runs natively, e.g. for an arm64 host)
# the methods crate embeds that file and no socket is mounted.
build_escrow() {
  local out="$PROVISION/escrow-artifact" socket=(-v /var/run/docker.sock:/var/run/docker.sock) prebuilt=()
  local guest="$out/riscv-guest/lez-escrow-methods/lez-escrow-guest/riscv32im-risc0-zkvm-elf/docker/lez_escrow.bin"
  if [[ -x "$out/debug/lez-escrow-deployer" && "$(shasum -a 256 "$guest" 2>/dev/null | cut -c1-64)" == "$GUEST_BINARY_SHA256" \
        && "$(cat "$out/source-tree.txt" 2>/dev/null)" == "$(escrow_tree_stamp)" ]]; then
    return 0
  fi
  if [[ -n "${LEZ_ESCROW_PREBUILT_GUEST_ELF:-}" ]]; then
    [[ "$(shasum -a 256 "$LEZ_ESCROW_PREBUILT_GUEST_ELF" | cut -c1-64)" == "$GUEST_BINARY_SHA256" ]] || fail "prebuilt guest binary digest mismatch"
    mkdir -p "$PROVISION/escrow-guest"
    install -m 0644 "$LEZ_ESCROW_PREBUILT_GUEST_ELF" "$PROVISION/escrow-guest/lez_escrow.bin"
    socket=(); prebuilt=(-e LEZ_ESCROW_PREBUILT_GUEST_ELF=/provision/escrow-guest/lez_escrow.bin)
    log "building the escrow methods and deployer around the prebuilt guest (scripts/verify-lez-escrow.sh, build only)"
  else
    if [[ "$(uname -s)" == Linux && "$(uname -m)" != x86_64 && ! -e /proc/sys/fs/binfmt_misc/qemu-x86_64 ]]; then
      fail "the risc0 guest builder is an amd64 image: register emulation first, e.g. docker run --privileged --rm tonistiigi/binfmt --install amd64"
    fi
    log "building the escrow guest, methods and deployer (scripts/verify-lez-escrow.sh, build only)"
  fi
  builder_run -e CARGO_INCREMENTAL=0 ${socket[@]+"${socket[@]}"} ${prebuilt[@]+"${prebuilt[@]}"} -- "rm -rf /provision/escrow-artifact /cache/target/lez-escrow-guest
    RUN_ID=from-scratch LEZ_SKIP_TESTS=1 LEZ_ESCROW_TOOL_DIR=/provision/escrow-tools LEZ_ESCROW_ARTIFACT_TARGET_DIR=/provision/escrow-artifact \
      LEZ_ESCROW_GUEST_TARGET_DIR=/cache/target/lez-escrow-guest CARGO_TARGET_DIR=/cache/target/lez-escrow CARGO_BUILD_JOBS=4 \
      scripts/verify-lez-escrow.sh >/provision/escrow-artifact.log 2>&1 \
      || { echo '--- the escrow build failed; the end of /provision/escrow-artifact.log: ---'; tail -120 /provision/escrow-artifact.log; exit 1; }
    tail -3 /provision/escrow-artifact.log
    /provision/escrow-artifact/debug/lez-escrow-deployer inspect > /provision/escrow-artifact/inspect.json"
  # On Linux the builder wrote the artifact as root: hand it to the host user
  # before the digest is read.
  own_provision
  [[ "$(shasum -a 256 "$guest" | cut -c1-64)" == "$GUEST_BINARY_SHA256" ]] || fail "escrow guest binary digest mismatch"
  [[ "$(jq -r '.image_id' "$out/inspect.json")" == "$ESCROW_IMAGE_ID" ]] || fail "lez-escrow-deployer does not carry the pinned image id $ESCROW_IMAGE_ID"
  escrow_tree_stamp > "$out/source-tree.txt"
}
escrow_tree_stamp() {
  local tree; tree="$(git -C "$REPO_ROOT" rev-parse HEAD:lez/escrow)"
  if git -C "$REPO_ROOT" diff --quiet HEAD -- lez/escrow; then echo "$tree"; else echo "$tree-dirty-$(git -C "$REPO_ROOT" diff HEAD -- lez/escrow | sha256sum | cut -c1-12)"; fi
}

# the LEZ sidecar (link libpython3.12)
# This crate is part of the checkout too; never trust payload existence.
# The sidecar sources' identity: the git tree of lez/sidecar at
# HEAD, plus a digest of any uncommitted change under it. Written by the
# sidecar build beside its binary, expected by the Node builds from the same
# checkout, compared at stage time and again inside the Node image builds, so
# a sidecar built from another tree cannot ride into an image (a binary staged
# on 2026-10-28 predated every sidecar commit of its branch and did).
sidecar_tree_stamp() {
  local tree dirty
  tree="$(git -C "$REPO_ROOT" rev-parse HEAD:lez/sidecar)"
  dirty="$(git -C "$REPO_ROOT" diff HEAD -- lez/sidecar | sha256sum | cut -c1-12)"
  if git -C "$REPO_ROOT" diff --quiet HEAD -- lez/sidecar; then echo "$tree"; else echo "$tree-dirty-$dirty"; fi
}

# lez-escrow-claim-probe and lez-custody-credit-probe are test-only
# tools: the devnet Maker image carries them beside the Node package
# (images/maker-node/Dockerfile) for the zec-maker-early-claim, the XMR
# adversarial and the *-custody-credit scenarios; no role package contains
# them. With LEZ_TEST_HOOKS=1 the sidecar is built with its test hooks
# (feature test-hooks: the punish nonce thief of xmr-punish-replans, the claim
# holds of zec-kill-maker-claim and xmr-kill-maker), which no release build has.
# The sidecar depends on LEZ v0.4.1's crates, so it builds with that tag's
# toolchain.
build_sidecar() {
  local hooks=""
  [[ "${LEZ_TEST_HOOKS:-0}" != 1 ]] || hooks="--features test-hooks"
  log "building the LEZ sidecar and the escrow claim and custody credit probes${hooks:+ (with the devnet test hooks)}"
  builder_run -e CARGO_INCREMENTAL=0 ${release_build_env[@]+"${release_build_env[@]}"} -- "CARGO_TARGET_DIR=/cache/target/sidecar cargo +$LEZ_RUST build --locked --manifest-path lez/sidecar/Cargo.toml \
      $hooks --bin lez-bridge-sidecar --bin lez-xmr-stage-a-plan --bin lez-escrow-claim-probe --bin lez-custody-credit-probe 2>&1 | tail -2;
    mkdir -p /provision/sidecar; install -m 0755 /cache/target/sidecar/debug/lez-bridge-sidecar \
      /cache/target/sidecar/debug/lez-xmr-stage-a-plan \
      /cache/target/sidecar/debug/lez-escrow-claim-probe \
      /cache/target/sidecar/debug/lez-custody-credit-probe /provision/sidecar/"
  own_provision
  git -C "$REPO_ROOT" rev-parse HEAD > "$PROVISION/sidecar/source-commit.txt"
  sidecar_tree_stamp > "$PROVISION/sidecar/source-tree.txt"
}

# Persistent wallet identities the market and the LEZ genesis share, minted by
# builder/genesis-identity (build:genesis-identity): <wallet>/lez-signer.key
# (the secret, owner-only) and <wallet>/identity.json, copied to <wallet>.json
# (the file gen-config.sh reads the initial key from).
build_identities() {
  local wallet
  [[ -x "$PROVISION/genesis-identity/lez-genesis-identity" ]] || fail "no $PROVISION/genesis-identity/lez-genesis-identity; run from-scratch.sh --only build:genesis-identity first"
  for wallet in "${WALLETS[@]}"; do
    if [[ ! -f "$MARKET_ROOT/identities/$wallet/identity.json" ]]; then
      log "provisioning the $wallet identity"
      mkdir -p "$MARKET_ROOT/identities" && chmod 0700 "$MARKET_ROOT/identities"
      rm -rf "$MARKET_ROOT/identities/$wallet"
      docker run --rm -v "$PROVISION/genesis-identity:/tools:ro" -v "$MARKET_ROOT/identities:/identities" --user "$(id -u):$(id -g)" \
        "$BUILDER_IMAGE" /tools/lez-genesis-identity --mint "/identities/$wallet" >/dev/null
      cp "$MARKET_ROOT/identities/$wallet/identity.json" "$MARKET_ROOT/identities/$wallet.json"
    fi
  done
}
# Upstream's genesis ceremony, logos-blockchain-tools-genesis, from the
# Bedrock node's release tag (LOGOS_BLOCKCHAIN_TAG) with the tag's own
# toolchain and lockfile: gen-config.sh runs it, in the LEZ network's image,
# to make each new chain's deployment settings (notes, genesis time,
# consensus parameters). The release ships the node only; the node itself
# runs as the released blockchain_module (stage). Only the tools crate is
# built (~10 min cold).
build_bedrock_tools() {
  local out="$PROVISION/bedrock-tools" stamp="$LOGOS_BLOCKCHAIN_COMMIT-$(uname -m)"
  [[ -x "$out/logos-blockchain-tools-genesis" && "$(cat "$out/source.stamp" 2>/dev/null)" == "$stamp" ]] && return 0
  log "building the Bedrock genesis tool from logos-blockchain $LOGOS_BLOCKCHAIN_TAG (rust $LOGOS_BLOCKCHAIN_RUST, release, locked; ~10 min cold)"
  builder_run -e CARGO_INCREMENTAL=0 -e HOME=/cache/target/home -- \
    "src=/provision/logos-blockchain-src/$LOGOS_BLOCKCHAIN_TAG; mkdir -p /cache/target/home
    [[ -d \$src/.git ]] || git clone --quiet --depth 1 --branch $LOGOS_BLOCKCHAIN_TAG https://github.com/logos-blockchain/logos-blockchain.git \$src
    cd \$src; [[ \$(git -c safe.directory=\$src rev-parse HEAD) == $LOGOS_BLOCKCHAIN_COMMIT ]] || { echo 'logos-blockchain $LOGOS_BLOCKCHAIN_TAG is not $LOGOS_BLOCKCHAIN_COMMIT' >&2; exit 1; }
    CARGO_TARGET_DIR=/cache/target/logos-blockchain-$LOGOS_BLOCKCHAIN_TAG cargo +$LOGOS_BLOCKCHAIN_RUST build --locked --release \
      -p logos-blockchain-tools --bin logos-blockchain-tools-genesis 2>&1 | tail -2
    mkdir -p /provision/bedrock-tools
    install -s -m 0755 /cache/target/logos-blockchain-$LOGOS_BLOCKCHAIN_TAG/release/logos-blockchain-tools-genesis /provision/bedrock-tools/
    printf '%s\\n' '$stamp' > /provision/bedrock-tools/source.stamp"
}

# The released blockchain_module (BLOCKCHAIN_MODULE_*), fetched once into the
# provision directory and checked against its pinned digest.
fetch_blockchain_module() {
  local lgx="$PROVISION/blockchain_module/blockchain_module-$BLOCKCHAIN_MODULE_VERSION.lgx"
  [[ "$(shasum -a 256 "$lgx" 2>/dev/null | cut -c1-64)" == "$BLOCKCHAIN_MODULE_SHA256" ]] && return 0
  log "fetching blockchain_module $BLOCKCHAIN_MODULE_VERSION (logos-modules-release)"
  # The provision tree may belong to root (a builder container made it).
  docker run --rm -v "$PROVISION:/provision" debian:bookworm-slim \
    sh -c 'mkdir -p /provision/blockchain_module && chown "$1" /provision/blockchain_module' _ "$(id -u):$(id -g)"
  curl -fsSL -o "$lgx.part" \
    "https://github.com/logos-co/logos-modules-release/releases/download/blockchain_module-v$BLOCKCHAIN_MODULE_VERSION/blockchain_module-$BLOCKCHAIN_MODULE_VERSION.lgx"
  [[ "$(shasum -a 256 "$lgx.part" | cut -c1-64)" == "$BLOCKCHAIN_MODULE_SHA256" ]] || fail "blockchain_module $BLOCKCHAIN_MODULE_VERSION does not match its pinned sha256"
  mv "$lgx.part" "$lgx"
}

# builder/genesis-identity (lez-genesis-identity), against the pinned LEZ tag's
# `lee`: prints, from a public account's secret, the account id and the
# initial key state a genesis `supply_account` names (README there). Its unit
# tests (upstream's own example account among them) run before it is installed.
build_genesis_identity() {
  local out="$PROVISION/genesis-identity" stamp
  stamp="$( { echo "$LEZ_SOURCE_TAG"; cat "$DEPLOY_ROOT/builder/genesis-identity/Cargo.toml" "$DEPLOY_ROOT/builder/genesis-identity/Cargo.lock" \
    "$DEPLOY_ROOT/builder/genesis-identity/src/main.rs"; } | sha256sum | cut -c1-16)"
  [[ -x "$out/lez-genesis-identity" && "$(cat "$out/source.stamp" 2>/dev/null)" == "$stamp" ]] && return 0
  log "building builder/genesis-identity against LEZ $LEZ_SOURCE_TAG (~5 min cold)"
  builder_run -e CARGO_INCREMENTAL=0 -- "cd deploy/builder/genesis-identity
    CARGO_TARGET_DIR=/cache/target/genesis-identity cargo +$LEZ_RUST test --locked --release 2>&1 | tail -4
    CARGO_TARGET_DIR=/cache/target/genesis-identity cargo +$LEZ_RUST build --locked --release 2>&1 | tail -2
    mkdir -p /provision/genesis-identity; install -s -m 0755 /cache/target/genesis-identity/release/lez-genesis-identity /provision/genesis-identity/
    printf '%s\\n' '$stamp' > /provision/genesis-identity/source.stamp"
}

phase_build() {
  PHASE=build
  ensure_builder_image
  seed_tools_from_image
  docker container inspect lez-runner-arm >/dev/null 2>&1 &&
    log "note: the retired lez-runner-arm container is still present; docker rm -f lez-runner-arm once its outputs are in $PROVISION"

  # rapidsnark feeds the LEZ services and the sidecar; r0vm is what the LEZ
  # services image carries. Every step is idempotent, so one step can be selected with
  # --only build:<step> and the others are skipped.
  build_step_wanted rapidsnark && build_rapidsnark
  build_step_wanted lez-services && build_lez_services
  build_step_wanted r0vm && build_r0vm
  build_step_wanted escrow && build_escrow
  build_step_wanted sidecar && build_sidecar
  build_step_wanted wallet-module && build_wallet_module
  build_step_wanted zebrad-module && build_zebrad_module
  build_step_wanted swap-node-module && build_swap_node_module
  build_step_wanted role-node-modules && build_role_node_modules
  build_step_wanted bedrock-tools && build_bedrock_tools
  build_step_wanted blockchain-module && fetch_blockchain_module
  build_step_wanted genesis-identity && build_genesis_identity
  own_provision
  build_step_wanted identities && build_identities
  log "artifacts built into $PROVISION"
}

# ---- stage ---------------------------------------------------------------------
phase_stage() {
  PHASE=stage
  # the sequencer and the indexer, with the r0vm LEZ's own images carry
  install -m 0755 "$PROVISION/lez-services/sequencer_service" "$PROVISION/lez-services/indexer_service" \
    "$PROVISION/tools-arm/bin/r0vm" "$DEPLOY_ROOT/images/lez-services/"
  # the Bedrock node, the released blockchain_module (checked against its pin),
  # and upstream's genesis ceremony, which gen-config.sh runs for each new
  # chain (staged here, it serves before the LEZ network image is built)
  fetch_blockchain_module
  install -m 0644 "$PROVISION/blockchain_module/blockchain_module-$BLOCKCHAIN_MODULE_VERSION.lgx" \
    "$DEPLOY_ROOT/images/lez-network-module/blockchain_module.lgx"
  install -m 0755 "$PROVISION/bedrock-tools/logos-blockchain-tools-genesis" "$DEPLOY_ROOT/images/lez-network-module/"
  # (payloads of the image this context built before LEZ v0.4.1)
  rm -f "$DEPLOY_ROOT/images/lez-network-module/"{r0vm,regenesis,logos-blockchain-node}
  # the LEZ wallet as a Logos module (lez_core), for the finality heartbeat and
  # the roles' signer
  install -m 0644 "$PROVISION/lez_core/lez_core.lgx" "$DEPLOY_ROOT/images/lez-wallet-module/"
  # Fail closed on a sidecar built from another sidecar tree (or one with no
  # tree stamp at all): rebuild it from this checkout first.
  local expected staged
  expected="$(sidecar_tree_stamp)"
  staged="$(cat "$PROVISION/sidecar/source-tree.txt" 2>/dev/null || true)"
  [[ "$staged" == "$expected" ]] || fail "the staged sidecar ($PROVISION/sidecar/lez-bridge-sidecar, tree ${staged:-unstamped}) was not built from this checkout's lez/sidecar ($expected); run from-scratch.sh --only build:sidecar first"
  for role in maker taker; do
    # the sidecar, and the Monero Stage-A planner both Nodes run (one-shot, chain-free)
    install -m 0755 "$PROVISION/sidecar/lez-bridge-sidecar" "$PROVISION/sidecar/lez-xmr-stage-a-plan" "$DEPLOY_ROOT/images/$role-node/"
  done
  # test-only, outside the Maker's package: the zec-maker-early-claim and *-custody-credit scenarios
  install -m 0755 "$PROVISION/sidecar/lez-escrow-claim-probe" "$DEPLOY_ROOT/images/maker-node/"
  install -m 0755 "$PROVISION/sidecar/lez-custody-credit-probe" "$DEPLOY_ROOT/images/maker-node/"
  for role in maker taker; do
    cp "$PROVISION/sidecar/source-commit.txt" "$DEPLOY_ROOT/images/$role-node/sidecar-source.txt"
    cp "$PROVISION/sidecar/source-tree.txt" "$DEPLOY_ROOT/images/$role-node/sidecar-tree.txt"
    echo "$expected" > "$DEPLOY_ROOT/images/$role-node/sidecar-expected.txt"
  done
  # Each role's image installs its Node payload package, built from the plugin
  # (build:role-node-modules) and the executables staged above. The release
  # workflow's images job has no Nix store and packages them in its Basecamp job.
  for role in maker taker; do
    if [[ -f "$PROVISION/lez_${role}_node/lez_${role}_node-plugin.lgx" ]]; then
      bash "$DEPLOY_ROOT/scripts/package-role-node.sh" "$role" \
        "$PROVISION/lez_${role}_node/lez_${role}_node-plugin.lgx" "$DEPLOY_ROOT/images/$role-node/lez_${role}_node.lgx"
    elif [[ "${LEZ_STAGE_SKIP_BASECAMP_UI:-0}" != 1 ]]; then
      fail "no $PROVISION/lez_${role}_node/lez_${role}_node-plugin.lgx; run from-scratch.sh --only build:role-node-modules first"
    fi
  done
  # The release set: every package the Basecamps install, with our packages'
  # dependencies pinned to the versions in this set
  # (images/basecamp-ui/assets/packages/, packages.tsv lists them), then
  # installed from those files: the runtime modules into the bundle (each desk
  # hosts its role's LEZ signer in lez_core and has lez_swap_node run its Node;
  # the LEZ Network desk starts blockchain_module, the Zcash Node desk
  # zebrad_module), the
  # desks into their user directories, each role's Node package into its
  # image context. Skipped where the bundle is staged elsewhere, and in the
  # API-only evidence mode, which builds no Nix packages.
  if [[ "${LEZ_STAGE_SKIP_BASECAMP_UI:-0}" != 1 && "${LEZ_API_ONLY:-0}" != 1 ]]; then
    local release="$ASSETS/packages" pkgs=() lgx name
    for name in maker taker network zcash chat_module delivery_module; do
      lgx="$(ls "$ASSETS/.nix-out/$name-lgx-portable"/*.lgx 2>/dev/null | head -1)"
      [[ -n "$lgx" ]] || fail "no $name release package in $ASSETS/.nix-out/$name-lgx-portable; run from-scratch.sh --only nix first"
      pkgs+=("$lgx")
    done
    pkgs+=("$PROVISION/lez_core/lez_core.lgx" "$PROVISION/lez_swap_node/lez_swap_node.lgx"
      "$PROVISION/blockchain_module/blockchain_module-$BLOCKCHAIN_MODULE_VERSION.lgx" "$PROVISION/zebrad_module/zebrad_module.lgx"
      "$DEPLOY_ROOT/images/maker-node/lez_maker_node.lgx" "$DEPLOY_ROOT/images/taker-node/lez_taker_node.lgx")
    rm -rf "$release"
    bash "$DEPLOY_ROOT/scripts/pin-package-dependencies.sh" --out "$release" "${pkgs[@]}"
    for name in lez_core lez_swap_node blockchain_module zebrad_module chat_module delivery_module; do
      bash "$DEPLOY_ROOT/scripts/stage-basecamp-package.sh" "$release/$name.lgx" module
    done
    bash "$DEPLOY_ROOT/scripts/stage-basecamp-package.sh" "$release/lez_atomic_swap_maker.lgx" maker
    bash "$DEPLOY_ROOT/scripts/stage-basecamp-package.sh" "$release/lez_atomic_swap_taker.lgx" taker
    bash "$DEPLOY_ROOT/scripts/stage-basecamp-package.sh" "$release/lez_network.lgx" network
    bash "$DEPLOY_ROOT/scripts/stage-basecamp-package.sh" "$release/lez_zcash_node.lgx" zcash
    for role in maker taker; do
      install -m 0644 "$release/lez_${role}_node.lgx" "$DEPLOY_ROOT/images/$role-node/lez_${role}_node.lgx"
    done
  fi
  # the market bootstrap and identity tools, in the wallet-module image (the
  # compose `tools` service)
  install -m 0755 "$PROVISION/escrow-artifact/debug/lez-escrow-deployer" \
    "$PROVISION/genesis-identity/lez-genesis-identity" "$DEPLOY_ROOT/images/lez-wallet-module/"
  (cd "$DEPLOY_ROOT" && bash scripts/stage-assets.sh)
}

# ---- stack ---------------------------------------------------------------------
# One throwaway container on the stack's network runs the bootstrap: the
# deployer and the vault-claim tool accept only literal-loopback URLs, so the
# container forwards 127.0.0.1:3040/8779 to sequencer/indexer for the run.
market_bootstrap() {
  LEZ_WORKSPACE="$WORKSPACE" LEZ_PROVISION="$PROVISION" bash "$DEPLOY_ROOT/scripts/bootstrap-market.sh"
}

phase_stack() {
  PHASE=stack
  cd "$DEPLOY_ROOT"
  # BuildKit resolves every FROM against its registry with a short deadline;
  # pull the base images first, with retries, so a slow registry cannot fail
  # the build of payloads that are already staged.
  local image
  local contexts=(images/*/Dockerfile)
  if [[ "$EVIDENCE_MODE" == 1 ]]; then
    contexts=(images/{bitcoin-core,btc-miner,lez-services,lez-network-module,maker-node,taker-node}/Dockerfile)
  fi
  # A FROM may also name a Compose build context (`additional_contexts:
  # basecamp: service:basecamp-ui`): that is another service's image, built
  # here, and no registry has it.
  local built_here
  built_here="$(sed -n 's/^ *\([A-Za-z0-9_.-]*\): *service:.*/\1/p' compose.yaml | sort -u)"
  for image in $(grep -h '^FROM' "${contexts[@]}" | awk '{print $2}' | sort -u); do
    ! grep -qxF "$image" <<<"$built_here" || continue
    docker image inspect "$image" >/dev/null 2>&1 && continue
    log "pulling $image"
    for _ in 1 2 3; do docker pull -q "$image" >/dev/null && break; sleep 10; done
    docker image inspect "$image" >/dev/null 2>&1 || fail "cannot pull $image"
  done
  log "gen-config, image builds, and stack start"
  local attempt
  for attempt in 1 2 3; do
    # (up.sh runs bootstrap-market.sh, which must find this workspace's
    # provision directory when --workspace named another one)
    # --build: without it up.sh keeps images a host already has, and the
    # payloads staged above (the Node packages among them) never reach the
    # stack: the Nodes of an earlier checkout keep running.
    LEZ_MARKET_ROOT="$MARKET_ROOT" LEZ_WALLET_IDENTITIES="$MARKET_ROOT/identities" \
      LEZ_WORKSPACE="$WORKSPACE" LEZ_PROVISION="$PROVISION" \
      SKIP_UI_VERIFY=1 bash scripts/up.sh --build && break
    [[ "$attempt" -lt 3 ]] || fail "up.sh did not succeed in three attempts"
    log "up.sh failed (registry deadline?); retrying in 30 s"
    sleep 30
  done
  set -a; source runtime/runtime.env; set +a
  bash scripts/repair-indexer.sh
  log "market bootstrap (genesis funding, escrow program, bootstrap manifest)"
  market_bootstrap | tail -4
  # The first start precedes deployment. Entrypoints read this manifest once,
  # so restart both roles after bootstrap-market.sh published it into the runtime.
  docker compose up -d --no-deps --force-recreate --wait --wait-timeout 180 maker-node taker-node
  [[ "$EVIDENCE_MODE" != 1 ]] || return 0
  log "desk suites in each party's Basecamp (the Maker suite also seeds the order book)"
  local role
  for role in maker taker; do
    docker exec "${LEZ_STACK_PREFIX:-lez}-$role-node" node /ui-tests/verify.mjs "$role" 2>&1 | grep -E '✓|✗|passed' || fail "$role desk suite failed"
  done
  bash scripts/verify-all.sh 2>&1 | grep -E 'OK|FAIL|checks|failed' || fail "verify-all.sh reported a failed stage"
}

phase_swap() {
  PHASE=swap
  log "one full BTC → LEZ swap through the two desks"
  bash "$DEPLOY_ROOT/scripts/swap-through-ui.sh"
}

case "$ONLY" in
  ""|host|sources|nix|rust|build|stage|stack|swap) ;;
  build:rapidsnark|build:lez-services|build:r0vm|build:escrow|build:sidecar|build:identities|build:wallet-module|build:zebrad-module|build:swap-node-module|build:role-node-modules|build:bedrock-tools|build:blockchain-module|build:genesis-identity) ;;
  *) echo "unknown phase: $ONLY" >&2; exit 64 ;;
esac
for p in host sources nix rust build stage stack; do
  [[ "$EVIDENCE_MODE" != 1 || "$p" != nix ]] || continue
  phase_wanted "$p" && "phase_$p"
done
if [[ "$RUN_SWAP" == 1 ]] || [[ "$ONLY" == swap ]]; then phase_swap; fi
log "done"
