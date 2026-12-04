#!/usr/bin/env bash
# The gate of the LEZ escrow (lez/escrow): the four crates' formatting, tests,
# Clippy and rustdoc, the guest built in the digest-pinned RISC Zero builder
# image and compared with the pinned program binary and ImageID, the locked
# sources, and the dependency policy of each of the four graphs.
#
# Pins. The guest's identity, the LEZ tag and commit, the RISC Zero version
# and the builder image are read from
# lez/escrow/methods/guest/deployment-manifest.toml (`pinned <key>` below);
# nothing here or in deploy/ repeats them. The RISC Zero Rust toolchain's
# version is the one in the builder image's tag. This script pins only the
# tools it installs itself: rzup, and the host Rust toolchain it calls.
#
# Tools. rzup, the RISC Zero Rust toolchain, r0vm and cargo-risczero go into
# LEZ_ESCROW_TOOL_DIR, with their own RISC0_HOME, CARGO_HOME and RUSTUP_HOME:
# rzup links the toolchain as `risc0` under RUSTUP_HOME and the two binaries
# under CARGO_HOME/bin, and would otherwise replace the caller's.
#
# Environment:
#   RUN_ID                          names the default directories below
#   CARGO_TARGET_DIR                target of the program crate
#   LEZ_ESCROW_GUEST_TARGET_DIR     target of the guest's checks
#   LEZ_ESCROW_ARTIFACT_TARGET_DIR  target of the methods crate and the
#                                   deployer; the built guest and the
#                                   deployer binary are found under it
#   LEZ_ESCROW_TOOL_DIR             the installed tools (cacheable)
#   RZUP_GITHUB_TOKEN               token for rzup's GitHub release requests
#   LEZ_ESCROW_GUEST_ONLY=1         only the guest build in the builder image
#                                   and its identity checks; the binary is
#                                   left at <artifact>/guest/lez_escrow.bin
#   LEZ_ESCROW_PREBUILT_GUEST_ELF   a guest built elsewhere by the same
#                                   builder image (an arm64 host has no such
#                                   image); it is checked like one built here
#                                   and the methods crate embeds it
#   LEZ_SKIP_TESTS=1                build only: the guest, the methods crate
#                                   and the deployer binary, with the identity
#                                   and locked-source checks; no formatting,
#                                   tests, lints, rustdoc or cargo-deny
#   LEZ_NATIVE_TOOLS=1              arm64 Linux, for which RISC Zero publishes
#                                   no r0vm or cargo-risczero: r0vm is taken
#                                   from LEZ_ESCROW_NATIVE_R0VM, cargo-risczero
#                                   is built from source, and RISC0_HOME is
#                                   LEZ_ESCROW_NATIVE_RISC0_HOME
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

program_manifest="lez/escrow/program/Cargo.toml"
methods_manifest="lez/escrow/methods/Cargo.toml"
guest_manifest="lez/escrow/methods/guest/Cargo.toml"
deployer_manifest="lez/escrow/deployer/Cargo.toml"
artifact_manifest="lez/escrow/methods/guest/deployment-manifest.toml"
methods_build="lez/escrow/methods/build.rs"
guest_binary="lez_escrow.bin"
rzup_version="0.5.2"
escrow_rust_version="1.98.1"

# pinned <key>: the value of `key = "value"` in the deployment manifest.
pinned() {
  local value
  value="$(sed -n "s/^${1} = \"\\(.*\\)\"\$/\\1/p" "$artifact_manifest")"
  if [[ -z "$value" || "$value" == *$'\n'* ]]; then
    echo "${artifact_manifest} must set ${1} exactly once" >&2
    exit 1
  fi
  printf '%s\n' "$value"
}
lez_tag="$(pinned lez_tag)"
lez_commit="$(pinned lez_commit)"
risc0_version="$(pinned risc0_version)"
risc0_guest_builder="$(pinned risc0_guest_builder)"
expected_binary_sha256="$(pinned binary_sha256)"
expected_image_id="$(pinned image_id)"
risc0_guest_builder_tag="${risc0_guest_builder#risczero/risc0-guest-builder:}"
risc0_rust_version="${risc0_guest_builder_tag#r0.}"
risc0_rust_version="${risc0_rust_version%%@*}"
if [[ ! "$lez_commit" =~ ^[0-9a-f]{40}$ \
  || ! "$expected_binary_sha256" =~ ^[0-9a-f]{64}$ \
  || ! "$expected_image_id" =~ ^[0-9a-f]{64}$ \
  || ! "$risc0_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ \
  || ! "$risc0_rust_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ \
  || ! "$risc0_guest_builder_tag" =~ ^r0\.[0-9.]+@sha256:[0-9a-f]{64}$ ]]; then
  echo "${artifact_manifest} carries a malformed pin" >&2
  exit 1
fi

run_id="${RUN_ID:-local-$$}"
if [[ ! "$run_id" =~ ^[a-z0-9][a-z0-9_-]*$ ]]; then
  echo "RUN_ID must contain only lowercase letters, numbers, underscores, or hyphens" >&2
  exit 1
fi

# rzup reads GITHUB_TOKEN (rzup 0.5.2 src/env.rs) and sends it as a bearer
# token on its GitHub release requests, which unauthenticated hit the shared
# API rate limit. The caller passes it as RZUP_GITHUB_TOKEN; it is kept in an
# unexported variable and handed to rzup alone, so no Cargo build script or
# container below sees it. It is never printed.
rzup_github_token="${RZUP_GITHUB_TOKEN:-}"
unset RZUP_GITHUB_TOKEN
rzup_install() {
  if [[ -n "$rzup_github_token" ]]; then
    GITHUB_TOKEN="$rzup_github_token" "$rzup_bin" install "$@"
  else
    "$rzup_bin" install "$@"
  fi
}

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}/lez-escrow-target-${run_id}}"
export LEZ_ESCROW_TOOL_DIR="${LEZ_ESCROW_TOOL_DIR:-${TMPDIR:-/tmp}/lez-escrow-tools-${run_id}}"
guest_target="${LEZ_ESCROW_GUEST_TARGET_DIR:-${TMPDIR:-/tmp}/lez-escrow-guest-${run_id}}"
artifact_target="${LEZ_ESCROW_ARTIFACT_TARGET_DIR:-${TMPDIR:-/tmp}/lez-escrow-artifact-${run_id}}"
guest_only="${LEZ_ESCROW_GUEST_ONLY:-0}"
skip_tests="${LEZ_SKIP_TESTS:-0}"
native_tools="${LEZ_NATIVE_TOOLS:-0}"
risc0_home="${LEZ_ESCROW_TOOL_DIR}/home"
isolated_cargo_home="${LEZ_ESCROW_TOOL_DIR}/cargo-home"
isolated_rustup_home="${LEZ_ESCROW_TOOL_DIR}/rustup-home"
rzup_bin="${LEZ_ESCROW_TOOL_DIR}/bin/rzup"
host_triple="$(uname -m)-unknown-linux-gnu"
r0vm_bin="${risc0_home}/extensions/v${risc0_version}-cargo-risczero-${host_triple}/r0vm"
risc0_toolchain="${risc0_home}/toolchains/v${risc0_rust_version}-rust-${host_triple}"
mkdir -p \
  "$CARGO_TARGET_DIR" \
  "$guest_target" \
  "$artifact_target" \
  "${LEZ_ESCROW_TOOL_DIR}/bin" \
  "$isolated_cargo_home" \
  "${isolated_rustup_home}/toolchains"

required_commands=(cargo cp cut find rg sed sha256sum)
if [[ -z "${LEZ_ESCROW_PREBUILT_GUEST_ELF:-}" ]]; then
  required_commands+=(docker)
fi
for command in "${required_commands[@]}"; do
  command -v "$command" >/dev/null || {
    echo "${command} is required by the LEZ escrow verification" >&2
    exit 1
  }
done
escrow_cargo=(cargo "+${escrow_rust_version}")
"${escrow_cargo[@]}" --version >/dev/null || {
  echo "the escrow crates build with Rust ${escrow_rust_version}: rustup toolchain install ${escrow_rust_version} --component clippy rustfmt" >&2
  exit 1
}

# The rzup library the methods crate and the deployer link is the rzup this
# script installs.
for lockfile in lez/escrow/methods/Cargo.lock lez/escrow/deployer/Cargo.lock; do
  rg -U -q "name = \"rzup\"\nversion = \"${rzup_version//./\\.}\"\n" "$lockfile" || {
    echo "${lockfile} does not lock rzup ${rzup_version}" >&2
    exit 1
  }
done

if [[ "$native_tools" != "1" ]]; then
  if [[ ! -x "$rzup_bin" ]]; then
    CARGO_HOME="$isolated_cargo_home" \
      "${escrow_cargo[@]}" install rzup --version "$rzup_version" --locked --root "$LEZ_ESCROW_TOOL_DIR"
  fi
  if [[ "$($rzup_bin --version)" != "rzup ${rzup_version}" ]]; then
    echo "expected rzup ${rzup_version} at ${rzup_bin}" >&2
    exit 1
  fi
  if [[ ! -x "${risc0_toolchain}/bin/rustc" ]]; then
    RISC0_HOME="$risc0_home" CARGO_HOME="$isolated_cargo_home" RUSTUP_HOME="$isolated_rustup_home" \
      rzup_install rust "$risc0_rust_version"
  fi
  if [[ ! -x "$r0vm_bin" ]]; then
    RISC0_HOME="$risc0_home" CARGO_HOME="$isolated_cargo_home" RUSTUP_HOME="$isolated_rustup_home" \
      rzup_install r0vm "$risc0_version"
  fi
  export PATH="${isolated_cargo_home}/bin:${LEZ_ESCROW_TOOL_DIR}/bin:${PATH}"
  export RISC0_HOME="$risc0_home"
else
  # arm64 Linux: RISC Zero publishes no aarch64-linux r0vm or cargo-risczero,
  # so r0vm is one built from the risc0 v${risc0_version} tag and
  # cargo-risczero is built from its crate.
  export LEZ_ESCROW_NATIVE_R0VM="${LEZ_ESCROW_NATIVE_R0VM:-/provision/tools-arm/bin/r0vm}"
  [[ -x "$LEZ_ESCROW_NATIVE_R0VM" ]] || {
    echo "LEZ_NATIVE_TOOLS requires ${LEZ_ESCROW_NATIVE_R0VM} (built from the risc0 v${risc0_version} tag)" >&2
    exit 1
  }
  if [[ ! -x "${LEZ_ESCROW_TOOL_DIR}/bin/cargo-risczero" ]]; then
    CARGO_HOME="$isolated_cargo_home" \
      "${escrow_cargo[@]}" install cargo-risczero --version "$risc0_version" --locked --bin cargo-risczero --root "$LEZ_ESCROW_TOOL_DIR"
  fi
  export PATH="${LEZ_ESCROW_TOOL_DIR}/bin:${PATH}"
  r0vm_bin="$LEZ_ESCROW_NATIVE_R0VM"
  # risc0-build asks rzup for a default Rust version even when the guest is
  # built inside the builder image; a home that names one answers it.
  export RISC0_HOME="${LEZ_ESCROW_NATIVE_RISC0_HOME:-/tmp/lez-risc0-home}"
fi
export RISC0_SERVER_PATH="$r0vm_bin"
if [[ "$("${escrow_cargo[@]}" risczero --version)" != "cargo-risczero ${risc0_version}" ]]; then
  echo "expected cargo-risczero ${risc0_version}" >&2
  exit 1
fi
if [[ "$("$r0vm_bin" --version)" != "risc0-r0vm ${risc0_version}" ]]; then
  echo "expected r0vm ${risc0_version}" >&2
  exit 1
fi

# The guest's own target is the zkVM, so it is checked and linted for that
# target, with the RISC Zero toolchain's own cargo and the cfg risc0-build
# passes to every guest build. That toolchain has no rustdoc, so the guest's
# rustdoc runs on the host. A host with LEZ_NATIVE_TOOLS has no RISC Zero
# toolchain; there the builder image is the guest's only compiler.
guest_cargo() {
  env -u RUSTUP_TOOLCHAIN \
    PATH="${risc0_toolchain}/bin:${PATH}" \
    CARGO_TARGET_DIR="$guest_target" \
    RUSTFLAGS='--cfg getrandom_backend="custom"' \
    "${risc0_toolchain}/bin/cargo" "$@"
}

if [[ "$guest_only" != "1" && "$skip_tests" != "1" ]]; then
  "${escrow_cargo[@]}" fmt --manifest-path "$program_manifest" -- --check
  "${escrow_cargo[@]}" test --locked --manifest-path "$program_manifest" --all-targets
  "${escrow_cargo[@]}" clippy --locked --manifest-path "$program_manifest" --all-targets -- -D warnings
  RUSTDOCFLAGS="-D warnings" "${escrow_cargo[@]}" doc --locked --manifest-path "$program_manifest" --no-deps
  "${escrow_cargo[@]}" fmt --manifest-path "$guest_manifest" -- --check
  if [[ "$native_tools" != "1" ]]; then
    guest_cargo check --locked --manifest-path "$guest_manifest" --bins --target riscv32im-risc0-zkvm-elf
    guest_cargo clippy --locked --manifest-path "$guest_manifest" --bins --target riscv32im-risc0-zkvm-elf -- -D warnings
  else
    echo "LEZ_NATIVE_TOOLS: no RISC Zero Rust toolchain on this host; the guest is not checked or linted outside the builder image"
  fi
  CARGO_TARGET_DIR="$guest_target" RUSTDOCFLAGS="-D warnings" \
    "${escrow_cargo[@]}" doc --locked --manifest-path "$guest_manifest" --no-deps --bins
fi

# One builder image everywhere: the manifest names it, the methods crate
# builds with it, and the guest build below is told to.
rg -Fq "\"${risc0_guest_builder_tag}\"" "$methods_build" || {
  echo "${methods_build} does not build with ${risc0_guest_builder}" >&2
  exit 1
}

if [[ -n "${LEZ_ESCROW_PREBUILT_GUEST_ELF:-}" ]]; then
  # A guest built elsewhere by the same digest-pinned builder image (the
  # image exists only for amd64). It faces the same digest and ImageID checks
  # as a guest built here, and the methods crate embeds it (build.rs) instead
  # of running the builder image.
  docker_guest_elf="$LEZ_ESCROW_PREBUILT_GUEST_ELF"
  if [[ ! -f "$docker_guest_elf" ]]; then
    echo "LEZ_ESCROW_PREBUILT_GUEST_ELF is not a file: ${docker_guest_elf}" >&2
    exit 1
  fi
else
  # The program binary, built in the digest-pinned builder image from a
  # run-local copy of what the guest is made of: the guest crate and the
  # program crate, laid out as under lez/escrow. Nothing else of the checkout
  # is in the Docker context, and no earlier guest target is reused. The
  # methods crate below builds the guest again from the checkout itself, and
  # both must be the pinned binary.
  guest_build_root="${artifact_target}/docker-guest-source"
  if [[ -e "$guest_build_root" ]]; then
    echo "run-local Docker guest source already exists: ${guest_build_root}" >&2
    exit 1
  fi
  mkdir -p "${guest_build_root}/methods/guest" "${guest_build_root}/program"
  cp "${guest_manifest}" "${guest_manifest%Cargo.toml}Cargo.lock" "${guest_build_root}/methods/guest/"
  cp -R "${guest_manifest%Cargo.toml}src" "${guest_build_root}/methods/guest/src"
  cp "${program_manifest}" "${program_manifest%Cargo.toml}Cargo.lock" "${guest_build_root}/program/"
  cp -R "${program_manifest%Cargo.toml}src" "${guest_build_root}/program/src"
  (
    cd "$guest_build_root"
    export RISC0_DOCKER_CONTAINER_TAG="$risc0_guest_builder_tag"
    export CARGO_TARGET_DIR="${guest_build_root}/target"
    "${escrow_cargo[@]}" risczero build --manifest-path methods/guest/Cargo.toml
  )
  mapfile -t docker_guest_elfs < <(
    find "${guest_build_root}/target" -type f -name "$guest_binary" -print
  )
  if [[ "${#docker_guest_elfs[@]}" -ne 1 ]]; then
    echo "expected exactly one guest program binary from the builder image, found ${#docker_guest_elfs[@]}" >&2
    exit 1
  fi
  docker_guest_elf="${docker_guest_elfs[0]}"
fi

# check_guest_identity <label> <file>: the file is the pinned program binary.
check_guest_identity() {
  local label="$1" file="$2" sha256 image_id
  sha256="$(sha256sum "$file" | cut -d ' ' -f 1)"
  image_id="$("$r0vm_bin" --elf "$file" --id)"
  if [[ "$sha256" != "$expected_binary_sha256" ]]; then
    echo "${label}: guest program binary digest drift: expected ${expected_binary_sha256}, got ${sha256}" >&2
    exit 1
  fi
  if [[ "$image_id" != "$expected_image_id" ]]; then
    echo "${label}: guest ImageID drift: expected ${expected_image_id}, got ${image_id}" >&2
    exit 1
  fi
  echo "${label}: guest program binary ${sha256}, ImageID ${image_id}"
}
check_guest_identity "builder image" "$docker_guest_elf"

if [[ "$guest_only" == "1" ]]; then
  mkdir -p "${artifact_target}/guest"
  cp "$docker_guest_elf" "${artifact_target}/guest/${guest_binary}"
  echo "guest program binary at ${artifact_target}/guest/${guest_binary}"
  exit 0
fi

if [[ "$skip_tests" != "1" ]]; then
  "${escrow_cargo[@]}" fmt --manifest-path "$methods_manifest" -- --check
  CARGO_TARGET_DIR="$artifact_target" \
    "${escrow_cargo[@]}" test --locked --manifest-path "$methods_manifest" --all-targets
  CARGO_TARGET_DIR="$artifact_target" \
    "${escrow_cargo[@]}" clippy --locked --manifest-path "$methods_manifest" --all-targets -- -D warnings
  CARGO_TARGET_DIR="$artifact_target" RUSTDOCFLAGS="-D warnings" \
    "${escrow_cargo[@]}" doc --locked --manifest-path "$methods_manifest" --no-deps
else
  # build only: the methods crate with its embedded guest, no host tests
  CARGO_TARGET_DIR="$artifact_target" \
    "${escrow_cargo[@]}" build --locked --manifest-path "$methods_manifest" --all-targets
fi

mapfile -t guest_elfs < <(
  find "${artifact_target}/riscv-guest" -type f -name "$guest_binary" -print
)
if [[ "${#guest_elfs[@]}" -ne 1 ]]; then
  echo "expected exactly one guest program binary embedded by the methods crate, found ${#guest_elfs[@]}" >&2
  exit 1
fi
check_guest_identity "methods crate" "${guest_elfs[0]}"

if [[ "$skip_tests" != "1" ]]; then
  "${escrow_cargo[@]}" fmt --manifest-path "$deployer_manifest" -- --check
  CARGO_TARGET_DIR="$artifact_target" \
    "${escrow_cargo[@]}" test --locked --manifest-path "$deployer_manifest" --all-targets
  CARGO_TARGET_DIR="$artifact_target" \
    "${escrow_cargo[@]}" clippy --locked --manifest-path "$deployer_manifest" --all-targets -- -D warnings
  CARGO_TARGET_DIR="$artifact_target" RUSTDOCFLAGS="-D warnings" \
    "${escrow_cargo[@]}" doc --locked --manifest-path "$deployer_manifest" --no-deps
else
  # build only: the deployer binary
  CARGO_TARGET_DIR="$artifact_target" \
    "${escrow_cargo[@]}" build --locked --manifest-path "$deployer_manifest" --bins
fi

# Locked sources: every graph takes LEZ from the pinned tag at the pinned
# commit and from nowhere else, resolves one risc0-zkvm, the pinned one, and
# has no SPEL.
check_locked_sources() {
  local label="$1" lockfile="$2" source
  [[ -f "$lockfile" ]] || {
    echo "missing independently locked ${label} graph: ${lockfile}" >&2
    exit 1
  }
  rg -Fq "logos-execution-zone.git?tag=${lez_tag}#${lez_commit}" "$lockfile" || {
    echo "${label} lockfile did not resolve LEZ ${lez_tag} to ${lez_commit}" >&2
    exit 1
  }
  while IFS= read -r source; do
    if [[ "$source" != "source = \"git+https://github.com/logos-blockchain/logos-execution-zone.git?tag=${lez_tag}#${lez_commit}\"" ]]; then
      echo "unexpected ${label} LEZ source identity: ${source}" >&2
      exit 1
    fi
  done < <(rg 'source = "git\+[^"]*logos-execution-zone' "$lockfile")
  if rg -q 'source = "git\+[^"]*/spel(\.git)?[?#"]' "$lockfile"; then
    echo "${label} lockfile contains the SPEL source graph" >&2
    exit 1
  fi
  if [[ "$(rg -U -o 'name = "risc0-zkvm"\nversion = "[^"]*"' "$lockfile" | rg -o 'version = .*')" \
    != "version = \"${risc0_version}\"" ]]; then
    echo "${label} lockfile does not resolve exactly risc0-zkvm ${risc0_version}" >&2
    exit 1
  fi
}
check_locked_sources "program" "lez/escrow/program/Cargo.lock"
check_locked_sources "methods" "lez/escrow/methods/Cargo.lock"
check_locked_sources "guest" "lez/escrow/methods/guest/Cargo.lock"
check_locked_sources "deployer" "lez/escrow/deployer/Cargo.lock"

# Dependency policy. Each graph's deny.toml lists the advisories it accepts
# and why; the lists below are the reviewed ones, so an added exception fails
# here until this script changes with it.
check_policy_advisories() {
  local label="$1" policy="$2" expected actual
  shift 2
  expected="$(printf '%s\n' "$@" | sort -u)"
  actual="$(rg -o 'id = "RUSTSEC-[0-9]{4}-[0-9]{4}"' "$policy" | rg -o 'RUSTSEC-[0-9]{4}-[0-9]{4}' | sort -u)"
  if [[ "$actual" != "$expected" ]]; then
    echo "${label} advisory exceptions changed; review this graph's scope and reachability" >&2
    exit 1
  fi
  if rg -q 'crate = "[^"]*", reason' "$policy"; then
    echo "${label} policy exempts a yanked crate" >&2
    exit 1
  fi
}
check_policy_advisories "program" "lez/escrow/program/deny.toml" \
  RUSTSEC-2025-0055
check_policy_advisories "guest" "lez/escrow/methods/guest/deny.toml" \
  RUSTSEC-2025-0055
check_policy_advisories "methods" "lez/escrow/methods/deny.toml" \
  RUSTSEC-2023-0071 \
  RUSTSEC-2025-0055 \
  RUSTSEC-2026-0387
check_policy_advisories "deployer" "lez/escrow/deployer/deny.toml" \
  RUSTSEC-2023-0071 \
  RUSTSEC-2025-0055 \
  RUSTSEC-2026-0387

# What the accepted advisories rest on.
# RUSTSEC-2025-0055: tracing-subscriber's fmt formatter is not compiled.
check_tracing_features() {
  local label="$1" manifest="$2" tree
  tree="$("${escrow_cargo[@]}" tree --locked --manifest-path "$manifest" --all-features -e features \
    -i tracing-subscriber@0.2.25 2>/dev/null)" || {
    echo "${label} graph no longer has tracing-subscriber 0.2.25; remove RUSTSEC-2025-0055 from its deny.toml" >&2
    exit 1
  }
  if rg -q 'tracing-subscriber feature "(fmt|ansi|default)"' <<<"$tree"; then
    echo "tracing-subscriber's fmt formatter entered the ${label} graph" >&2
    exit 1
  fi
  rg -Fq "ark-relations v0.5.1" <<<"$tree" || {
    echo "reviewed ${label} tracing-subscriber path changed: missing ark-relations v0.5.1" >&2
    exit 1
  }
}
# RUSTSEC-2023-0071: rsa comes through rzup alone, built without the feature
# that signs with a private key.
check_rzup_features() {
  local label="$1" manifest="$2" dependents features
  dependents="$("${escrow_cargo[@]}" tree --locked --manifest-path "$manifest" --all-features \
    -i rsa@0.9.10 --depth 1 --prefix none 2>/dev/null)" || {
    echo "${label} graph no longer has rsa 0.9.10; remove RUSTSEC-2023-0071 from its deny.toml" >&2
    exit 1
  }
  if [[ "$dependents" != "rsa v0.9.10"$'\n'"rzup v${rzup_version}" ]]; then
    echo "reviewed ${label} rsa path changed: rsa 0.9.10 must have rzup ${rzup_version} as its only dependent" >&2
    exit 1
  fi
  features="$("${escrow_cargo[@]}" tree --locked --manifest-path "$manifest" --all-features -e features \
    -i "rzup@${rzup_version}" 2>/dev/null)"
  if rg -q 'rzup feature "(publish|install|default)"' <<<"$features"; then
    echo "rzup's publish or install feature entered the ${label} graph" >&2
    exit 1
  fi
}
check_tracing_features "program" "$program_manifest"
check_tracing_features "guest" "$guest_manifest"
check_tracing_features "methods" "$methods_manifest"
check_tracing_features "deployer" "$deployer_manifest"
check_rzup_features "methods" "$methods_manifest"
check_rzup_features "deployer" "$deployer_manifest"
# RUSTSEC-2026-0387: in the methods graph the crate signs test keys only.
if rg -q '^lee[[:space:]]*=' <(sed -n '/^\[dependencies\]/,/^\[/p' lez/escrow/methods/Cargo.toml); then
  echo "lee became a dependency of the methods crate outside its tests; review RUSTSEC-2026-0387 there" >&2
  exit 1
fi

if [[ "$skip_tests" != "1" ]]; then
  "${escrow_cargo[@]}" deny --version >/dev/null 2>&1 || {
    echo "cargo-deny is required by the LEZ escrow dependency policy (ci.yml pins 0.19.9)" >&2
    exit 1
  }
  for graph in lez/escrow/program lez/escrow/methods lez/escrow/methods/guest lez/escrow/deployer; do
    "${escrow_cargo[@]}" deny --manifest-path "${graph}/Cargo.toml" --locked --all-features \
      check --config "${graph}/deny.toml" advisories bans licenses sources
  done
fi

echo "LEZ escrow verified: guest program binary ${expected_binary_sha256}, ImageID ${expected_image_id}, LEZ ${lez_tag} (${lez_commit}), RISC Zero ${risc0_version}"
