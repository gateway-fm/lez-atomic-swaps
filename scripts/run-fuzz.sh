#!/usr/bin/env bash
# Runs one fuzz target under cargo-fuzz for a fixed wall time. The pinned nightly and
# cargo-fuzz only ever execute inside the container; the repository is mounted read-only and copied
# into the work directory (cargo-fuzz writes into its fuzz dir), which also holds the toolchain,
# target dir, working corpus, log and any crash artifacts.
# deploy/runtime is left out of the copy: it is a devnet stack's state, no fuzz target reads it,
# and a running stack rewrites it while tar reads it.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

readonly image="rust:1.96.0-bookworm"
# nightly-2026-07-01 added a built-in `unroll` attribute that makes pasta_curves 0.6.1 (in the
# Zcash SDK's graph, which node-common and swap-store pull in) fail to compile.
readonly nightly="nightly-2026-06-01"
# On a nightly compiler curve25519-dalek 4.1.3 builds its AVX-512 backend and picks it at run time
# on a CPU with avx512ifma and avx512vl, where Edwards and Ristretto scalar multiplication can be
# wrong (RUSTSEC-2026-0620). The container forces the serial backend, the advisory's workaround;
# cargo-fuzz appends RUSTFLAGS to its own flags.
readonly cargo_fuzz_version="0.13.2"
readonly target="${1:-}"
readonly seconds="${2:-}"
jobs="${FUZZ_JOBS:-6}"

# libFuzzer's per-input timeout in seconds. coordinator_store opens a SqliteSwapStore (the whole
# schema migration) up to ten times per input, which takes over a second on a loaded host.
timeout=2
case "$target" in
  coordinator) max_len=512 ;;             # one profile byte and the 511 actions the harness reads
  coordinator_store)                      # two profile bytes and the 32 two-byte operations read
    max_len=66
    timeout=10
    ;;
  offer_announcement) max_len=32769 ;;    # one byte over the announcement bound
  chat_frame) max_len=16384 ;;            # frames may reach 1 MiB; mutation stays far below it
  zec_agreement_wire) max_len=16385 ;;    # one byte over the agreement record bound
  xmr_reserve_wire)                       # the ~300 KiB reserve-response seed with room to grow
    max_len=393216
    # the checked-in stage-a seeds verify a whole Stage A (both DLEQ proofs): about four seconds
    # an execution in the instrumented build on a loaded host, over the default timeout
    timeout=20
    ;;
  *) max_len=0 ;;
esac
(( max_len > 0 )) && [[ "$seconds" =~ ^[1-9][0-9]{0,5}$ ]] || {
  echo "usage: $0 coordinator|coordinator_store|offer_announcement|chat_frame|zec_agreement_wire|xmr_reserve_wire <seconds> [work-dir]" >&2
  echo "       (FUZZ_JOBS, default 6, sets the parallel jobs; CARGO_BUILD_JOBS, when set, bounds the build)" >&2
  exit 2
}
[[ "$jobs" =~ ^[1-9][0-9]?$ ]] || {
  echo "FUZZ_JOBS must be an integer from 1 through 99" >&2
  exit 2
}
command -v docker >/dev/null || {
  echo "Docker is required for the fuzz run" >&2
  exit 1
}

work_dir="${3:-$(mktemp -d "${TMPDIR:-/tmp}/lez-$target-fuzz.XXXXXX")}"
mkdir -p "$work_dir/corpus" "$work_dir/artifacts"
work_dir="$(cd "$work_dir" && pwd -P)"
cp -a "fuzz/corpus/$target/." "$work_dir/corpus/"

echo "$target fuzz: ${seconds}s, ${jobs} jobs, work dir $work_dir" >&2
docker run --rm \
  --name "lez-$target-fuzz-$$" \
  --user "$(id -u):$(id -g)" \
  --env HOME=/work \
  --env RUSTUP_HOME=/work/rustup \
  --env CARGO_TARGET_DIR=/work/target \
  --env CARGO_BUILD_JOBS \
  --env RUSTFLAGS='--cfg curve25519_dalek_backend="serial"' \
  --env PATH=/work/cargo/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin \
  --volume "$(pwd -P):/workspace:ro" \
  --volume "$work_dir:/work" \
  --workdir /work \
  "$image" \
  bash -euo pipefail -c '
    rm -rf /work/src && mkdir /work/src
    tar -C /workspace --exclude=./.git --exclude=./target --exclude=./deploy/runtime -cf - . | tar -C /work/src -xf -
    cd /work/src
    rustup toolchain install --no-self-update --profile minimal "$1"
    export CARGO_HOME=/work/cargo
    PATH="/work/rustup/toolchains/$1-$(uname -m)-unknown-linux-gnu/bin:$PATH"
    cargo install cargo-fuzz --version "$2" --locked
    rustc --version --verbose
    cargo fuzz --version
    status=0
    cargo fuzz run --fuzz-dir fuzz --target-dir /work/target "$6" /work/corpus -- \
      "-fork=$3" "-max_total_time=$4" "-max_len=$5" "-timeout=$7" -print_final_stats=1 \
      -artifact_prefix=/work/artifacts/ 2>&1 | tee /work/fuzz.log || status=$?
    if (( status != 0 )); then
      echo "$6 fuzz failed with status $status; artifacts in /work/artifacts" >&2
      exit "$status"
    fi
    rm -rf /work/corpus-min
    cp -a /work/corpus /work/corpus-min
    cargo fuzz cmin --fuzz-dir fuzz --target-dir /work/target "$6" /work/corpus-min \
      -- "-max_len=$5" 2>&1 | tee /work/cmin.log
  ' bash "$nightly" "$cargo_fuzz_version" "$jobs" "$seconds" "$max_len" "$target" "$timeout"
