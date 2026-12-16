#!/usr/bin/env bash
# The gate of the LEZ sidecar (lez/sidecar, package lez-sidecar): its
# formatting, tests, Clippy and rustdoc with every feature, the locked
# sources of its graph, and its dependency policy
# (lez/sidecar/check-dependency-policy.sh with lez/sidecar/deny.toml).
#
# The graph this gate is written for links no native proving or peer-to-peer
# stack: no rapidsnark, no libp2p. A lockfile that has either again fails
# here, before any build script runs, because such a graph needs its native
# inputs attested first.
#
# Pins. The Rust toolchain is the channel of lez/sidecar/rust-toolchain.toml.
# The LEZ tag and commit every LEZ git source must resolve to are those of
# lez/escrow/methods/guest/deployment-manifest.toml, the one place they live.
#
# Cargo fetches the locked graph once, then every gate runs with Cargo
# offline, so no build script or later step reaches the network.
#
# Environment:
#   CARGO_TARGET_DIR   the target directory (Cargo's default otherwise)
#   CARGO_BUILD_JOBS   parallel jobs (default 2)
set -euo pipefail

repository_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
readonly repository_root
readonly crate_dir="${repository_root}/lez/sidecar"
readonly manifest="${crate_dir}/Cargo.toml"
readonly lockfile="${crate_dir}/Cargo.lock"
readonly toolchain_file="${crate_dir}/rust-toolchain.toml"
readonly dependency_policy="${crate_dir}/check-dependency-policy.sh"
readonly deny_policy="${crate_dir}/deny.toml"
readonly pins="${repository_root}/lez/escrow/methods/guest/deployment-manifest.toml"

for required_file in "${manifest}" "${lockfile}" "${toolchain_file}" "${dependency_policy}" \
  "${deny_policy}" "${pins}"; do
  if [[ ! -f "${required_file}" ]]; then
    echo "missing sidecar verification input: ${required_file}" >&2
    exit 2
  fi
done

for required_command in cargo cargo-deny rg sed; do
  if ! command -v "${required_command}" >/dev/null; then
    echo "${required_command} is required by the LEZ sidecar verifier" >&2
    exit 2
  fi
done

# toml_string <file> <key>: the value of the one `key = "value"` line.
toml_string() {
  local value
  value="$(sed -n "s/^${2} = \"\\(.*\\)\"\$/\\1/p" "$1")"
  if [[ -z "${value}" || "${value}" == *$'\n'* ]]; then
    echo "${1} must set ${2} exactly once" >&2
    exit 2
  fi
  printf '%s\n' "${value}"
}
sidecar_rust_version="$(toml_string "${toolchain_file}" channel)"
lez_tag="$(toml_string "${pins}" lez_tag)"
lez_commit="$(toml_string "${pins}" lez_commit)"
readonly sidecar_rust_version lez_tag lez_commit
if [[ ! "${sidecar_rust_version}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "${toolchain_file} must pin an exact Rust release, not ${sidecar_rust_version}" >&2
  exit 2
fi
if [[ ! "${lez_commit}" =~ ^[0-9a-f]{40}$ ]]; then
  echo "${pins} carries a malformed lez_commit" >&2
  exit 2
fi
readonly sidecar_cargo=(cargo "+${sidecar_rust_version}")

# The graph this gate is written for.
for native in rust-rapidsnark rapidsnark libp2p; do
  if rg -q "^name = \"${native}\"\$" "${lockfile}"; then
    echo "${lockfile} locks ${native}: the sidecar graph links a stack this verifier does not attest" >&2
    exit 1
  fi
done

# Locked sources: LEZ from the pinned tag at the pinned commit and from
# nowhere else, and no SPEL.
rg -Fq "logos-execution-zone.git?tag=${lez_tag}#${lez_commit}" "${lockfile}" || {
  echo "${lockfile} does not resolve LEZ ${lez_tag} to ${lez_commit}" >&2
  exit 1
}
while IFS= read -r source; do
  if [[ "${source}" != "source = \"git+https://github.com/logos-blockchain/logos-execution-zone.git?tag=${lez_tag}#${lez_commit}\"" ]]; then
    echo "unexpected LEZ source identity in ${lockfile}: ${source}" >&2
    exit 1
  fi
done < <(rg 'source = "git\+[^"]*logos-execution-zone' "${lockfile}")
if rg -q 'source = "git\+[^"]*/spel(\.git)?[?#"]' "${lockfile}"; then
  echo "${lockfile} contains the SPEL source graph" >&2
  exit 1
fi

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

"${sidecar_cargo[@]}" fetch --locked --manifest-path "${manifest}"
export CARGO_NET_OFFLINE=true

echo "LEZ sidecar graph fetched (LEZ ${lez_tag}, Rust ${sidecar_rust_version}); starting locked offline Cargo gates"

"${sidecar_cargo[@]}" fmt \
  --manifest-path "${manifest}" \
  --all \
  -- \
  --check
"${sidecar_cargo[@]}" test \
  --manifest-path "${manifest}" \
  --locked \
  --offline \
  --all-targets \
  --all-features
"${sidecar_cargo[@]}" clippy \
  --manifest-path "${manifest}" \
  --locked \
  --offline \
  --all-targets \
  --all-features \
  -- \
  -D warnings
"${sidecar_cargo[@]}" rustdoc \
  --manifest-path "${manifest}" \
  --locked \
  --offline \
  --all-features \
  --lib \
  -- \
  -D warnings
bash "${dependency_policy}"

echo "LEZ sidecar verified: locked sources at LEZ ${lez_tag} (${lez_commit}), Cargo offline after the fetch"
