#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

root_manifest="compat/lez-v0.2-provisional/Cargo.toml"
methods_manifest="compat/lez-v0.2-provisional/escrow/methods/Cargo.toml"
guest_manifest="compat/lez-v0.2-provisional/escrow/methods/guest/Cargo.toml"
deployer_manifest="compat/lez-v0.2-provisional/escrow/deployer/Cargo.toml"
artifact_manifest="compat/lez-v0.2-provisional/escrow/methods/guest/deployment-manifest.toml"
spel_commit="7f13e71f91372a32e26b71d19dbbb60532711048"
lez_commit="47eba256479f6f785acbd138834340703cd03401"
compat_test_sha256="542f1a8a9ce00ec2c83f92287ac210719245e4b8502122bef4d2e65289c601d9"
risc0_version="3.0.5"
risc0_rust_version="1.94.1"
rzup_version="0.5.1"
circuits_version="v0.4.2"
circuits_sha256="e9131ffac8b08a80e1a7152b34fdd5d5c52674d4cb396e8162131ca5dd7c858d"
expected_elf_sha256="3a016fd0059390384da2d6f86d366e6f2036b6ffdda3c8b5cd4a7d965bdc47f3"
expected_image_id="ca66e0dc4118597e0a9010670fd49aec923bba9c332e9e6a26d9208dbdf6af98"
expected_idl_sha256="04895050affb173d3e87329994ecbbed54781a38d5454ce5b36e155916e4134f"
expected_generated_client_sha256="20d9cd5721bc0121fd21954e9826b219e0050c33a5d599992c170ef7c5da8c72"
risc0_guest_builder_tag="r0.1.94.1@sha256:c2f63fdd720337c0727e05c5e1733083baba04c00a864a89b0e3f4f8d92617be"
risc0_guest_builder="risczero/risc0-guest-builder:${risc0_guest_builder_tag}"
run_id="${RUN_ID:-local-$$}"
if [[ ! "$run_id" =~ ^[a-z0-9][a-z0-9_-]*$ ]]; then
  echo "RUN_ID must contain only lowercase letters, numbers, underscores, or hyphens" >&2
  exit 1
fi

# rzup reads GITHUB_TOKEN (rzup 0.5.1 src/env.rs) and sends it as a bearer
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
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}/lez-v02-provisional-target-${run_id}}"
export LEZ_V02_TOOL_DIR="${LEZ_V02_TOOL_DIR:-${TMPDIR:-/tmp}/lez-v02-provisional-tools-${run_id}}"
guest_target="${LEZ_V02_GUEST_TARGET_DIR:-${TMPDIR:-/tmp}/lez-v02-provisional-guest-${run_id}}"
artifact_target="${LEZ_V02_ARTIFACT_TARGET_DIR:-${TMPDIR:-/tmp}/lez-v02-provisional-artifact-${run_id}}"
risc0_home="${LEZ_V02_TOOL_DIR}/home"
isolated_cargo_home="${LEZ_V02_TOOL_DIR}/cargo-home"
rzup_bin="${LEZ_V02_TOOL_DIR}/bin/rzup"
r0vm_bin="${risc0_home}/extensions/v${risc0_version}-cargo-risczero-x86_64-unknown-linux-gnu/r0vm"
circuits_dir="${LOGOS_BLOCKCHAIN_CIRCUITS:-${LEZ_V02_TOOL_DIR}/logos-blockchain-circuits-${circuits_version}}"
mkdir -p \
  "$CARGO_TARGET_DIR" \
  "$guest_target" \
  "$artifact_target" \
  "${LEZ_V02_TOOL_DIR}/bin" \
  "$isolated_cargo_home"

for command in cargo cp curl cut docker find gcc mktemp rg sha256sum tar; do
  command -v "$command" >/dev/null || {
    echo "${command} is required by the provisional LEZ v0.2 verification" >&2
    exit 1
  }
done

if [[ ! -x "$rzup_bin" ]]; then
  CARGO_HOME="$isolated_cargo_home" \
    cargo install rzup --version "$rzup_version" --locked --root "$LEZ_V02_TOOL_DIR"
fi
if [[ "$($rzup_bin --version)" != "rzup ${rzup_version}" ]]; then
  echo "expected rzup ${rzup_version} at ${rzup_bin}" >&2
  exit 1
fi

if [[ "${LEZ_NATIVE_TOOLS:-0}" != "1" ]]; then
if ! RISC0_HOME="$risc0_home" "$rzup_bin" show | rg -q "rust.*${risc0_rust_version}"; then
  RISC0_HOME="$risc0_home" CARGO_HOME="$isolated_cargo_home" \
    rzup_install rust "$risc0_rust_version"
fi
if [[ ! -x "$r0vm_bin" ]]; then
  RISC0_HOME="$risc0_home" CARGO_HOME="$isolated_cargo_home" \
    rzup_install r0vm "$risc0_version"
fi
fi

# local(arm64): upstream ships no aarch64-linux cargo-risczero/r0vm release
# assets; use a source-built cargo-risczero and a pre-staged native r0vm.
if [[ "${LEZ_NATIVE_TOOLS:-0}" == "1" ]]; then
  export LEZ_V02_NATIVE_R0VM="${LEZ_V02_NATIVE_R0VM:-/provision/tools-arm/bin/r0vm}"
  [[ -x "$LEZ_V02_NATIVE_R0VM" ]] || {
    echo "LEZ_NATIVE_TOOLS requires ${LEZ_V02_NATIVE_R0VM} (built from the risc0 v${risc0_version} tag)" >&2
    exit 1
  }
  if [[ ! -x "${LEZ_V02_TOOL_DIR}/bin/cargo-risczero" ]]; then
    CARGO_HOME="$isolated_cargo_home" \
      cargo install cargo-risczero --version "${risc0_version}" --locked --bin cargo-risczero --root "${LEZ_V02_TOOL_DIR}"
  fi
  export PATH="${LEZ_V02_TOOL_DIR}/bin:${PATH}"
  export RISC0_SERVER_PATH="$LEZ_V02_NATIVE_R0VM"
  r0vm_bin="$LEZ_V02_NATIVE_R0VM"
  # risc0-build probes rzup for a default rust version even when the guest is
  # built inside the pinned docker image; a stub home satisfies the probe.
  export RISC0_HOME="${LEZ_V02_NATIVE_RISC0_HOME:-/tmp/lez-risc0-home}"
  if [[ "$(cargo risczero --version)" != "cargo-risczero ${risc0_version}" ]]; then
    echo "expected cargo-risczero ${risc0_version}" >&2
    exit 1
  fi
  if [[ "$($LEZ_V02_NATIVE_R0VM --version)" != "risc0-r0vm ${risc0_version}" ]]; then
    echo "expected r0vm ${risc0_version}" >&2
    exit 1
  fi
else

export PATH="${isolated_cargo_home}/bin:${LEZ_V02_TOOL_DIR}/bin:${PATH}"
export RISC0_HOME="$risc0_home"
export RISC0_SERVER_PATH="$r0vm_bin"
if [[ "$(cargo risczero --version)" != "cargo-risczero ${risc0_version}" ]]; then
  echo "expected cargo-risczero ${risc0_version}" >&2
  exit 1
fi
if [[ "$($r0vm_bin --version)" != "risc0-r0vm ${risc0_version}" ]]; then
  echo "expected r0vm ${risc0_version}" >&2
  exit 1
fi

fi

if [[ ! -f "${circuits_dir}/VERSION" ]] || [[ "$(<"${circuits_dir}/VERSION")" != "$circuits_version" ]]; then
  scratch="$(mktemp -d "${TMPDIR:-/tmp}/lez-v02-circuits-${run_id}.XXXXXX")"
  trap 'rm -rf "$scratch"' EXIT
  circuits_arch="x86_64"
  [[ "$(uname -m)" == "aarch64" ]] && circuits_arch="aarch64"
  archive="${scratch}/logos-blockchain-circuits-${circuits_version}-linux-${circuits_arch}.tar.gz"
  circuits_sha256="e9131ffac8b08a80e1a7152b34fdd5d5c52674d4cb396e8162131ca5dd7c858d"
  [[ "$circuits_arch" == "aarch64" ]] && circuits_sha256="6bc99a6e1f31b164f3553d45848d9318ac6d783f786fa56b5554e755f582e889"
  curl --fail --silent --show-error --location --retry 3 \
    --output "$archive" \
    "https://github.com/logos-blockchain/logos-blockchain-circuits/releases/download/${circuits_version}/logos-blockchain-circuits-${circuits_version}-linux-${circuits_arch}.tar.gz"
  printf '%s  %s\n' "$circuits_sha256" "$archive" | sha256sum --check --strict
  mkdir -p "$circuits_dir"
  tar -xzf "$archive" -C "$circuits_dir" --strip-components=1
fi
export LOGOS_BLOCKCHAIN_CIRCUITS="$circuits_dir"

gcc_include="$(gcc -print-file-name=include)"
export BINDGEN_EXTRA_CLANG_ARGS="-I${gcc_include}${BINDGEN_EXTRA_CLANG_ARGS:+ ${BINDGEN_EXTRA_CLANG_ARGS}}"

# LEZ_V02_GUEST_ONLY=1: only the digest-pinned Docker guest build and its
# checks, for a job that builds the guest where the pinned amd64 builder image
# runs natively and hands the ELF to the arm64 deployer build
# (LEZ_V02_PREBUILT_GUEST_ELF below).
if [[ "${LEZ_V02_GUEST_ONLY:-0}" != "1" ]]; then
# local arm64 lane: skip host test gates (they are host-arch coverage, not artifact identity)
if [[ "${LEZ_SKIP_TESTS:-0}" != "1" ]]; then
cargo fmt --manifest-path "$root_manifest" -- --check
cargo test --locked --manifest-path "$root_manifest" --all-targets
cargo clippy --locked --manifest-path "$root_manifest" --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --manifest-path "$root_manifest" --no-deps
cargo fmt --manifest-path "$guest_manifest" -- --check
fi
CARGO_TARGET_DIR="$guest_target" \
  cargo check --locked --manifest-path "$guest_manifest" --bins
CARGO_TARGET_DIR="$guest_target" \
  cargo clippy --locked --manifest-path "$guest_manifest" --bins -- -D warnings
CARGO_TARGET_DIR="$guest_target" RUSTDOCFLAGS="-D warnings" \
  cargo doc --locked --manifest-path "$guest_manifest" --no-deps --bins
fi

if [[ -n "${LEZ_V02_PREBUILT_GUEST_ELF:-}" ]]; then
# A guest ELF built elsewhere by the same digest-pinned builder image (the
# image exists only for amd64). It faces the same digest and ImageID checks
# as a guest built here, and the methods crate embeds it (build.rs) instead of
# running the builder image.
docker_guest_elf="$LEZ_V02_PREBUILT_GUEST_ELF"
if [[ ! -f "$docker_guest_elf" ]]; then
  echo "LEZ_V02_PREBUILT_GUEST_ELF is not a file: ${docker_guest_elf}" >&2
  exit 1
fi
else
# Build the deployment artifact with the official digest-pinned Risc0 builder
# in a run-local copy so concurrent work cannot share or overwrite guest target
# state. Host-side methods/deployer tests below independently embed a real guest.
guest_build_root="${artifact_target}/docker-guest-source"
guest_build_manifest_dir="${guest_build_root}/escrow/methods/guest"
guest_build_contract_dir="${guest_build_root}/escrow/src"
if [[ -e "$guest_build_root" ]]; then
  echo "run-local Docker guest source already exists: ${guest_build_root}" >&2
  exit 1
fi
mkdir -p "$guest_build_manifest_dir" "$guest_build_contract_dir"
cp "${guest_manifest%Cargo.toml}Cargo.toml" "$guest_build_manifest_dir/Cargo.toml"
cp "${guest_manifest%Cargo.toml}Cargo.lock" "$guest_build_manifest_dir/Cargo.lock"
cp -R "${guest_manifest%Cargo.toml}src" "$guest_build_manifest_dir/src"
cp "compat/lez-v0.2-provisional/escrow/src/lib.rs" "$guest_build_contract_dir/lib.rs"
(
  cd "$guest_build_root"
  export RISC0_DOCKER_CONTAINER_TAG="$risc0_guest_builder_tag"
  export CARGO_TARGET_DIR="${guest_build_root}/target"
  cargo risczero build --manifest-path escrow/methods/guest/Cargo.toml
)
mapfile -t docker_guest_elfs < <(
  find "$guest_build_root/target" -type f -name 'zec_escrow_v02.bin' -print
)
if [[ "${#docker_guest_elfs[@]}" -ne 1 ]]; then
  echo "expected exactly one digest-pinned Docker guest ELF, found ${#docker_guest_elfs[@]}" >&2
  exit 1
fi
docker_guest_elf="${docker_guest_elfs[0]}"
fi
docker_elf_sha256="$(sha256sum "$docker_guest_elf" | cut -d ' ' -f 1)"
docker_image_id="$($r0vm_bin --elf "$docker_guest_elf" --id)"
if [[ "$docker_elf_sha256" != "$expected_elf_sha256" ]]; then
  echo "Docker-built v0.2 guest ELF digest drift: expected ${expected_elf_sha256}, got ${docker_elf_sha256}" >&2
  exit 1
fi
if [[ "$docker_image_id" != "$expected_image_id" ]]; then
  echo "Docker-built v0.2 guest ImageID drift: expected ${expected_image_id}, got ${docker_image_id}" >&2
  exit 1
fi
rg -Fqx "risc0_guest_builder = \"${risc0_guest_builder}\"" "$artifact_manifest"

if [[ "${LEZ_V02_GUEST_ONLY:-0}" == "1" ]]; then
  mkdir -p "${artifact_target}/guest"
  cp "$docker_guest_elf" "${artifact_target}/guest/zec_escrow_v02.bin"
  echo "guest ELF ${docker_elf_sha256} (ImageID ${docker_image_id}) at ${artifact_target}/guest/zec_escrow_v02.bin"
  exit 0
fi

if [[ "${LEZ_SKIP_TESTS:-0}" != "1" ]]; then
cargo fmt --manifest-path "$methods_manifest" -- --check
CARGO_TARGET_DIR="$artifact_target" \
  cargo test --locked --manifest-path "$methods_manifest" --all-targets
CARGO_TARGET_DIR="$artifact_target" \
  cargo clippy --locked --manifest-path "$methods_manifest" --all-targets -- -D warnings
CARGO_TARGET_DIR="$artifact_target" RUSTDOCFLAGS="-D warnings" \
  cargo doc --locked --manifest-path "$methods_manifest" --no-deps
else
# build-only: produce the riscv-guest artifacts without executing host tests
CARGO_TARGET_DIR="$artifact_target" \
  cargo build --locked --manifest-path "$methods_manifest" --all-targets
fi

mapfile -t guest_elfs < <(
  find "$artifact_target/riscv-guest" -type f -name 'zec_escrow_v02.bin' -print
)
if [[ "${#guest_elfs[@]}" -ne 1 ]]; then
  echo "expected exactly one run-isolated combined v0.2 guest ELF, found ${#guest_elfs[@]}" >&2
  exit 1
fi
guest_elf="${guest_elfs[0]}"
actual_elf_sha256="$(sha256sum "$guest_elf" | cut -d ' ' -f 1)"
actual_image_id="$($r0vm_bin --elf "$guest_elf" --id)"
if [[ "$actual_elf_sha256" != "$expected_elf_sha256" ]]; then
  echo "v0.2 guest ELF digest drift: expected ${expected_elf_sha256}, got ${actual_elf_sha256}" >&2
  exit 1
fi
if [[ "$actual_image_id" != "$expected_image_id" ]]; then
  echo "v0.2 guest ImageID drift: expected ${expected_image_id}, got ${actual_image_id}" >&2
  exit 1
fi
rg -Fqx "elf_sha256 = \"${actual_elf_sha256}\"" "$artifact_manifest"
rg -Fqx "image_id = \"${actual_image_id}\"" "$artifact_manifest"
rg -Fqx "idl_sha256 = \"${expected_idl_sha256}\"" "$artifact_manifest"
rg -Fqx "generated_client_sha256 = \"${expected_generated_client_sha256}\"" "$artifact_manifest"
rg -Fqx 'instruction_count = 18' "$artifact_manifest"
rg -Fqx 'initialize_token_witnessed_variant = 11' "$artifact_manifest"
rg -Fqx 'claim_token_witnessed_variant = 12' "$artifact_manifest"
rg -Fqx 'artifact_status = "locally-built-artifact-checked"' "$artifact_manifest"
rg -Fqx 'transaction_hash = "pending"' "$artifact_manifest"
rg -Fqx 'inclusion_block_id = 0' "$artifact_manifest"
rg -Fqx 'inclusion_block_hash = "pending"' "$artifact_manifest"

if [[ "${LEZ_SKIP_TESTS:-0}" != "1" ]]; then
cargo fmt --manifest-path "$deployer_manifest" -- --check
CARGO_TARGET_DIR="$artifact_target" \
  cargo test --locked --manifest-path "$deployer_manifest" --all-targets
CARGO_TARGET_DIR="$artifact_target" \
  cargo clippy --locked --manifest-path "$deployer_manifest" --all-targets -- -D warnings
CARGO_TARGET_DIR="$artifact_target" RUSTDOCFLAGS="-D warnings" \
  cargo doc --locked --manifest-path "$deployer_manifest" --no-deps --bins
else
# build-only: the M3 lane needs the native deployer binary
CARGO_TARGET_DIR="$artifact_target" \
  cargo build --locked --manifest-path "$deployer_manifest" --bins
fi

lockfile="compat/lez-v0.2-provisional/Cargo.lock"
rg -Fq "?rev=${spel_commit}#${spel_commit}" "$lockfile" || {
  echo "provisional lockfile did not resolve exact SPEL PR head ${spel_commit}" >&2
  exit 1
}
rg -Fq "?tag=v0.2.4#${lez_commit}" "$lockfile" || {
  echo "provisional lockfile did not resolve LEZ v0.2.4 to ${lez_commit}" >&2
  exit 1
}
if rg -q 'logos-execution-zone\.git\?rev=' "$lockfile"; then
  echo "LEZ revision source would duplicate PR #238's tag-based lee_core types" >&2
  exit 1
fi
while IFS= read -r source; do
  if [[ "$source" != *"?tag=v0.2.4#${lez_commit}"* ]]; then
    echo "unexpected LEZ source identity: ${source}" >&2
    exit 1
  fi
done < <(rg 'source = "git\+https://github.com/logos-blockchain/logos-execution-zone\.git' "$lockfile")

check_locked_sources() {
  local label="$1"
  local nested_lockfile="$2"
  local require_spel="$3"

  [[ -f "$nested_lockfile" ]] || {
    echo "missing independently locked ${label} graph: ${nested_lockfile}" >&2
    exit 1
  }
  rg -Fq "?tag=v0.2.4#${lez_commit}" "$nested_lockfile" || {
    echo "${label} lockfile did not resolve LEZ v0.2.4 to ${lez_commit}" >&2
    exit 1
  }
  if rg -q 'logos-execution-zone\.git\?rev=' "$nested_lockfile"; then
    echo "${label} lockfile contains a revision-based duplicate LEZ identity" >&2
    exit 1
  fi
  while IFS= read -r source; do
    if [[ "$source" != *"?tag=v0.2.4#${lez_commit}"* ]]; then
      echo "unexpected ${label} LEZ source identity: ${source}" >&2
      exit 1
    fi
  done < <(rg 'source = "git\+https://github.com/logos-blockchain/logos-execution-zone\.git' "$nested_lockfile")

  if [[ "$require_spel" == "yes" ]]; then
    rg -Fq "?rev=${spel_commit}#${spel_commit}" "$nested_lockfile" || {
      echo "${label} lockfile did not resolve exact SPEL PR head ${spel_commit}" >&2
      exit 1
    }
  elif rg -q 'source = "git\+https://github.com/logos-co/spel\.git' "$nested_lockfile"; then
    echo "${label} unexpectedly contains the SPEL source graph" >&2
    exit 1
  fi
}

check_locked_sources \
  "methods" \
  "compat/lez-v0.2-provisional/escrow/methods/Cargo.lock" \
  yes
check_locked_sources \
  "guest" \
  "compat/lez-v0.2-provisional/escrow/methods/guest/Cargo.lock" \
  yes
# The deployer embeds the checked methods crate so it can validate the exact
# witnessed-token public assembly and ImageID. That requires the same pinned
# SPEL core graph; the focused deployer policy test separately keeps the full
# upstream wallet graph out of the deployment binary.
check_locked_sources \
  "deployer" \
  "compat/lez-v0.2-provisional/escrow/deployer/Cargo.lock" \
  yes

expected_root_advisories="$(printf '%s\n' \
  RUSTSEC-2023-0071 \
  RUSTSEC-2025-0055 \
  RUSTSEC-2026-0118 \
  RUSTSEC-2026-0119 \
  RUSTSEC-2026-0387 \
  RUSTSEC-2026-0391 \
  RUSTSEC-2026-0398 \
  RUSTSEC-2026-0403 \
  RUSTSEC-2026-0487 \
  RUSTSEC-2026-0489 \
  RUSTSEC-2026-0490 \
  RUSTSEC-2026-0491 \
  RUSTSEC-2026-0505 \
  RUSTSEC-2026-0511 \
  RUSTSEC-2026-0512 \
  RUSTSEC-2026-0514 \
  RUSTSEC-2026-0525 \
  RUSTSEC-2026-0530 \
  RUSTSEC-2026-0531 \
  RUSTSEC-2026-0534 \
  RUSTSEC-2026-0535 \
  RUSTSEC-2026-0536 \
  RUSTSEC-2026-0537 \
  RUSTSEC-2026-0538 \
  RUSTSEC-2026-0549 \
  RUSTSEC-2026-0550 \
  RUSTSEC-2026-0551 \
  RUSTSEC-2026-0620)"
actual_root_advisories="$(rg -o 'RUSTSEC-[0-9]{4}-[0-9]{4}' compat/lez-v0.2-provisional/deny.toml | sort -u)"
if [[ "$actual_root_advisories" != "$expected_root_advisories" ]]; then
  echo "provisional root advisory exceptions changed; review scope and reachability" >&2
  exit 1
fi

check_policy_advisories() {
  local label="$1"
  local policy="$2"
  shift 2
  local expected
  local actual
  expected="$(printf '%s\n' "$@" | sort -u)"
  actual="$(rg -o 'RUSTSEC-[0-9]{4}-[0-9]{4}' "$policy" | sort -u)"
  if [[ "$actual" != "$expected" ]]; then
    echo "${label} advisory exceptions changed; review graph-local scope and reachability" >&2
    exit 1
  fi
}

check_policy_advisories \
  "methods" \
  "compat/lez-v0.2-provisional/escrow/methods/deny.toml" \
  RUSTSEC-2023-0071 \
  RUSTSEC-2025-0055 \
  RUSTSEC-2026-0387
check_policy_advisories \
  "guest" \
  "compat/lez-v0.2-provisional/escrow/methods/guest/deny.toml" \
  RUSTSEC-2023-0071 \
  RUSTSEC-2025-0055 \
  RUSTSEC-2026-0285 \
  RUSTSEC-2026-0346 \
  RUSTSEC-2026-0348 \
  RUSTSEC-2026-0349 \
  RUSTSEC-2026-0381 \
  RUSTSEC-2026-0385
check_policy_advisories \
  "deployer" \
  "compat/lez-v0.2-provisional/escrow/deployer/deny.toml" \
  RUSTSEC-2023-0071 \
  RUSTSEC-2025-0055 \
  RUSTSEC-2026-0118 \
  RUSTSEC-2026-0119 \
  RUSTSEC-2026-0387 \
  RUSTSEC-2026-0487 \
  RUSTSEC-2026-0489 \
  RUSTSEC-2026-0490 \
  RUSTSEC-2026-0491 \
  RUSTSEC-2026-0505 \
  RUSTSEC-2026-0511 \
  RUSTSEC-2026-0512 \
  RUSTSEC-2026-0514 \
  RUSTSEC-2026-0525 \
  RUSTSEC-2026-0530 \
  RUSTSEC-2026-0531 \
  RUSTSEC-2026-0534 \
  RUSTSEC-2026-0535 \
  RUSTSEC-2026-0536 \
  RUSTSEC-2026-0537 \
  RUSTSEC-2026-0538 \
  RUSTSEC-2026-0549 \
  RUSTSEC-2026-0550 \
  RUSTSEC-2026-0551 \
  RUSTSEC-2026-0620

rsa_tree="$(cargo tree --locked --manifest-path "$root_manifest" -e features -i rsa@0.9.10)"
for dependency in "rzup v0.5.1" "risc0-zkvm v3.0.5" "lee_core v0.1.0"; do
  if ! rg -Fq "$dependency" <<<"$rsa_tree"; then
    echo "reviewed RSA advisory path changed: missing ${dependency}" >&2
    exit 1
  fi
done
if rg -q 'rzup feature "(publish|install)"' <<<"$rsa_tree"; then
  echo "unsafe rzup private-key/install feature entered the provisional graph" >&2
  exit 1
fi

tracing_tree="$(cargo tree --locked --manifest-path "$root_manifest" -e features -p tracing-subscriber@0.2.25)"
if rg -q 'tracing-subscriber feature "(fmt|ansi)"' <<<"$tracing_tree"; then
  echo "vulnerable tracing-subscriber formatter entered the provisional graph" >&2
  exit 1
fi
tracing_reverse="$(cargo tree --locked --manifest-path "$root_manifest" -e features -i tracing-subscriber@0.2.25)"
for dependency in "ark-relations v0.5.1" "risc0-groth16 v3.0.4" "risc0-zkvm v3.0.5" "lee_core v0.1.0"; do
  if ! rg -Fq "$dependency" <<<"$tracing_reverse"; then
    echo "reviewed tracing advisory path changed: missing ${dependency}" >&2
    exit 1
  fi
done

hickory_tree="$(cargo tree --locked --manifest-path "$root_manifest" -e features -p hickory-proto@0.25.0-alpha.5)"
if rg -q 'hickory-proto feature "dnssec-(ring|aws-lc-rs)"' <<<"$hickory_tree"; then
  echo "DNSSEC validation entered the advisory-constrained Hickory graph" >&2
  exit 1
fi
hickory_reverse="$(cargo tree --locked --manifest-path "$root_manifest" -e features -i hickory-proto@0.25.0-alpha.5)"
for dependency in "hickory-resolver v0.25.0-alpha.5" "libp2p-dns v0.43.0" "sequencer_service v0.1.0"; do
  if ! rg -Fq "$dependency" <<<"$hickory_reverse"; then
    echo "reviewed Hickory advisory path changed: missing ${dependency}" >&2
    exit 1
  fi
done

check_risc0_advisory_features() {
  local label="$1"
  local manifest="$2"
  local nested_rsa_tree
  local nested_tracing_tree

  nested_rsa_tree="$(cargo tree --locked --manifest-path "$manifest" -e features -i rsa@0.9.10)"
  for dependency in "rzup v0.5.1" "risc0-zkvm v3.0.5"; do
    if ! rg -Fq "$dependency" <<<"$nested_rsa_tree"; then
      echo "reviewed ${label} RSA advisory path changed: missing ${dependency}" >&2
      exit 1
    fi
  done
  if rg -q 'rzup feature "(publish|install)"' <<<"$nested_rsa_tree"; then
    echo "unsafe rzup private-key/install feature entered the ${label} graph" >&2
    exit 1
  fi

  nested_tracing_tree="$(cargo tree --locked --manifest-path "$manifest" -e features -p tracing-subscriber@0.2.25)"
  if rg -q 'tracing-subscriber feature "(fmt|ansi)"' <<<"$nested_tracing_tree"; then
    echo "vulnerable tracing-subscriber formatter entered the ${label} graph" >&2
    exit 1
  fi
}

check_risc0_advisory_features "methods" "$methods_manifest"
check_risc0_advisory_features "guest" "$guest_manifest"
check_risc0_advisory_features "deployer" "$deployer_manifest"

deployer_hickory_tree="$(cargo tree --locked --manifest-path "$deployer_manifest" -e features -p hickory-proto@0.25.0-alpha.5)"
if rg -q 'hickory-proto feature "dnssec-(ring|aws-lc-rs)"' <<<"$deployer_hickory_tree"; then
  echo "DNSSEC validation entered the deployer advisory-constrained Hickory graph" >&2
  exit 1
fi
deployer_hickory_reverse="$(cargo tree --locked --manifest-path "$deployer_manifest" -e features -i hickory-proto@0.25.0-alpha.5)"
rg -Fq "libp2p-dns v0.43.0" <<<"$deployer_hickory_reverse" || {
  echo "reviewed deployer Hickory advisory path changed" >&2
  exit 1
}
rg -Fq 'const OFFICIAL_RPC_URL: &str = "https://testnet.lez.logos.co";' \
  compat/lez-v0.2-provisional/escrow/deployer/src/main.rs
if rg -q '^sequencer_service[[:space:]]*=' \
  compat/lez-v0.2-provisional/escrow/deployer/Cargo.toml; then
  echo "executable sequencer service entered the bounded deployment graph" >&2
  exit 1
fi

compat_test="compat/lez-v0.2-provisional/tests/compatibility.rs"
actual_compat_test_sha256="$(sha256sum "$compat_test" | cut -d ' ' -f 1)"
if [[ "$actual_compat_test_sha256" != "$compat_test_sha256" ]]; then
  echo "compile-only compatibility test changed; review Hickory advisory exceptions" >&2
  exit 1
fi
rg -Fq 'drop(standalone);' "$compat_test" || {
  echo "compile-only standalone future is no longer explicitly dropped" >&2
  exit 1
}
for forbidden in '#[tokio::test' '.await' 'block_on(' 'check_health(' 'send_transaction('; do
  if rg -Fq "$forbidden" "$compat_test"; then
    echo "compile-only Hickory exception invalidated by executable test pattern: ${forbidden}" >&2
    exit 1
  fi
done
