#!/usr/bin/env bash
# The dependency policy of the LEZ v0.4.1 sidecar (lez/sidecar), run by
# scripts/verify-lez-sidecar.sh after the locked fetch.
#
# - The sidecar links only the LEZ crates lee, lee_core, program_loader_core,
#   indexer_service_protocol (without its `convert` feature) and
#   indexer_service_rpc (client): no node, wallet, sequencer RPC or programs
#   crate, and with them no Bedrock zone SDK, libp2p, Hickory DNS or
#   rapidsnark.
# - The advisories deny.toml ignores stay unreachable: the RISC Zero build
#   tooling (rzup, RSA) is never called and tracing-subscriber 0.2's fmt and
#   ansi features stay off.
set -euo pipefail

crate_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
manifest="$crate_dir/Cargo.toml"
lockfile="$crate_dir/Cargo.lock"
policy="$crate_dir/deny.toml"
toolchain="$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$crate_dir/rust-toolchain.toml")"
if [[ ! "$toolchain" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "lez/sidecar/rust-toolchain.toml must pin an exact Rust release" >&2
  exit 2
fi

export CARGO_NET_OFFLINE=true

tree() {
  cargo "+$toolchain" tree \
    --locked \
    --offline \
    --manifest-path "$manifest" \
    --target all \
    "$@"
}

# The LEZ crates the sidecar may link, directly or through each other
# (build_utils is lee's build-script helper).
allowed_lez=(lee lee_core program_loader_core indexer_service_protocol indexer_service_rpc build_utils)
while IFS= read -r name; do
  allowed=false
  for candidate in "${allowed_lez[@]}"; do
    [[ "$name" == "$candidate" ]] && allowed=true
  done
  if [[ "$allowed" != true ]]; then
    echo "the sidecar graph links the LEZ crate $name, which the policy does not allow" >&2
    exit 1
  fi
done < <(
  awk '
    /^\[\[package\]\]/ { name = "" }
    /^name = / { gsub(/"/, "", $3); name = $3 }
    /^source = "git\+https:\/\/github.com\/logos-blockchain\/logos-execution-zone.git/ { print name }
  ' "$lockfile" | sort -u
)

# Stacks that must not be in the graph at all.
for forbidden in rust-rapidsnark rapidsnark libp2p hickory-proto hickory-resolver quinn \
  logos-blockchain-zone-sdk zone-sdk common wallet programs sequencer_service_rpc \
  sequencer_service_protocol; do
  if grep -q "^name = \"${forbidden}\"\$" "$lockfile"; then
    echo "$lockfile locks ${forbidden}: the sidecar must not link it" >&2
    exit 1
  fi
done

# indexer_service_protocol without `convert` (which pulls the node types).
if tree --edges features --invert indexer_service_protocol | grep -q 'indexer_service_protocol feature "convert"'; then
  echo 'indexer_service_protocol feature "convert" is activated' >&2
  exit 1
fi

# RUSTSEC-2025-0055: tracing-subscriber 0.2 only under ark-relations, and
# without its fmt and ansi features.
tracing_features="$(tree --edges features --invert 'tracing-subscriber@0.2.25')"
[[ "$tracing_features" == *'ark-relations v0.5.1'* ]]
for vulnerable_feature in ansi fmt; do
  if [[ "$tracing_features" == *"tracing-subscriber feature \"$vulnerable_feature\""* ]]; then
    echo "tracing-subscriber $vulnerable_feature was activated; RUSTSEC-2025-0055 is reachable" >&2
    exit 1
  fi
done

# RUSTSEC-2023-0071: rsa only under rzup, only under risc0-build.
rsa_tree="$(tree --edges normal,build --invert 'rsa@0.9.10')"
[[ "$rsa_tree" == *'rzup v0.5.2'* ]]
[[ "$rsa_tree" == *'risc0-build v3.0.7'* ]]

# The reachability arguments above hold only while the sidecar's own source
# never names those crates as paths.
if grep -rnE '\b(hickory[a-z_]*|libp2p[a-z_]*|quinn[a-z_]*|rsa|rzup|tracing_subscriber|risc0_build)::' \
  "$crate_dir/src" "$crate_dir/tests"; then
  echo 'sidecar source directly references an excepted upstream dependency' >&2
  exit 1
fi

cargo deny \
  --log-level error \
  --manifest-path "$manifest" \
  --locked \
  --offline \
  --all-features \
  check \
  --config "$policy" \
  advisories bans licenses sources

echo 'LEZ v0.4.1 sidecar dependency policy: ok'
