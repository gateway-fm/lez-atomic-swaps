#!/usr/bin/env bash
# Runs the format, lint and doc checks of every Cargo workspace in the
# repository, and the cheap repository linters, with the flags CI uses.
# Run it before every push. The lint jobs that open ci.yml run it with
# --rust-only: one --fast, the others --separate, sharded with --workspace
# (issue #171).
#
#   scripts/check-all.sh             every workspace: fmt, then clippy and doc
#                                    where CI or a verifier runs them
#   scripts/check-all.sh --fast      fmt of every workspace, clippy and doc of
#                                    the root workspace only
#   scripts/check-all.sh --separate  fmt of every workspace, clippy and doc of
#                                    the separate workspaces only (with --fast,
#                                    this splits a full run over two CI jobs)
#   scripts/check-all.sh --separate --workspace <manifest> [--workspace ...]
#                                    lint only the named separate workspaces
#                                    (the CI matrix shards them this way)
#   scripts/check-all.sh --rust-only skip the shell, workflow and Dockerfile
#                                    linters (CI runs them in its quality job)
#   scripts/check-all.sh --list-workspaces
#   scripts/check-all.sh --list-separate-lint (the ones CI must shard)
#
# The commands are those of the rust job in .github/workflows/ci.yml and of
# scripts/verify-lez-escrow.sh, verify-lez-sidecar.sh and
# verify-lez-xmr-release-service.sh. Those still run their own checks;
# scripts/test-check-all-workspaces.sh fails when this list and the tree, or
# these commands and theirs, drift apart. The escrow crates are formatted and
# linted with the Rust toolchain their verifier names (rustup toolchain
# install 1.98.1 --component clippy rustfmt). The two that embed the guest are
# linted with RISC0_SKIP_BUILD=1: no guest build and no container. The pinned
# guest itself is built and checked by the lez-escrow job.
#
# Runs on Linux and macOS (bash 3.2 or later). Every check runs even after
# one fails; the summary lists what failed and what was skipped and why.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

usage() {
  sed -n '2,/^set -euo/p' "${BASH_SOURCE[0]}" | sed -e '$d' -e 's/^# \{0,1\}//'
}

mode=full
selected=()
rust_only=0
list_only=0
while (( $# > 0 )); do
  case "$1" in
    --fast) mode=fast ;;
    --separate) mode=separate ;;
    --workspace)
      (( $# > 1 )) || { echo "check-all: --workspace needs a manifest path" >&2; exit 2; }
      selected+=("$2")
      shift
      ;;
    --rust-only) rust_only=1 ;;
    --list-workspaces) list_only=1 ;;
    --list-separate-lint) list_only=2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "check-all: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

# Every Cargo workspace of the tree (third_party/ submodules excluded), and
# how clippy and doc run on it. test-check-all-workspaces.sh compares this
# list with the manifests it finds.
#   root         the rust job of ci.yml
#   escrow-*     scripts/verify-lez-escrow.sh (program, guest, methods,
#                deployer)
#   sidecar      scripts/verify-lez-sidecar.sh
#   xmr-release-service
#                scripts/verify-lez-xmr-release-service.sh; Linux only
#   genesis-identity
#                the devnet's identity tool (deploy/builder), on the escrow
#                toolchain; the lez-escrow job of ci.yml tests it
#   fmt-only     no CI job or verifier lints it; fmt only
readonly workspaces=(
  "Cargo.toml|root"
  "fuzz/Cargo.toml|fmt-only"
  "lez/escrow/program/Cargo.toml|escrow-program"
  "lez/escrow/methods/guest/Cargo.toml|escrow-guest"
  "lez/escrow/methods/Cargo.toml|escrow-methods"
  "lez/escrow/deployer/Cargo.toml|escrow-deployer"
  "lez/sidecar/Cargo.toml|sidecar"
  "lez/xmr-release-service/Cargo.toml|xmr-release-service"
  "deploy/builder/genesis-identity/Cargo.toml|genesis-identity"
)
# The Rust toolchain of the escrow crates, as scripts/verify-lez-escrow.sh
# names it.
readonly escrow_rust_version="1.98.1"
# The sidecar's Rust toolchain: the channel of its rust-toolchain.toml, which
# scripts/verify-lez-sidecar.sh reads too.
sidecar_rust_version="$(sed -n 's/^channel = "\(.*\)"$/\1/p' lez/sidecar/rust-toolchain.toml 2>/dev/null || true)"
readonly sidecar_rust_version

# Crates the rust job of ci.yml leaves out of its root clippy, test and doc
# runs: none since the Monero crates (M4) run there.
readonly root_excludes=(
)

if (( list_only )); then
  for entry in "${workspaces[@]}"; do
    case "${entry#*|}" in
      root|fmt-only) (( list_only == 1 )) || continue ;;
    esac
    printf '%s\n' "${entry%%|*}"
  done
  exit 0
fi

command -v cargo >/dev/null || { echo "check-all: cargo is required" >&2; exit 1; }

repository_root="$(pwd -P)"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$( (getconf _NPROCESSORS_ONLN || sysctl -n hw.ncpu) 2>/dev/null || echo 2)}"
# The root workspace uses Cargo's own target directory; the separate
# workspaces share one, so their common LEZ and Risc0 graphs build once.
nested_target="${CHECK_ALL_TARGET_DIR:-${CARGO_TARGET_DIR:-${repository_root}/target}/check-all}"

failures=()
skips=()
timings=()
started=$SECONDS

note_skip() {
  skips+=("$1")
  printf 'check-all: skip: %s\n' "$1"
}

# run <label> <command...>: runs one check, records its time and result,
# and goes on after a failure.
run() {
  local label="$1"
  shift
  local step_started=$SECONDS
  printf '\ncheck-all: >> %s\n' "$label"
  if "$@"; then
    timings+=("$(printf '%4ss  ok    %s' "$((SECONDS - step_started))" "$label")")
  else
    timings+=("$(printf '%4ss  FAIL  %s' "$((SECONDS - step_started))" "$label")")
    failures+=("$label")
  fi
}

in_nested_target() {
  CARGO_TARGET_DIR="$nested_target" "$@"
}

skip_guest_build() {
  RISC0_SKIP_BUILD=1 CARGO_TARGET_DIR="$nested_target" "$@"
}

# The cfg risc0-build passes to every guest build.
guest_target() {
  RUSTFLAGS='--cfg getrandom_backend="custom"' CARGO_TARGET_DIR="${nested_target}/guest" "$@"
}

rustdoc_strict() {
  RUSTDOCFLAGS="-D warnings" "$@"
}

# bash -n reads only its first file argument; check each one.
bash_syntax() {
  local file status=0
  for file in "$@"; do
    bash -n "$file" || status=1
  done
  return "$status"
}

# --- repository linters (the quality job of ci.yml runs the pinned tools) ---

non_rust_checks() {
  # shellcheck source=scripts/ci-release-scope.sh
  source ./scripts/ci-release-scope.sh
  local quality_job="the 'shell, workflow, Dockerfile, and Compose quality' job of ci.yml"
  local shell_files=() dockerfiles=() workflow_files=() path

  while IFS= read -r -d '' path; do
    if is_release_scope_path "$path"; then
      shell_files+=("$path")
    fi
  done < <(git ls-files --cached --others --exclude-standard -z -- '*.sh')
  while IFS= read -r -d '' path; do
    case "${path##*/}" in
      Dockerfile|Dockerfile.*)
        if is_release_scope_path "$path"; then
          dockerfiles+=("$path")
        fi
        ;;
    esac
  done < <(git ls-files --cached --others --exclude-standard -z)
  while IFS= read -r -d '' path; do
    workflow_files+=("$path")
  done < <(git ls-files --cached --others --exclude-standard -z -- \
    '.github/workflows/*.yml' '.github/workflows/*.yaml')

  run "shell syntax (bash -n, ${#shell_files[@]} files)" bash_syntax "${shell_files[@]}"
  if command -v shellcheck >/dev/null; then
    run "shellcheck $(shellcheck --version | sed -n 's/^version: //p') (CI pins 0.11.0)" \
      shellcheck --severity=warning "${shell_files[@]}"
  else
    note_skip "shellcheck is not installed; ${quality_job} runs it"
  fi
  if command -v actionlint >/dev/null; then
    local actionlint_args=()
    if command -v shellcheck >/dev/null; then
      actionlint_args=(-shellcheck "$(command -v shellcheck)")
    fi
    run "actionlint $(actionlint -version | head -n 1) (CI pins 1.7.12)" \
      actionlint "${actionlint_args[@]+"${actionlint_args[@]}"}" "${workflow_files[@]}"
  else
    note_skip "actionlint is not installed; ${quality_job} runs it"
  fi
  if command -v hadolint >/dev/null; then
    run "hadolint (CI pins 2.14.0)" hadolint --failure-threshold warning "${dockerfiles[@]}"
  else
    note_skip "hadolint is not installed; ${quality_job} runs it"
  fi
  note_skip "docker compose config needs the CI environment; ${quality_job} runs it (scripts/run-ci-quality-gates.sh)"
  run "GitHub Action pins" ./scripts/check-github-action-pins.sh
  if command -v rg >/dev/null && command -v python3 >/dev/null; then
    run "Monero Stagenet guide contract" ./scripts/test-monero-stagenet-guide-contract.sh
  else
    note_skip "the Monero Stagenet guide contract needs rg and python3; ${quality_job} runs it"
  fi
  if command -v rg >/dev/null && command -v jq >/dev/null; then
    run "CI hardening policy" ./scripts/test-ci-hardening-policy.sh
  else
    note_skip "the CI hardening policy test needs rg and jq; ${quality_job} runs it"
  fi
}

# --- Rust ---

fmt_workspace() {
  local manifest="$1"
  if [[ "$manifest" == Cargo.toml ]]; then
    cargo fmt --all --check
  elif [[ "$manifest" == lez/escrow/* || "$manifest" == deploy/builder/genesis-identity/* ]]; then
    cargo "+${escrow_rust_version}" fmt --manifest-path "$manifest" -- --check
  elif [[ "$manifest" == lez/sidecar/Cargo.toml ]]; then
    cargo "+${sidecar_rust_version}" fmt --manifest-path "$manifest" --all -- --check
  else
    cargo fmt --manifest-path "$manifest" --all -- --check
  fi
}

lint_workspace() {
  local manifest="$1"
  local kind="$2"
  case "$kind" in
    root)
      run "clippy ${manifest}" cargo clippy --locked --workspace --all-targets \
        ${root_exclude_args[@]+"${root_exclude_args[@]}"} -- -D warnings
      run "clippy ${manifest} (Node pair features)" cargo clippy --locked \
        -p lez-maker-node -p lez-taker-node --all-features --all-targets -- -D warnings
      run "doc ${manifest}" rustdoc_strict cargo doc --locked --workspace --no-deps \
        ${root_exclude_args[@]+"${root_exclude_args[@]}"}
      ;;
    escrow-program)
      run "clippy ${manifest}" in_nested_target cargo "+${escrow_rust_version}" clippy --locked \
        --manifest-path "$manifest" --all-targets -- -D warnings
      run "doc ${manifest}" rustdoc_strict in_nested_target cargo "+${escrow_rust_version}" doc --locked \
        --manifest-path "$manifest" --no-deps
      ;;
    escrow-guest)
      # The guest is linted for its own target with the RISC Zero Rust
      # toolchain, which rzup links into rustup as `risc0`.
      if cargo +risc0 --version >/dev/null 2>&1; then
        run "clippy ${manifest} (riscv32im-risc0-zkvm-elf)" guest_target cargo +risc0 clippy --locked \
          --manifest-path "$manifest" --bins --target riscv32im-risc0-zkvm-elf -- -D warnings
      else
        note_skip "clippy of ${manifest}: it is linted for the zkVM target with the RISC Zero Rust toolchain (rzup install rust); the lez-escrow job of ci.yml runs it (scripts/verify-lez-escrow.sh)"
      fi
      run "doc ${manifest}" rustdoc_strict in_nested_target cargo "+${escrow_rust_version}" doc --locked \
        --manifest-path "$manifest" --no-deps --bins
      ;;
    escrow-methods|escrow-deployer)
      run "clippy ${manifest} (RISC0_SKIP_BUILD=1)" skip_guest_build cargo "+${escrow_rust_version}" clippy --locked \
        --manifest-path "$manifest" --all-targets -- -D warnings
      run "doc ${manifest} (RISC0_SKIP_BUILD=1)" rustdoc_strict skip_guest_build cargo "+${escrow_rust_version}" doc \
        --locked --manifest-path "$manifest" --no-deps
      ;;
    sidecar)
      run "clippy ${manifest}" in_nested_target cargo "+${sidecar_rust_version}" clippy \
        --manifest-path "$manifest" --locked --all-targets --all-features -- -D warnings
      run "doc ${manifest}" in_nested_target cargo "+${sidecar_rust_version}" rustdoc \
        --manifest-path "$manifest" --locked --all-features --lib -- -D warnings
      ;;
    xmr-release-service)
      if [[ "$(uname -s)" != Linux ]]; then
        note_skip "clippy and doc of ${manifest}: the M4 XMR release service requires Linux file-safety semantics; the lez-xmr-release-service job of ci.yml runs them (scripts/verify-lez-xmr-release-service.sh)"
        return
      fi
      run "clippy ${manifest}" in_nested_target cargo +1.98.1 clippy \
        --manifest-path "$manifest" --locked --all-targets --all-features -- -D warnings
      run "doc ${manifest}" in_nested_target cargo +1.98.1 rustdoc \
        --manifest-path "$manifest" --locked --all-features --lib -- -D warnings
      ;;
    genesis-identity)
      run "clippy ${manifest}" in_nested_target cargo "+${escrow_rust_version}" clippy --locked \
        --manifest-path "$manifest" --all-targets -- -D warnings
      run "doc ${manifest}" rustdoc_strict in_nested_target cargo "+${escrow_rust_version}" doc --locked \
        --manifest-path "$manifest" --no-deps
      ;;
    fmt-only)
      note_skip "clippy and doc of ${manifest}: no CI job or verifier lints it"
      ;;
    *)
      echo "check-all: unknown lint kind ${kind} for ${manifest}" >&2
      exit 1
      ;;
  esac
}

is_selected() {
  local candidate
  for candidate in "${selected[@]}"; do
    [[ "$candidate" == "$1" ]] && return 0
  done
  return 1
}

for manifest in "${selected[@]+"${selected[@]}"}"; do
  found_manifest=0
  for entry in "${workspaces[@]}"; do
    [[ "${entry%%|*}" == "$manifest" ]] && found_manifest=1
  done
  (( found_manifest )) || { echo "check-all: --workspace ${manifest} is not in the workspace list" >&2; exit 2; }
done
if (( ${#selected[@]} > 0 )); then
  note_skip "clippy and doc of the workspaces not named with --workspace"
fi

root_exclude_args=()
for crate in ${root_excludes[@]+"${root_excludes[@]}"}; do
  root_exclude_args+=(--exclude "$crate")
done

echo "check-all: ${mode} mode, $(cargo --version), CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}"
run "workspace list matches the tree" ./scripts/test-check-all-workspaces.sh

if (( rust_only )); then
  note_skip "shell, workflow and Dockerfile linters (--rust-only)"
else
  non_rust_checks
fi

for entry in "${workspaces[@]}"; do
  run "fmt ${entry%%|*}" fmt_workspace "${entry%%|*}"
done

for entry in "${workspaces[@]}"; do
  manifest="${entry%%|*}"
  kind="${entry#*|}"
  if [[ "$mode" == fast && "$kind" != root ]] || [[ "$mode" == separate && "$kind" == root ]]; then
    continue
  fi
  if (( ${#selected[@]} > 0 )) && ! is_selected "$manifest"; then
    continue
  fi
  lint_workspace "$manifest" "$kind"
done
if [[ "$mode" == fast ]]; then
  note_skip "clippy and doc of the separate workspaces (--fast; run without it before a push that touches lez/, compat/ or fuzz/)"
elif [[ "$mode" == separate ]]; then
  note_skip "clippy and doc of the root workspace (--separate)"
fi

printf '\ncheck-all: summary (%s mode, %ss)\n' "$mode" "$((SECONDS - started))"
printf '%s\n' "${timings[@]}"
if (( ${#skips[@]} > 0 )); then
  printf '\ncheck-all: skipped\n'
  printf '  - %s\n' "${skips[@]}"
fi
if (( ${#failures[@]} > 0 )); then
  printf '\ncheck-all: FAILED\n' >&2
  printf '  - %s\n' "${failures[@]}" >&2
  exit 1
fi
printf '\ncheck-all: passed\n'
