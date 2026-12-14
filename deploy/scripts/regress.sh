#!/usr/bin/env bash
# regress.sh — run the devnet regression, or a tier of it, and survive the LEZ
# devnet's finality freezes (README, "a frozen devnet") without a person watching.
#
#   scripts/regress.sh smoke             six happy swaps: both pairs, both directions, Node and desk
#   scripts/regress.sh refunds           every refund scenario
#   scripts/regress.sh full              the whole set (the M2 + M3 matrix, Node and desk)
#   scripts/regress.sh list <tier>       print the tier's tests, one per line
#   scripts/regress.sh run <test>...     the named tests, e.g.  ui:btc:happy:TakerSellsLez
#
# A test is <node|ui>:<btc|zec|xmr>:<scenario>:<direction>. Each one runs on a chain
# that is finalizing (a new one is made when it is not), after reset-swaps.sh.
# While it runs, the finalized height is read every 30 s; when it has stood
# still for LEZ_REGRESS_FLAT_SECONDS (60; it moves every ~2 s) the chain is frozen, the test is
# stopped at once, and it runs again on a new chain, LEZ_REGRESS_TRIES (4) times
# at most. A sequencer that has not answered its tip for as long is a frozen
# chain too, whether finality moves or not. A test that fails while finality
# moves and the sequencer answers has failed: it is not retried.
# A chain whose storage gas price has drifted to LEZ_REGRESS_MAX_STORAGE_PRICE
# (6000, about five days of chain time) is worn: the next test starts on a new
# chain before it can freeze.
#
# Results go to LEZ_REGRESS_OUT (runtime/regress/<UTC stamp>): results.tsv (one
# line per try), logs/ (each try's output; for a try that failed, timed out or
# was not exercised also logs/<try>.nodes/: both Nodes' container, Node and
# Basecamp logs, bounded and redacted, and their health), e2e/ and zec/ (the evidence the
# scenarios export), chain.tsv (the finalized height and the sequencer's tip at
# every finality sample, at most every 30 s, with the test that was running), and
# regress.log, whose start and verdict lines of each try carry both as well.
# Exit status 0 when every test has a passing try.
#
# Needs the stack up on the fast or the refund timing profile
# (LEZ_TIMING_PROFILE=fast scripts/up.sh). The Bitcoin refund scenarios run on
# `refund`, every other Bitcoin test on `fast` (gen-config.sh); before a test
# that wants the other one, up.sh switches the profile (runtime.env, both Nodes
# and the miner recreated, the chain kept). A ZEC test runs on either: its
# windows come from the corridor's agreement. A Monero test runs on `fast`, and
# only on a stack with Monero (LEZ_MONERO=1 in runtime.env); elsewhere it is
# left out with a line that says so.
#
# A test that exits 98 could not produce the situation it tests (node-e2e.py,
# NotExercised: zec-claim-collision's provoked nonce race went the other way).
# Its try is recorded as NOT-EXERCISED and it runs again on the same chain, up
# to LEZ_REGRESS_RACE_TRIES (8) times in all; it passes only when a try passes.
#
# LEZ_REGRESS_RECORD=1 records every desk test (ui-e2e.sh --record) and keeps
# the recordings in the run's videos/ directory.
#
# LEZ_LANES=N (N > 1) runs N tests at a time, one per lane: lane 1 is the stack,
# lanes 2..N each one more Maker/Taker pair with its own Bitcoin Core, miner and
# Zebra on the same LEZ chain (scripts/lane.sh, scripts/lanes.sh, which this
# brings up). Idle lanes take the longest test left (LEZ_REGRESS_DURATIONS, a
# results.tsv of an earlier run, says how long each took). One watcher reads
# the finalized height every LEZ_REGRESS_POLL_SECONDS (5); when the chain is
# frozen every lane's test is void: all are stopped, put back first in line,
# and one new chain serves every lane. A worn chain is replaced, and the timing
# profile switched, once every lane is idle. The zec-balance-refusal tests need
# a chain of their own and run last, both at once on lanes 1 and 2 of one chain
# (one after the other on lane 1 when that cannot be). results.tsv gains the
# lane and the chain each try ran on. Unset or 1: one test at a time, as above.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1
# shellcheck source=host.sh
source scripts/host.sh
host_require_bash51 && host_require_timeout || exit
# A release bundle (release.env beside compose.yaml): every command below runs
# on the images and the escrow program its release.env names (release-env.sh
# exports them), and builds nothing. The stack is already up from start.sh, so
# the images are present: a profile switch or a new chain uses them as they are
# rather than pulling again (LEZ_IMAGES=pull still asks for that).
[[ ! -f release.env || -n "${LEZ_IMAGES:-}" ]] || export LEZ_IMAGES=present
# shellcheck source=release-env.sh
source scripts/release-env.sh
# The stack this directory runs (scripts/lane.sh): its LEZ network's container
# and its indexer on the host. The scripts each test runs take the rest of its
# names from lane.sh themselves.
stack="$(source scripts/lane.sh && echo "$LEZ_STACK_PREFIX $LEZ_STACK_INDEXER_URL $LEZ_SEQUENCER_PORT")" || exit 64
read -r stack_prefix stack_indexer_url stack_sequencer_port <<<"$stack"

directions=(TakerSellsLez TakerSellsForeign)
tier_tests() { # tier_tests <tier>
  local d s
  case "$1" in
    smoke)
      for d in "${directions[@]}"; do echo "node:btc:happy:$d"; echo "node:zec:zec-happy:$d"; done
      echo "ui:btc:happy:TakerSellsLez"; echo "ui:zec:zec-happy:TakerSellsForeign" ;;
    refunds)
      for d in "${directions[@]}"; do
        for s in zec-taker-refund zec-taker-refund-offline zec-maker-refund zec-refund-then-maker-lock; do echo "node:zec:$s:$d"; done
        echo "ui:zec:zec-taker-refund:$d"
        for s in taker-refund taker-refund-offline maker-refund refund-then-maker-lock; do echo "node:btc:$s:$d"; done
        for s in taker-refund maker-refund; do echo "ui:btc:$s:$d"; done
      done
      echo "ui:zec:zec-maker-refund:TakerSellsLez"; echo "ui:zec:zec-maker-refund:TakerSellsForeign"
      echo "ui:zec:zec-stale-window:TakerSellsForeign" ;;
    full)
      tier_tests refunds
      for d in "${directions[@]}"; do
        for s in zec-happy zec-dynamic-happy zec-replay zec-wrong-inputs zec-restart-taker zec-restart-maker zec-kill-taker zec-kill-maker \
          zec-survivor zec-concurrent zec-concurrent-kill-maker zec-corrupt-state zec-regenerated-config zec-tampered-config zec-early-lock zec-offline-after-lock \
          zec-offline-after-second-lock zec-offline-after-claim zec-bitcoin-down zec-early-refund; do
          echo "node:zec:$s:$d"
        done
        for s in zec-happy zec-concurrent zec-restart-taker zec-restart-maker zec-survivor zec-node-offline zec-early-refund; do
          echo "ui:zec:$s:$d"
        done
        for s in happy replay wrong-inputs restart-taker restart-maker kill-taker kill-maker survivor late-claim-confirms \
          late-claim-unmined concurrent concurrent-kill-maker mixed-pair early-lock offline-after-lock offline-after-second-lock offline-after-claim \
          regenerated-config tampered-config zebra-down; do
          echo "node:btc:$s:$d"
        done
        for s in happy restart-taker restart-maker survivor concurrent node-offline; do echo "ui:btc:$s:$d"; done
      done
      echo "node:btc:maker-cli:TakerSellsForeign"; echo "node:btc:maker-price-module:TakerSellsForeign"
      echo "node:btc:taker-cli:TakerSellsForeign"; echo "node:btc:taker-cli-refund:TakerSellsForeign"
      echo "node:zec:zec-taker-cli:TakerSellsLez"
      echo "node:btc:outage-before-take:TakerSellsForeign"; echo "node:zec:zec-outage-before-take:TakerSellsLez"
      echo "node:zec:zec-claim-collision:TakerSellsForeign"
      # selling LEZ only: the Maker's claim on the Taker's LEZ with what it holds (TM-0030)
      echo "node:zec:zec-maker-early-claim:TakerSellsLez"
      # selling LEZ only: the Maker's Zcash funding held unmined while its journal grows past 17 revisions
      echo "node:zec:zec-slow-funding:TakerSellsLez"
      # selling LEZ only: the Maker killed with its LEZ claim held in its sidecar (a devnet built with LEZ_TEST_HOOKS=1)
      echo "node:zec:zec-kill-maker-claim:TakerSellsLez"
      # selling LEZ only: the Maker's follow-up LEZ claim loses its nonce six times to other transactions of
      # its account and lands (issue #176; a devnet built with LEZ_TEST_HOOKS=1)
      echo "node:zec:zec-maker-claim-collision:TakerSellsLez"
      # selling LEZ only: the Maker stopped between the take and its actor's activation, started after
      # the offer expired (a devnet built with LEZ_TEST_HOOKS=1)
      echo "node:zec:zec-activate-after-expiry:TakerSellsLez"
      # the LEZ claim's send refused in its owner's sidecar and sent again by the next drives: the Taker's
      # revealing claim selling Bitcoin, the Maker's follow-up claim selling LEZ (a devnet built with LEZ_TEST_HOOKS=1)
      for d in "${directions[@]}"; do echo "node:btc:claim-send-fails:$d"; done
      # selling ZEC, as issue #130 was found: the Claim pressed at one Zcash confirmation reads queued
      echo "node:zec:zec-claim-at-one-confirmation:TakerSellsForeign"
      echo "ui:zec:zec-concurrent-staggered:TakerSellsLez"
      # the desk take over the Logos Delivery and Chat modules (ui-e2e.sh logos-happy)
      echo "ui:btc:logos-happy:TakerSellsForeign"; echo "ui:zec:logos-happy:TakerSellsLez"; echo "ui:zec:logos-happy:TakerSellsForeign"
      # a Zcash offer from the Maker desk's form, taken from the Taker desk
      echo "ui:zec:zec-desk-offer:TakerSellsLez"; echo "ui:zec:zec-desk-offer:TakerSellsForeign"
      # RFP-003 Milestone 5: the operator CLIs on the refund and claim paths (U3, U4), the pre-take outage in
      # the other direction (R8), the price module's staleness bound (F8), the Zcash refund path's kill points (R4)
      echo "node:btc:maker-cli-refund:TakerSellsForeign"; echo "node:zec:zec-maker-cli-refund:TakerSellsForeign"
      # selling LEZ only: the Maker's own LEZ claim held in its sidecar (a devnet built with LEZ_TEST_HOOKS=1)
      echo "node:zec:zec-maker-cli-claim:TakerSellsLez"
      echo "node:btc:taker-cli:TakerSellsLez"; echo "node:zec:zec-taker-cli-refund:TakerSellsLez"
      echo "node:xmr:xmr-taker-cli:TakerSellsLez"
      echo "node:btc:outage-before-take:TakerSellsLez"; echo "node:zec:zec-outage-before-take:TakerSellsForeign"
      echo "node:btc:maker-price-module-stale:TakerSellsForeign"
      for d in "${directions[@]}"; do echo "node:zec:zec-kill-maker-refund:$d"; echo "node:zec:zec-kill-taker-refund:$d"; done
      # last: each makes its own chain, one no other test can run on
      # a stranger's credit to a funded escrow's custody (TM-0032): the swap still settles, the
      # ending's recipient gets the lot, the credit stays on the escrow account (ADR 0221); refunds
      # refund the Taker's LEZ
      for d in "${directions[@]}"; do echo "node:btc:btc-custody-credit:$d"; echo "node:zec:zec-custody-credit:$d"; done
      echo "node:btc:btc-custody-credit-refund:TakerSellsLez"; echo "node:zec:zec-custody-credit-refund:TakerSellsLez"
      for s in xmr-custody-credit xmr-custody-credit-refund; do echo "node:xmr:$s:TakerSellsLez"; done
      # the Monero swaps through the two Nodes (only where LEZ_MONERO=1)
      for s in xmr-happy xmr-taker-refund xmr-maker-never-funds xmr-punish xmr-concurrent xmr-kill-taker xmr-kill-maker xmr-taker-refund-kill \
        xmr-monerod-down xmr-wallet-restart xmr-outage-before-take xmr-cut-after-lock mixed-three-pair \
        xmr-taker-clock-ahead xmr-punish-replans xmr-maker-claim-without-authorization xmr-maker-early-punish \
        xmr-unfunded-punish xmr-taker-cheats xmr-shared-address-dust \
        xmr-refund-after-punish-time xmr-maker-never-funds-late-refund; do echo "node:xmr:$s:TakerSellsLez"; done
      # Monero offers from the Maker desk's form, taken on the Taker desk: claimed, refunded, two at once,
      # punished (the Taker's Basecamp down through [R, P))
      for s in xmr-happy xmr-taker-refund xmr-concurrent xmr-punish xmr-maker-never-funds; do echo "ui:xmr:$s:TakerSellsLez"; done
      for d in "${directions[@]}"; do echo "node:zec:zec-balance-refusal:$d"; done ;;
    *) echo "unknown tier: $1 (smoke, refunds, full)" >&2; return 64 ;;
  esac
}

# A release bundle runs release images, which carry no devnet test hooks and
# none of the repository's sources. The tests that need
# one of them (node-e2e.py release-unavailable names each, as a pattern of test
# ids, and why) are left out of a bundle's run with a line that says so, as the
# Monero tests are on a stack without Monero (deploy/README.md, "Prebuilt
# images"). A checkout runs every test.
release_unavailable=()
if [[ "${LEZ_RELEASE_BUNDLE:-0}" == 1 ]]; then
  release_unavailable_list="$(python3 scripts/node-e2e.py release-unavailable)" ||
    { echo "node-e2e.py release-unavailable failed" >&2; exit 1; }
  [[ -z "$release_unavailable_list" ]] || mapfile -t release_unavailable <<<"$release_unavailable_list"
  unset release_unavailable_list
fi
leave_out_release_unavailable() { # leave_out_release_unavailable <say>: drops them from tests, telling <say> of each
  (( ${#release_unavailable[@]} > 0 )) || return 0
  local t entry pattern reason kept=()
  for t in "${tests[@]}"; do
    reason=""
    for entry in "${release_unavailable[@]}"; do
      pattern="${entry%%$'\t'*}"
      # shellcheck disable=SC2053  # the pattern is a glob on purpose
      if [[ "$t" == $pattern ]]; then reason="${entry#*$'\t'}"; break; fi
    done
    if [[ -n "$reason" ]]; then "$1" "=== $t: not run on release images ($reason)"; else kept+=("$t"); fi
  done
  tests=(${kept[@]+"${kept[@]}"})
}
say_on_stderr() { echo "$*" >&2; }

mode="${1:-}"; shift || true
case "$mode" in
  smoke|refunds|full) mapfile -t tests < <(tier_tests "$mode") ;;
  list)
    tier_tests "${1:-full}" >/dev/null || exit
    mapfile -t tests < <(tier_tests "${1:-full}")
    leave_out_release_unavailable say_on_stderr
    printf '%s\n' ${tests[@]+"${tests[@]}"}
    exit ;;
  run) tests=("$@"); [[ ${#tests[@]} -gt 0 ]] || { echo "run needs at least one test" >&2; exit 64; } ;;
  *) sed -n 2,42p "${BASH_SOURCE[0]}"; exit 64 ;;
esac

out="${LEZ_REGRESS_OUT:-runtime/regress/$(date -u +%Y%m%dT%H%M%SZ)}"
mkdir -p "$out/logs" "$out/e2e" "$out/zec"
flat_limit="${LEZ_REGRESS_FLAT_SECONDS:-60}"
tries="${LEZ_REGRESS_TRIES:-4}"
# a test that could not produce its situation (exit 98) may need more goes than a frozen chain
race_tries="${LEZ_REGRESS_RACE_TRIES:-8}"
lane_count="${LEZ_LANES:-1}"
[[ "$lane_count" =~ ^[1-9]$ ]] || { echo "LEZ_LANES must be 1 to 9" >&2; exit 64; }
poll="${LEZ_REGRESS_POLL_SECONDS:-5}"
log() { echo "[$(date -u +%H:%M:%S)] $*" | tee -a "$out/regress.log"; }
finalized() {
  curl -s --max-time 10 -H 'content-type: application/json' \
    --data '{"jsonrpc":"2.0","id":1,"method":"getLastFinalizedBlockId","params":[]}' \
    "$stack_indexer_url" 2>/dev/null | sed -n 's/.*"result":\([0-9][0-9]*\).*/\1/p'
}
# the sequencer's tip: what finality trails, so a frozen chain (tip moving,
# finality flat) reads apart from a stopped one (both flat) in the log
tip() {
  curl -s --max-time 10 -H 'content-type: application/json' \
    --data '{"jsonrpc":"2.0","id":1,"method":"getLastBlockId","params":[]}' \
    "http://127.0.0.1:$stack_sequencer_port/" 2>/dev/null | sed -n 's/.*"result":\([0-9][0-9]*\).*/\1/p'
}
# sequencer_answers: the sequencer answers its tip within 10 s. A devnet whose
# sequencer RPC hangs while it still produces blocks (seen after ~8 h: 1569
# Bedrock inscriptions pending, every state read waiting) can keep finality
# moving; no test can run on it, so it counts as frozen (README, "a frozen
# devnet").
sequencer_answers() { [[ -n "$(tip)" ]]; }
chain_state() { # chain_state: "LEZ finalized N, tip M" for the log
  local f t; f="$(finalized)"; t="$(tip)"
  echo "LEZ finalized ${f:-?}, tip ${t:-?}"
}
chain_sample() { # chain_sample <what was running> [finalized]: one row of chain.tsv
  local f="${2:-$(finalized)}"
  printf '%s\t%s\t%s\t%s\n' "$(date -u +%FT%TZ)" "$1" "${f:-?}" "$(tip)" >>"$out/chain.tsv"
}
load_env() { set -a; source runtime/runtime.env; set +a; }
# moving <seconds>: true as soon as the finalized height advances within that time
# (read every 2 s: a healthy chain finalizes a block every second or two)
moving() {
  local first now deadline=$(( $(date +%s) + $1 ))
  first="$(finalized)"
  while (( $(date +%s) < deadline )); do
    sleep 2; now="$(finalized)"
    [[ -n "$now" && -n "$first" && "$now" -gt "$first" ]] && return 0
    [[ -n "$first" ]] || first="$now"
  done
  return 1
}
# Bedrock's storage gas price drifts up at every epoch turn. The sequencer funds
# each inscription with a 200 % priority share over the price it builds on
# (gen-config.sh, priority_fee_percent), which covers one step at any price, so
# this bound no longer guards against a freeze; it still starts a new chain once
# the price reaches LEZ_REGRESS_MAX_STORAGE_PRICE, which keeps a regression's
# chains alike.
max_storage_price="${LEZ_REGRESS_MAX_STORAGE_PRICE:-6000}"
storage_price() {
  docker exec "$stack_prefix-network" bash -c 'exec 3<>/dev/tcp/127.0.0.1/18080 || exit 1
    printf "GET /mantle/gas-prices HTTP/1.1\r\nHost: bedrock\r\nConnection: close\r\n\r\n" >&3
    timeout 5 cat <&3' 2>/dev/null | sed -n 's/.*"storage_gas_price":\([0-9][0-9]*\).*/\1/p'
}
chains=0; deferred_chain=0
fresh_chain() { # fresh_chain [ENV=VALUE...]: up.sh --fresh-lez checks the new chain finalizes itself
  chains=$((chains + 1))
  log "    new LEZ chain ($chains) $*"
  env "$@" SKIP_UI_VERIFY=1 LEZ_NO_BANNER=1 bash scripts/up.sh --fresh-lez >"$out/logs/chain-$chains.log" 2>&1 </dev/null ||
    { log "    up.sh --fresh-lez failed (logs/chain-$chains.log): $(grep -m1 -E 'does not finalize|bootstrap failed|never became healthy' "$out/logs/chain-$chains.log")"; return 1; }
  load_env
  fresh=1
}
# watched <test> <log> <command...>: the command in its own process group;
# stopped with status 99 once the finalized height has stood still for
# $flat_limit seconds. Each 30 s sample is a row of chain.tsv.
watched() {
  local test="$1" logfile="$2"; shift 2
  host_setsid "$@" >"$logfile" 2>&1 </dev/null &
  local pid=$! last flat_since now answered
  last="$(finalized)"; flat_since="$(date +%s)"; answered="$flat_since"
  while kill -0 "$pid" 2>/dev/null; do
    # a second's granularity: the next test starts as soon as this one ends
    for _ in $(seq 30); do sleep 1; kill -0 "$pid" 2>/dev/null || break 2; done
    now="$(finalized)"
    chain_sample "$test" "$now"
    if [[ -n "$now" && "$now" != "$last" ]]; then last="$now"; flat_since="$(date +%s)"; fi
    if sequencer_answers; then answered="$(date +%s)"; fi
    if (( $(date +%s) - answered >= flat_limit )); then
      log "    the sequencer has not answered for ${flat_limit} s (finality ${last:-nothing}): the chain is frozen, stopping the test"
      kill -TERM -- "-$pid" 2>/dev/null; sleep 20; kill -KILL -- "-$pid" 2>/dev/null
      wait "$pid" 2>/dev/null
      return 99
    fi
    if (( $(date +%s) - flat_since >= flat_limit )); then
      log "    finality has stood at ${last:-nothing} for ${flat_limit} s (sequencer tip $(tip || true)): the chain is frozen, stopping the test"
      kill -TERM -- "-$pid" 2>/dev/null; sleep 20; kill -KILL -- "-$pid" 2>/dev/null
      wait "$pid" 2>/dev/null
      return 99
    fi
  done
  wait "$pid"
}
profile_of() { # profile_of <kind:pair:scenario:direction>: the timing profile the test needs, empty for either
  local kind pair scenario direction
  IFS=: read -r kind pair scenario direction <<<"$1"
  # Take-time Zcash swaps are agreed under the Nodes' one ZEC profile (selling
  # LEZ its Taker-reveals-first twin): the refund journeys' (-v6, -v8) is group
  # zec-v6, every other ZEC test runs on -v5 (-v7) in `fast`.
  if [[ "$pair" == zec ]]; then
    # as the refund journeys: the ones an operator CLI drives, and the refund path's kill points
    case "$scenario" in zec-maker-cli-refund|zec-taker-cli-refund|zec-kill-maker-refund|zec-kill-taker-refund) echo zec-v6; return 0 ;; esac
    # ... and zec-maker-early-claim, which ends in the Taker's refund (selling LEZ: -v8)
    case "$scenario" in zec-taker-refund|zec-taker-refund-offline|zec-maker-refund|zec-refund-then-maker-lock|zec-stale-window|zec-custody-credit-refund|zec-maker-early-claim) echo zec-v6 ;; *) echo fast ;; esac
    return 0
  fi
  [[ "$pair" != xmr ]] || { echo fast; return 0; }
  [[ "$pair" == btc ]] || return 0
  # as maker-refund: the same journey with the Maker driven by its CLI
  [[ "$scenario" != maker-cli-refund ]] || { echo refund; return 0; }
  case "$scenario" in taker-refund|taker-refund-offline|maker-refund|refund-then-maker-lock|btc-custody-credit-refund) echo refund ;; *) echo fast ;; esac
}
switches=0
use_profile() { # use_profile <profile>: switch the standing stack to it unless it runs on it already
  # zec-v6 keeps the timing profile and moves the Nodes' take-time ZEC profile
  # (LEZ_ZEC_PROFILE, exported: up.sh recreates the Nodes of every lane with it)
  local timing="$1" zec=deterministic-local-devnet-v5
  [[ "$1" != zec-v6 ]] || { timing="$LEZ_TIMING_PROFILE"; zec=deterministic-local-devnet-v6; }
  [[ -n "$timing" ]] || return 0
  [[ "$timing" != "$LEZ_TIMING_PROFILE" || "$zec" != "${LEZ_ZEC_PROFILE:-deterministic-local-devnet-v5}" ]] || return 0
  switches=$((switches + 1)); export LEZ_ZEC_PROFILE="$zec"
  log "    timing profile $LEZ_TIMING_PROFILE -> $timing, ZEC profile $zec (logs/profile-$switches.log)"
  if ! LEZ_TIMING_PROFILE="$timing" SKIP_UI_VERIFY=1 LEZ_NO_BANNER=1 bash scripts/up.sh >"$out/logs/profile-$switches.log" 2>&1 </dev/null; then
    # up.sh on a frozen chain cannot finish; a new chain takes the profile too
    log "    up.sh did not switch the profile; a new chain on $timing"
    fresh_chain LEZ_TIMING_PROFILE="$timing" || return 1
  fi
  load_env
  [[ "$LEZ_TIMING_PROFILE" == "$timing" ]] || { log "    runtime.env still names profile $LEZ_TIMING_PROFILE"; return 1; }
}
command_of() { # command_of <kind> <pair> <scenario> <direction>
  local pair=() record=(); [[ "$2" == zec ]] && pair=(--pair Zcash); [[ "$2" == xmr ]] && pair=(--pair Monero)
  [[ "${LEZ_REGRESS_RECORD:-0}" != 1 ]] || record=(--record)
  if [[ "$1" == node ]]; then echo python3 scripts/node-e2e.py "${pair[@]}" --direction "$4" "$3"
  else echo bash scripts/ui-e2e.sh "$3" "${pair[@]}" --direction "$4" "${record[@]}"; fi
}
# keep_video <scenario> <direction> <try> <verdict> <started>: with
# LEZ_REGRESS_RECORD=1 every desk test is recorded (ui-e2e.sh --record, on its
# lane's two Basecamp displays); the recording this try wrote is kept with the
# run, a try that did not pass under a name that says so.
keep_video() {
  [[ "${LEZ_REGRESS_RECORD:-0}" == 1 ]] || return 0
  local video="${LEZ_LANE_RUNTIME:-runtime}/evidence/videos/$2-$1.mp4" name="$2-$1"
  [[ -s "$video" && "$(host_mtime "$video")" -ge "$5" ]] || return 0
  [[ "$4" == PASSED ]] || name+="-try$3-$4"
  mkdir -p "$out/videos" && cp "$video" "$out/videos/$name.mp4"
}
keep() { cp runtime/e2e/*.json "$out/e2e/" 2>/dev/null; cp runtime/evidence/zec/*.json "$out/zec/" 2>/dev/null; true; }
# keep_node_logs <verdict> <try's log>: a try that failed, timed out or was not
# exercised leaves both of its lane's Nodes' logs and health answers in
# logs/<try>.nodes/ before the next reset or chain recreates the containers.
keep_node_logs() {
  [[ "$1" =~ ^(FAILED|TIMEOUT|NOT-EXERCISED)$ ]] || return 0
  python3 scripts/node-e2e.py node-logs --out "${2%.log}.nodes" >>"$2" 2>&1 </dev/null || true
}

run_test() { # run_test <kind:pair:scenario:direction>
  local kind pair scenario direction try rc prepared started logfile verdict price
  IFS=: read -r kind pair scenario direction <<<"$1"
  [[ "$kind" =~ ^(node|ui)$ && "$pair" =~ ^(btc|zec|xmr)$ && -n "$scenario" && "$direction" =~ ^TakerSells(Lez|Foreign)$ ]] ||
    { log "=== $1: not a test (<node|ui>:<btc|zec|xmr>:<scenario>:<direction>)"; return 64; }
  use_profile "$(profile_of "$1")" || return 2
  for (( try = 1; try <= (tries > race_tries ? tries : race_tries); try++ )); do
    fresh=0; prepared="$(date +%s)"
    if [[ "$scenario" == zec-balance-refusal ]]; then
      # needs a chain whose genesis gave one wallet nothing (its funding deferred): the wallet that would pay LEZ
      if [[ "$direction" == TakerSellsLez ]]; then fresh_chain LEZ_BOOTSTRAP_DEFER_FUNDING=taker-zurich-01 || return 2
      else fresh_chain LEZ_BOOTSTRAP_DEFER_FUNDING=maker-munich-01 || return 2; fi
      deferred_chain=1
    elif [[ "$deferred_chain" == 1 ]]; then
      # the last test's chain left one wallet unfunded
      fresh_chain || return 2; deferred_chain=0
    elif ! moving 30; then
      log "    finality is not moving before $1"; fresh_chain || return 2
    elif ! sequencer_answers; then
      log "    the sequencer does not answer before $1"; fresh_chain || return 2
    else
      price="$(storage_price)"
      if [[ -n "$price" ]] && (( price >= max_storage_price )); then
        log "    the chain is worn (storage gas price $price) before $1"; fresh_chain || return 2
      fi
    fi
    # a new chain's Nodes start without swaps (up.sh); otherwise forget the last test's
    [[ "$fresh" == 1 ]] || bash scripts/reset-swaps.sh --abandon-open >"$out/logs/reset.log" 2>&1 || log "    reset-swaps.sh failed before $1 (logs/reset.log)"
    logfile="$out/logs/$kind-$pair-$scenario-$direction-$try.log"; started="$(date +%s)"
    log "    $1 (try $try) starts: $(chain_state)"
    # The finality probe above and the watch below cover node-e2e.py's own
    # finality preflight (a 10 s sample when the heartbeat's status is stale).
    # shellcheck disable=SC2046  # the command is a word list
    watched "$1" "$logfile" env LEZ_E2E_SKIP_FINALITY_PREFLIGHT=1 timeout -k 30 "${LEZ_REGRESS_TEST_TIMEOUT:-3600}" \
      $(command_of "$kind" "$pair" "$scenario" "$direction"); rc=$?
    case "$rc" in 0) verdict=PASSED ;; 99) verdict=FROZEN ;; 98) verdict=NOT-EXERCISED ;; 124|137) verdict=TIMEOUT ;; *) verdict=FAILED ;; esac
    if [[ "$verdict" == FAILED || "$verdict" == TIMEOUT ]] && { ! moving 30 || ! sequencer_answers; }; then verdict=FROZEN; fi
    keep_node_logs "$verdict" "$logfile"
    # what the harness spent before the scenario started (finality probe, a new
    # chain, reset-swaps.sh) apart from the scenario itself (its preflights included)
    log "=== $1 (try $try): $verdict in $(( $(date +%s) - started )) s (+$(( started - prepared )) s before it$([[ "$fresh" == 0 ]] || echo ', a new chain among them')); $(chain_state)"
    printf '%s\t%s\t%s\t%s\t%s\n' "$1" "$try" "$verdict" "$(( $(date +%s) - started ))" "$(date -u +%FT%TZ)" >>"$out/results.tsv"
    keep
    [[ "$kind" != ui ]] || keep_video "$scenario" "$direction" "$try" "$verdict" "$started"
    [[ "$verdict" == PASSED ]] && return 0
    # the scenario's provoked race went the other way: the same chain, again
    if [[ "$verdict" == NOT-EXERCISED ]]; then (( try < race_tries )) && continue; return 1; fi
    if [[ "$verdict" != FROZEN ]]; then
      sed 's/\x1b\[[0-9;]*m//g' "$logfile" | grep -E '✗|FAILED|Failure|Traceback|rror' | tail -3 | cut -c1-220 | sed 's/^/      /' | tee -a "$out/regress.log"
      return 1
    fi
    (( try < tries )) || return 1
    # a frozen chain never recovers: the next try starts on a new one (the refusal makes its own)
    [[ "$scenario" == zec-balance-refusal ]] || fresh_chain || return 2
  done
  return 1
}

# ---- lanes (LEZ_LANES > 1) -------------------------------------------------------
# A test's expected length, to start the longest first: its last PASSED try in
# LEZ_REGRESS_DURATIONS when given, else its class's.
expected_seconds() { # expected_seconds <test>
  local seconds=""
  if [[ -n "${LEZ_REGRESS_DURATIONS:-}" && -s "${LEZ_REGRESS_DURATIONS}" ]]; then
    seconds="$(awk -F'\t' -v t="$1" '$1 == t && $3 == "PASSED" { s = $4 } END { print s }' "$LEZ_REGRESS_DURATIONS")"
  fi
  if [[ -z "$seconds" ]]; then
    case "$1" in
      *late-claim-unmined*|*:kill-taker:*|*:kill-maker:*) seconds=1800 ;;
      *:zec-kill-taker:*|*:zec-kill-maker:*) seconds=1200 ;;
      # two swaps, the Maker killed and started again in each
      *zec-kill-maker-claim*) seconds=700 ;;
      # two swaps, in each the Maker's claim attempts held until the operator's request is in
      *zec-maker-cli-claim*) seconds=900 ;;
      # a happy swap, then six taken nonces, each a Maker claim attempt
      *zec-maker-claim-collision*) seconds=450 ;;
      # a 60 s offer, the Maker down past it, then the happy swap
      *zec-activate-after-expiry*) seconds=500 ;;
      node:xmr:xmr-kill-*) seconds=2700 ;;
      node:xmr:xmr-monerod-down:*|node:xmr:mixed-three-pair:*) seconds=1500 ;;
      # waits for the agreement's punish time P (+1000 s on fast), or its refund time R (+720 s)
      node:xmr:xmr-punish:*|ui:xmr:xmr-punish:*) seconds=1340 ;;
      # P, then six taken nonces, each a Maker drive or two
      node:xmr:xmr-punish-replans:*) seconds=2100 ;;
      # each to past P, then the refund and (the first) the sweep back
      node:xmr:xmr-refund-after-punish-time:*|node:xmr:xmr-maker-never-funds-late-refund:*) seconds=1500 ;;
      node:xmr:xmr-maker-early-punish:*) seconds=1400 ;;
      # two swaps, each to P
      node:xmr:xmr-unfunded-punish:*) seconds=2700 ;;
      # a refunded swap, then a completed one waited past its R
      node:xmr:xmr-taker-cheats:*) seconds=2100 ;;
      node:xmr:xmr-taker-clock-ahead:*|node:xmr:xmr-maker-claim-without-authorization:*) seconds=1100 ;;
      node:xmr:xmr-wallet-restart:*|node:xmr:xmr-taker-refund*|node:xmr:xmr-custody-credit-refund:*|node:xmr:xmr-maker-never-funds:*|ui:xmr:xmr-taker-refund:*|ui:xmr:xmr-maker-never-funds:*) seconds=1020 ;;
      node:xmr:*|ui:xmr:*) seconds=600 ;;
      # ~2 min a try, and its provoked race may need several (NOT-EXERCISED):
      # started early, its tries do not hold one lane while the others idle
      *:zec-claim-collision:*) seconds=600 ;;
      *refund*|*stale-window*) seconds=1000 ;;
      ui:*) seconds=350 ;;
      *) seconds=250 ;;
    esac
  fi
  echo "$seconds"
}
# Tests that need a chain of their own: run last, on lane 1 alone (run_test).
serial_test() { [[ "$1" == *:zec-balance-refusal:* ]]; }
# A test's group is the timing profile it needs (profile_of; empty: either).
# Tests of one group run until none is left that may run, then every lane goes
# idle and enter_group switches the whole stack to the next profile (use_profile:
# up.sh recreates lane 1's Nodes, and lanes.sh every other lane's, LEZ_LANES
# being exported).
test_group() { profile_of "$1"; }
enter_group() { use_profile "$1"; }
lane_runtime() { if [[ "$1" == 1 ]]; then echo runtime; else echo "runtime/lanes/$1"; fi; }
keep_lane() { # keep_lane <lane>: the lane's exported summaries and evidence
  local dir; dir="$(lane_runtime "$1")"
  cp "$dir"/e2e/*.json "$out/e2e/" 2>/dev/null; cp "$dir"/evidence/zec/*.json "$out/zec/" 2>/dev/null; true
}
# chain_watch: returns once the finalized height has stood still for
# $flat_limit seconds (the chain is frozen); runs beside the lanes. A worn chain
# (storage_price) is marked in $out/worn: no test starts on it, and once every
# lane is idle a new chain replaces it.
chain_watch() {
  local last now since price sampled=0 answered
  last="$(finalized)"; since="$(date +%s)"; answered="$since"
  while true; do
    sleep "$poll"; now="$(finalized)"
    if (( $(date +%s) - sampled >= 30 )); then chain_sample lanes "$now"; sampled="$(date +%s)"; fi
    if [[ -n "$now" && "$now" != "$last" ]]; then last="$now"; since="$(date +%s)"; fi
    if sequencer_answers; then answered="$(date +%s)"; fi
    if (( $(date +%s) - answered >= flat_limit )); then
      log "    the sequencer has not answered for ${flat_limit} s (finality ${last:-nothing}): the chain is frozen, every lane's test is void"
      return 0
    fi
    if [[ ! -e "$out/worn" ]]; then
      price="$(storage_price)"
      if [[ -n "$price" ]] && (( price >= max_storage_price )); then
        log "    the chain is worn (storage gas price $price): no test starts on it"; touch "$out/worn"
      fi
    fi
    if (( $(date +%s) - since >= flat_limit )); then
      log "    finality has stood at ${last:-nothing} for ${flat_limit} s (sequencer tip $(tip || true)): the chain is frozen, every lane's test is void"
      return 0
    fi
  done
}
# lane_job <lane> <test> <try> <fresh>: one try on one lane, in the background;
# writes "<verdict>\t<seconds>" to $out/lanes/<lane>/verdict. The test's process
# group goes to .../pgid; a .../void marker means the runner stopped it (frozen).
lane_job() {
  local k="$1" t="$2" try="$3" fresh="$4" kind pair scenario direction dir="$out/lanes/$1" logfile started rc verdict
  IFS=: read -r kind pair scenario direction <<<"$t"
  export LEZ_LANE="$k" LEZ_REPAIR_INDEXER=0 LEZ_E2E_INDEXER_CHECK_ONLY=1
  # shellcheck source=lane.sh
  source scripts/lane.sh
  # a lane whose Nodes a new chain just recreated starts without swaps (up.sh)
  [[ "$fresh" == 1 ]] || bash scripts/reset-swaps.sh --abandon-open >"$dir/reset.log" 2>&1 ||
    log "    [lane $k] reset-swaps.sh failed before $t (lanes/$k/reset.log)"
  logfile="$out/logs/$kind-$pair-$scenario-$direction-$try.log"; started="$(date +%s)"
  # shellcheck disable=SC2046  # the command is a word list
  host_setsid env LEZ_E2E_SKIP_FINALITY_PREFLIGHT=1 timeout -k 30 "${LEZ_REGRESS_TEST_TIMEOUT:-3600}" \
    $(command_of "$kind" "$pair" "$scenario" "$direction") \
    >"$logfile" 2>&1 </dev/null &
  echo "$!" >"$dir/pgid"
  wait "$!"; rc=$?
  case "$rc" in 0) verdict=PASSED ;; 98) verdict=NOT-EXERCISED ;; 124|137) verdict=TIMEOUT ;; *) verdict=FAILED ;; esac
  if [[ -e "$dir/void" ]]; then verdict=FROZEN
  elif [[ "$verdict" != PASSED && "$verdict" != NOT-EXERCISED ]] &&
       { ! moving "${LEZ_REGRESS_MOVING_WINDOW:-30}" || ! sequencer_answers; }; then verdict=FROZEN; fi
  keep_node_logs "$verdict" "$logfile"
  [[ "$kind" != ui ]] || keep_video "$scenario" "$direction" "$try" "$verdict" "$started"
  printf '%s\t%s\n' "$verdict" "$(( $(date +%s) - started ))" >"$dir/verdict"
}

lanes_main() {
  local -a queue=() serial=() requeue=()
  local -A busy=() busy_test=() busy_try=() tries_of=() fresh=()
  local k t try watcher done_pid verdict seconds group
  for t in "${tests[@]}"; do serial_test "$t" && serial+=("$t"); done
  # the longest first
  mapfile -t queue < <(
    for t in "${tests[@]}"; do
      serial_test "$t" || printf '%s\t%s\n' "$(expected_seconds "$t")" "$t"
    done | sort -t$'\t' -s -k1,1nr | cut -f2)
  export LEZ_LANES="$lane_count"
  for (( k = 1; k <= lane_count; k++ )); do mkdir -p "$out/lanes/$k"; fresh[$k]=0; done
  log "lanes: $lane_count (lane 1 is the stack; lanes 2..$lane_count: scripts/lanes.sh up)"
  bash scripts/lanes.sh up "$lane_count" >"$out/logs/lanes-up.log" 2>&1 ||
    { log "lanes 2..$lane_count did not come up (logs/lanes-up.log)"; failed=("${tests[@]}"); return 2; }
  rm -f "$out/worn"
  local price; price="$(storage_price)"
  if ! moving "${LEZ_REGRESS_MOVING_WINDOW:-30}" || ! sequencer_answers || { [[ -n "$price" ]] && (( price >= max_storage_price )); }; then
    log "    the chain is frozen or worn (storage gas price ${price:-?})"; fresh_chain || { failed=("${tests[@]}"); return 2; }
    for (( k = 1; k <= lane_count; k++ )); do fresh[$k]=1; done
  fi
  # a try is over: its verdict, its row, and what happens to the test
  finish_try() { # finish_try <lane>
    local k="$1" t="${busy_test[$1]}" try="${busy_try[$1]}" logfile kind pair scenario direction
    verdict=FAILED; seconds=0
    [[ ! -s "$out/lanes/$k/verdict" ]] || IFS=$'\t' read -r verdict seconds <"$out/lanes/$k/verdict"
    [[ -s "$out/lanes/$k/verdict" || ! -e "$out/lanes/$k/void" ]] || verdict=FROZEN
    log "=== $t (try $try, lane $k): $verdict in $seconds s; $(chain_state)"
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$t" "$try" "$verdict" "$seconds" "$(date -u +%FT%TZ)" "$k" "$chains" >>"$out/results.tsv"
    keep_lane "$k"
    unset 'busy[$k]' 'busy_test[$k]' 'busy_try[$k]'
    case "$verdict" in
      PASSED) ;;
      FROZEN)
        if (( try < tries )); then requeue+=("$t"); else failed+=("$t"); fi ;;
      NOT-EXERCISED)
        if (( try < race_tries )); then requeue+=("$t"); else failed+=("$t"); fi ;;
      *)
        IFS=: read -r kind pair scenario direction <<<"$t"
        logfile="$out/logs/$kind-$pair-$scenario-$direction-$try.log"
        sed 's/\x1b\[[0-9;]*m//g' "$logfile" 2>/dev/null | grep -E '✗|FAILED|Failure|Traceback|rror' | tail -3 | cut -c1-220 | sed 's/^/      /' | tee -a "$out/regress.log"
        failed+=("$t") ;;
    esac
  }
  # pick: the index of the first queued test that may run in the current group, or -1
  next_test() {
    local i g; pick=-1
    for i in "${!queue[@]}"; do
      g="$(test_group "${queue[$i]}")"
      [[ -z "$g" || "$g" == "$group" ]] && { pick="$i"; return; }
    done
  }
  local pick next=""
  # the group of the first (longest) test that names one, if any
  for t in "${queue[@]}"; do next="$(test_group "$t")"; [[ -z "$next" ]] || break; done
  group="$next"
  if [[ -n "$group" ]]; then
    log "group $group"; enter_group "$group" || { failed=("${queue[@]}" "${serial[@]}"); return 2; }
  fi
  chain_watch & watcher=$!
  while (( ${#queue[@]} > 0 || ${#busy[@]} > 0 )); do
    # a worn chain: once every lane is idle, a new one
    if [[ -e "$out/worn" ]] && (( ${#busy[@]} == 0 )); then
      kill "$watcher" 2>/dev/null; wait "$watcher" 2>/dev/null; rm -f "$out/worn"
      fresh_chain || { failed+=("${queue[@]}" "${serial[@]}"); queue=(); serial=(); log "no LEZ chain could be started; stopping"; return 2; }
      for (( k = 1; k <= lane_count; k++ )); do fresh[$k]=1; done
      chain_watch & watcher=$!
    fi
    # nothing left for this group: once every lane is idle, the stack moves on to
    # the group of the first test waiting
    next_test
    if (( pick < 0 && ${#busy[@]} == 0 )); then
      for t in "${queue[@]}"; do next="$(test_group "$t")"; [[ -z "$next" ]] || break; done
      group="$next"; log "group $group"
      enter_group "$group" || { failed+=("${queue[@]}"); queue=(); break; }
    fi
    for (( k = 1; k <= lane_count; k++ )); do
      [[ -z "${busy[$k]:-}" && ! -e "$out/worn" ]] || continue
      next_test; (( pick >= 0 )) || break
      t="${queue[$pick]}"; queue=("${queue[@]:0:pick}" "${queue[@]:pick+1}")
      try=$(( ${tries_of[$t]:-0} + 1 )); tries_of[$t]=$try
      rm -f "$out/lanes/$k/verdict" "$out/lanes/$k/void" "$out/lanes/$k/pgid"
      log "    [lane $k] $t (try $try) starts: $(chain_state)"
      lane_job "$k" "$t" "$try" "${fresh[$k]}" &
      busy[$k]=$!; busy_test[$k]="$t"; busy_try[$k]="$try"; fresh[$k]=0
    done
    if (( ${#busy[@]} == 0 )); then
      [[ -e "$out/worn" ]] || (( pick >= 0 )) || { failed+=("${queue[@]}"); queue=(); break; }
      continue
    fi
    wait -n -p done_pid
    if [[ "$done_pid" == "$watcher" ]]; then
      # frozen: every lane's test is void; they go back first in line
      for k in "${!busy[@]}"; do
        touch "$out/lanes/$k/void"
        [[ ! -s "$out/lanes/$k/pgid" ]] || kill -TERM -- "-$(cat "$out/lanes/$k/pgid")" 2>/dev/null
      done
      sleep "${LEZ_REGRESS_KILL_GRACE:-20}"
      for k in "${!busy[@]}"; do
        [[ ! -s "$out/lanes/$k/pgid" ]] || kill -KILL -- "-$(cat "$out/lanes/$k/pgid")" 2>/dev/null
        kill -KILL "${busy[$k]}" 2>/dev/null
        wait "${busy[$k]}" 2>/dev/null
        finish_try "$k"
      done
      queue=("${requeue[@]}" "${queue[@]}"); requeue=(); rm -f "$out/worn"
      fresh_chain || { failed+=("${queue[@]}" "${serial[@]}"); queue=(); serial=(); log "no LEZ chain could be started; stopping"; return 2; }
      for (( k = 1; k <= lane_count; k++ )); do fresh[$k]=1; done
      chain_watch & watcher=$!
      continue
    fi
    for k in "${!busy[@]}"; do
      [[ "${busy[$k]}" == "$done_pid" ]] || continue
      finish_try "$k"
      queue=("${requeue[@]}" "${queue[@]}"); requeue=()
    done
  done
  kill "$watcher" 2>/dev/null; wait "$watcher" 2>/dev/null
  (( ${#serial[@]} > 0 )) || return 0
  # The two zec-balance-refusal tests at once, on one chain that defers the
  # funding of lane 1's Taker wallet and of lane 2's Maker wallet: each
  # test's own bootstrap-market.sh run keeps the other's deferred. What does
  # not pass that way (a frozen chain) runs alone below, as before.
  if (( lane_count >= 2 )) && [[ "${serial[*]}" == "node:zec:zec-balance-refusal:TakerSellsLez node:zec:zec-balance-refusal:TakerSellsForeign" ]]; then
    local wallets taker_1 maker_2
    wallets="$(for k in 1 2; do LEZ_LANE="$k" bash -c 'source scripts/lane.sh && echo "$LEZ_LANE_MAKER_WALLET $LEZ_LANE_TAKER_WALLET"'; done)"
    read -r _ taker_1 maker_2 _ <<<"$(tr '\n' ' ' <<<"$wallets")"
    log "lanes: ${#serial[@]} tests on one chain of their own, lanes 1 and 2 ($taker_1 and $maker_2 unfunded)"
    bash scripts/lanes.sh stop "$lane_count" >"$out/logs/lanes-stop.log" 2>&1 || log "    lanes.sh stop failed (logs/lanes-stop.log)"
    export LEZ_LANES=2
    if ! use_profile fast || ! fresh_chain LEZ_BOOTSTRAP_DEFER_FUNDING="$taker_1 $maker_2"; then
      log "no LEZ chain could be started; stopping"; failed+=("${serial[@]}"); return 2
    fi
    deferred_chain=1
    for k in 1 2; do
      t="${serial[k - 1]}"; try=1; tries_of[$t]=1
      rm -f "$out/lanes/$k/verdict" "$out/lanes/$k/void" "$out/lanes/$k/pgid"
      log "    [lane $k] $t (try $try) starts: $(chain_state)"
      if (( k == 1 )); then LEZ_BOOTSTRAP_DEFER_FUNDING="$maker_2" lane_job "$k" "$t" "$try" 1 &
      else LEZ_BOOTSTRAP_DEFER_FUNDING="$taker_1" lane_job "$k" "$t" "$try" 1 &
      fi
      busy[$k]=$!; busy_test[$k]="$t"; busy_try[$k]="$try"
    done
    chain_watch & watcher=$!
    while (( ${#busy[@]} > 0 )); do
      wait -n -p done_pid
      if [[ "$done_pid" == "$watcher" ]]; then
        for k in "${!busy[@]}"; do
          touch "$out/lanes/$k/void"
          [[ ! -s "$out/lanes/$k/pgid" ]] || kill -TERM -- "-$(cat "$out/lanes/$k/pgid")" 2>/dev/null
        done
        sleep "${LEZ_REGRESS_KILL_GRACE:-20}"
        for k in "${!busy[@]}"; do
          [[ ! -s "$out/lanes/$k/pgid" ]] || kill -KILL -- "-$(cat "$out/lanes/$k/pgid")" 2>/dev/null
          kill -KILL "${busy[$k]}" 2>/dev/null; wait "${busy[$k]}" 2>/dev/null
          finish_try "$k"
        done
        break
      fi
      for k in "${!busy[@]}"; do [[ "${busy[$k]}" != "$done_pid" ]] || finish_try "$k"; done
    done
    kill "$watcher" 2>/dev/null; wait "$watcher" 2>/dev/null
    serial=(${requeue[@]+"${requeue[@]}"}); requeue=()
    (( ${#serial[@]} > 0 )) || return 0
  fi
  # the tests that need a chain of their own: lane 1 alone, one after another
  log "lanes: ${#serial[@]} test(s) on a chain of their own, lane 1 alone"
  bash scripts/lanes.sh stop "$lane_count" >"$out/logs/lanes-stop.log" 2>&1 || log "    lanes.sh stop failed (logs/lanes-stop.log)"
  export LEZ_LANES=1
  for t in "${serial[@]}"; do
    run_test "$t"; rc=$?
    if (( rc == 2 )); then log "no LEZ chain could be started; stopping"; failed+=("$t"); break; fi
    (( rc == 0 )) || failed+=("$t")
  done
}

load_env
if [[ "${LEZ_MONERO:-0}" != 1 ]]; then
  kept=()
  for t in "${tests[@]}"; do
    if [[ "$t" == *:xmr:* ]]; then log "=== $t: not run (Monero is off on this stack; LEZ_MONERO=1 scripts/up.sh starts it)"
    else kept+=("$t"); fi
  done
  tests=(${kept[@]+"${kept[@]}"})
fi
leave_out_release_unavailable log
[[ "${LEZ_TIMING_PROFILE:-local}" =~ ^(fast|refund)$ ]] || { echo "the regression needs the fast or the refund timing profile: LEZ_TIMING_PROFILE=fast scripts/up.sh" >&2; exit 1; }
began="$(date +%s)"; failed=()
if [[ "${LEZ_RELEASE_BUNDLE:-0}" == 1 ]]; then
  log "regression ${mode}: ${#tests[@]} tests on the release images ${LEZ_IMAGE_PREFIX:-?}-*:${LEZ_IMAGE_TAG:-?} of $(printf '%.12s' "${LEZ_RELEASE_COMMIT:-?}") (release.env), results in $out"
else
  log "regression ${mode}: ${#tests[@]} tests at $(git rev-parse --short HEAD 2>/dev/null || echo '?') (tree dirty: $(git status --short 2>/dev/null | wc -l)), results in $out"
fi
log "profile $LEZ_TIMING_PROFILE: a Bitcoin block every ${MINE_INTERVAL:-?} s; Maker cutoff ${LEZ_BTC_MAKER_LOCK_CUTOFF_SECONDS} s, refunds at ${LEZ_BTC_EARLIER_REFUND_SECONDS} and ${LEZ_BTC_LATER_REFUND_SECONDS} s"
if (( lane_count > 1 )); then
  trap 'kill $(jobs -p) 2>/dev/null' EXIT
  lanes_main
else
for t in "${tests[@]}"; do
  run_test "$t"; rc=$?
  if (( rc == 2 )); then log "no LEZ chain could be started; stopping"; failed+=("$t"); break; fi
  (( rc == 0 )) || failed+=("$t")
done
fi
passed=$(( ${#tests[@]} - ${#failed[@]} ))
log "regression ${mode}: $passed of ${#tests[@]} passed in $(( ($(date +%s) - began) / 60 )) min, $chains new chains, $switches profile switches, $(awk -F'\t' '$3 == "FROZEN"' "$out/results.tsv" 2>/dev/null | wc -l) frozen tries"
for t in "${failed[@]}"; do log "  not passed: $t"; done
[[ ${#failed[@]} -eq 0 ]]
