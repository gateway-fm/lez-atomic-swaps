#!/usr/bin/env bash
# Keeps scripts/check-all.sh equal to the tree and to CI (issue #171):
#   - its workspace list is exactly the Cargo workspaces of the tree, found
#     from every tracked Cargo.toml (third_party/ submodules excluded);
#   - its root excludes are the ones the rust job of ci.yml uses;
#   - the clippy and doc commands it copies are still the ones ci.yml and the
#     verifier scripts run. When one of them changes, change check-all.sh too.
# The needles below are literal script text; they must not expand.
# shellcheck disable=SC2016
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

readonly check_all="scripts/check-all.sh"
readonly ci_workflow=".github/workflows/ci.yml"
readonly escrow_verifier="scripts/verify-lez-escrow.sh"
readonly sidecar_verifier="scripts/verify-lez-sidecar.sh"
readonly release_service_verifier="scripts/verify-lez-xmr-release-service.sh"

fail() {
  echo "check-all workspace policy: $*" >&2
  exit 1
}

require_fixed() {
  local needle="$1"
  local path="$2"
  grep -Fq -- "$needle" "$path" || fail "$path no longer contains: $needle (update ${check_all} with it)"
}

command -v cargo >/dev/null || fail "cargo is required"

listed="$("$check_all" --list-workspaces | LC_ALL=C sort)"

found="$(
  git ls-files --cached --others --exclude-standard -z -- 'Cargo.toml' '*/Cargo.toml' \
    | while IFS= read -r -d '' manifest; do
        [[ "$manifest" == third_party/* ]] && continue
        root="$(cargo locate-project --workspace --message-format plain \
          --manifest-path "$manifest")" || {
          echo "cargo cannot place ${manifest} in a workspace" >&2
          exit 1
        }
        printf '%s\n' "${root#"$(pwd -P)/"}"
      done | LC_ALL=C sort -u
)"
[[ -n "$found" ]] || fail "no Cargo workspace found"

if [[ "$listed" != "$found" ]]; then
  echo "check-all workspace policy: ${check_all} and the tree disagree" >&2
  diff <(printf '%s\n' "$listed") <(printf '%s\n' "$found") \
    | sed -n 's/^< /  listed, not in the tree: /p; s/^> /  in the tree, not listed: /p' >&2
  exit 1
fi

listed_excludes="$(
  awk '/^readonly root_excludes=\(/ { on = 1; next } on && /^\)/ { exit } on { print $1 }' \
    "$check_all" | LC_ALL=C sort
)"
grep -q '^readonly root_excludes=(' "$check_all" || fail "${check_all} has no root_excludes list"
for step in 'cargo clippy --locked --workspace --all-targets' \
  'cargo test --locked --workspace --all-targets' \
  'cargo doc --locked --workspace --no-deps'; do
  step_excludes="$(
    awk -v step="$step" '
      index($0, step) { on = 1; next }
      on && /^ *--exclude / { print $2; next }
      on { exit }
    ' "$ci_workflow" | LC_ALL=C sort
  )"
  [[ "$step_excludes" == "$listed_excludes" ]] \
    || fail "the '${step}' step of ${ci_workflow} excludes other crates than ${check_all}"
done

# Every separate workspace that check-all.sh lints is in exactly one shard of
# the lint-separate job of ci.yml.
sharded="$(
  awk '
    /^  lint-separate:/ { on = 1; next }
    on && /^  [A-Za-z0-9_-]+:$/ { exit }
    on && /^ +manifests:/ { block = 1; sub(/^ +manifests: *(>-)?/, ""); if ($0 != "") print; next }
    on && block && /^ +[^ ]+\/Cargo\.toml$/ { sub(/^ +/, ""); print; next }
    { block = 0 }
  ' "$ci_workflow" | LC_ALL=C sort
)"
lintable="$("$check_all" --list-separate-lint | LC_ALL=C sort)"
if [[ "$sharded" != "$lintable" ]]; then
  echo "check-all workspace policy: the lint-separate shards of ${ci_workflow} differ from what ${check_all} lints" >&2
  diff <(printf '%s\n' "$lintable") <(printf '%s\n' "$sharded") \
    | sed -n 's/^< /  in no shard: /p; s/^> /  in a shard twice or not linted: /p' >&2
  exit 1
fi

# Root workspace: the rust job of ci.yml.
require_fixed 'cargo fmt --all --check' "$ci_workflow"
require_fixed '-- -D warnings' "$ci_workflow"
require_fixed 'cargo clippy --locked -p lez-maker-node -p lez-taker-node --all-features --all-targets -- -D warnings' "$ci_workflow"
require_fixed 'RUSTDOCFLAGS: -D warnings' "$ci_workflow"

# LEZ escrow workspaces. The verifier calls cargo as "${escrow_cargo[@]}",
# check-all.sh as cargo "+${escrow_rust_version}": the same toolchain.
require_fixed 'escrow_rust_version="1.98.1"' "$escrow_verifier"
require_fixed 'escrow_cargo=(cargo "+${escrow_rust_version}")' "$escrow_verifier"
require_fixed 'readonly escrow_rust_version="1.98.1"' "$check_all"
require_fixed '"${escrow_cargo[@]}" fmt --manifest-path "$program_manifest" -- --check' "$escrow_verifier"
require_fixed '"${escrow_cargo[@]}" clippy --locked --manifest-path "$program_manifest" --all-targets -- -D warnings' "$escrow_verifier"
require_fixed 'RUSTDOCFLAGS="-D warnings" "${escrow_cargo[@]}" doc --locked --manifest-path "$program_manifest" --no-deps' "$escrow_verifier"
require_fixed 'guest_cargo clippy --locked --manifest-path "$guest_manifest" --bins --target riscv32im-risc0-zkvm-elf -- -D warnings' "$escrow_verifier"
require_fixed "RUSTFLAGS='--cfg getrandom_backend=\"custom\"'" "$escrow_verifier"
require_fixed "RUSTFLAGS='--cfg getrandom_backend=\"custom\"'" "$check_all"
require_fixed '"${escrow_cargo[@]}" doc --locked --manifest-path "$guest_manifest" --no-deps --bins' "$escrow_verifier"
require_fixed '"${escrow_cargo[@]}" clippy --locked --manifest-path "$methods_manifest" --all-targets -- -D warnings' "$escrow_verifier"
require_fixed '"${escrow_cargo[@]}" doc --locked --manifest-path "$methods_manifest" --no-deps' "$escrow_verifier"
require_fixed '"${escrow_cargo[@]}" clippy --locked --manifest-path "$deployer_manifest" --all-targets -- -D warnings' "$escrow_verifier"
require_fixed '"${escrow_cargo[@]}" doc --locked --manifest-path "$deployer_manifest" --no-deps' "$escrow_verifier"
require_fixed 'program_manifest="lez/escrow/program/Cargo.toml"' "$escrow_verifier"
require_fixed 'methods_manifest="lez/escrow/methods/Cargo.toml"' "$escrow_verifier"
require_fixed 'guest_manifest="lez/escrow/methods/guest/Cargo.toml"' "$escrow_verifier"
require_fixed 'deployer_manifest="lez/escrow/deployer/Cargo.toml"' "$escrow_verifier"

# The devnet's genesis identity tool: linted by check-all.sh on the escrow
# toolchain, tested by the lez-escrow job.
require_fixed 'run: cargo test --locked --manifest-path deploy/builder/genesis-identity/Cargo.toml' "$ci_workflow"
require_fixed '"deploy/builder/genesis-identity/Cargo.toml|genesis-identity"' "$check_all"

# LEZ sidecar.
sidecar_flags="$(tr -s ' \\\n' ' ' <"$sidecar_verifier")"
for needle in \
  '"${sidecar_cargo[@]}" clippy --manifest-path "${manifest}" --locked --offline --all-targets --all-features -- -D warnings' \
  '"${sidecar_cargo[@]}" rustdoc --manifest-path "${manifest}" --locked --offline --all-features --lib -- -D warnings' \
  'readonly sidecar_cargo=(cargo "+${sidecar_rust_version}")' \
  'readonly toolchain_file="${crate_dir}/rust-toolchain.toml"' \
  'readonly crate_dir="${repository_root}/lez/sidecar"'; do
  grep -Fq -- "$needle" <<<"$sidecar_flags" \
    || fail "${sidecar_verifier} no longer runs: ${needle} (update ${check_all} with it)"
done
# Both take the sidecar's toolchain from its rust-toolchain.toml.
require_fixed "sed -n 's/^channel = \"\\(.*\\)\"\$/\\1/p' lez/sidecar/rust-toolchain.toml" "$check_all"
require_fixed 'cargo "+${sidecar_rust_version}" clippy' "$check_all"
require_fixed 'cargo "+${sidecar_rust_version}" rustdoc' "$check_all"

# M4 XMR release service.
release_service_flags="$(tr -s ' \\\n' ' ' <"$release_service_verifier")"
for needle in \
  'cargo +1.98.1 clippy --manifest-path "${manifest}" --locked --all-targets --all-features -- -D warnings' \
  'cargo +1.98.1 rustdoc --manifest-path "${manifest}" --locked --all-features --lib -- -D warnings' \
  'readonly crate_dir="${repository_root}/lez/xmr-release-service"'; do
  grep -Fq -- "$needle" <<<"$release_service_flags" \
    || fail "${release_service_verifier} no longer runs: ${needle} (update ${check_all} with it)"
done
require_fixed 'run: ./scripts/verify-lez-xmr-release-service.sh' "$ci_workflow"

echo "check-all covers the $(wc -l <<<"$found" | tr -d ' ') Cargo workspaces of the tree with the flags CI and the verifiers use"
