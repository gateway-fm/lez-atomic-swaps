#!/usr/bin/env python3
"""End-to-end BTC↔LEZ swap scenarios driven through the two Nodes' owner APIs.

No desk, no runner: the harness talks to `lez-maker-node` and `lez-taker-node`
over their owner-only sockets (through `docker exec`), mines regtest blocks on
demand, and stops or restarts the Node containers where a scenario calls for
it. Each scenario is one subcommand with its own exit code and a JSON summary
under `runtime/e2e/<scenario>.json`, so CI can run them as separate jobs.

    node-e2e.py happy            BTC→LEZ: take, lock, Maker funds, claim, Maker claims
    node-e2e.py replay           every call repeated with its request id; no second effect
    node-e2e.py wrong-inputs     stale revisions, bad envelope hash, off-preset amount, consumed lot
    node-e2e.py restart-taker    Taker Node restarted between lock and claim
    node-e2e.py restart-maker    Maker Node restarted between lock and its funding
    node-e2e.py kill-taker       the Taker's container SIGKILLed at every transition, a fresh swap each (R4)
    node-e2e.py kill-maker       the same for the Maker's container (R4)
    node-e2e.py survivor         Taker Node stopped after its LEZ claim; Maker completes alone
    node-e2e.py late-claim-confirms  the revealing claim sent, the Taker stopped, the claim confirms while it is down
    node-e2e.py late-claim-unmined   the revealing claim sent but never mined until the refund path is open
    node-e2e.py claim-send-fails     the LEZ claim's send refused in its owner's sidecar, then sent again (needs LEZ_TEST_HOOKS=1)
    node-e2e.py maker-cli        the happy swap with every Maker call made by lez-maker-cli; a non-owner is refused (U3)
    node-e2e.py maker-price-module  a route priced by the TEST Logos price module: quote, publish, a swap; then fail-closed (F8)
    node-e2e.py maker-price-module-stale  the module's quote older than the Node's bound: quote and publish fail closed,
                                 on the Bitcoin route and on a Zcash route priced by the module (F8)
    node-e2e.py maker-cli-refund  maker-refund with every Maker call made by lez-maker-cli: `refund`, `monitor`, `history` (U3)
    node-e2e.py taker-cli        the happy swap with the Taker driven by lez-taker-cli; list, health, balances; a non-owner is refused (U4)
    node-e2e.py taker-cli-refund taker-refund with the Taker driven by lez-taker-cli (U4)
    node-e2e.py concurrent       two swaps interleaved end to end
    node-e2e.py concurrent-kill-maker  the same, the Maker SIGKILLed while both swaps are locked (R5)
    node-e2e.py mixed-pair       a Bitcoin and a Zcash swap in flight at once on the same two Nodes (R5)
    node-e2e.py early-lock       the Taker's lock is held unconfirmed; the Maker must not lock (R1)
    node-e2e.py offline-after-lock  Chat and Delivery cut after the lock; the swap finishes on chain state alone (R2)
    node-e2e.py offline-after-second-lock / offline-after-claim  the same cut later, and the counterparty killed under it
    node-e2e.py taker-refund-offline  taker-refund with Chat and Delivery cut through the Taker's lock and refund (R2)
    node-e2e.py outage-before-take  Chat and Delivery cut before the take: refused, no swap; an offer published under the
                                 cut is committed and reaches the Taker once they are back, where the same take succeeds (R8)
    node-e2e.py zebra-down       the lane's Zebra stopped: a Bitcoin swap completes, then a Zcash one once it is back (R3)
    node-e2e.py taker-refund     Maker stopped before funding; Taker refunds its Bitcoin
    node-e2e.py maker-refund     Taker never claims; Maker refunds LEZ, then Taker refunds Bitcoin
    node-e2e.py refund-then-maker-lock  Refund admitted, then a late-but-timely maker lock; the observer must still recover
    node-e2e.py regenerated-config  live btc-role.json rendered again, Taker Node restarted: the swap reloads and completes
    node-e2e.py tampered-config     the swap's copied taker-role-config.json altered: the swap is refused after a restart
    node-e2e.py all              every scenario in sequence (stops at the first failure)

With `--pair Zcash` the harness runs the ZEC↔LEZ scenarios instead, in either
direction (`--direction TakerSellsLez`, the default for Zcash: the Taker locks
LEZ, the Maker funds Zcash, the Taker's Zcash claim reveals the secret and the
Maker's LEZ claim completes the swap; `--direction TakerSellsForeign`: the
Taker funds the Zcash HTLC, the Maker locks LEZ, the Taker's LEZ claim reveals
the secret and the Maker's Zcash claim completes the swap). In both directions
the Taker holds the secret and claims the Maker-funded leg first, and the
Maker-funded leg refunds first. No swap is prepared ahead: a scenario has the
Maker's CLI publish an offer on its running Node, takes it, and the two Nodes
agree the swap at take time (zec_reserve_v1), each with its own keys. Then

    node-e2e.py --pair Zcash zec-happy   take, the Taker Node drives its actor (activation,
                                         LEZ lock, observation), Maker funds Zcash, the
                                         Taker claims Zcash (revealing), the Maker's actor
                                         claims LEZ; claim found in a zebra block. The
                                         harness only polls and mines zebra;
                                         ZEC_MANUAL_DRIVE=1 adds a hand drive per poll (for
                                         diagnosis, never the evidence)
    node-e2e.py --pair Zcash zec-taker-refund  Maker stopped before it funds; the Taker
                                         refunds its LEZ escrow; the Maker reconciles
    node-e2e.py --pair Zcash zec-maker-refund  both legs locked, the Taker never claims;
                                         after the claim window closes zebra is mined to
                                         the agreement's height and the Maker refunds
                                         Zcash first; the Taker refunds LEZ at the LEZ
                                         refund time; refund found in a block
    node-e2e.py --pair Zcash zec-maker-early-claim  selling LEZ only: the Taker's LEZ
                                         lock final, the Maker without zebra; the Maker's
                                         files hold the digest and never the preimage, a
                                         claim_native signed by the Maker's claimant key
                                         with a zero preimage and with the digest is
                                         refused by the escrow, and the Taker refunds its
                                         LEZ at the LEZ refund time (ADR 0216, TM-0030)
    node-e2e.py --pair Zcash zec-balance-refusal  the Taker's LEZ account cannot fund the
                                         lot: the first drive is refused by name, the Node
                                         shows attention_required with the reason, the
                                         account is funded (funder-01 pays it later), the
                                         next drive locks and the swap completes. Needs a
                                         chain created with LEZ_BOOTSTRAP_DEFER_FUNDING=taker-zurich-01
    node-e2e.py btc-custody-credit, --pair Zcash zec-custody-credit, --pair Monero
      xmr-custody-credit, and each one's -refund variant (TakerSellsLez): the pair's
                                         happy (or Taker refund) scenario while a stranger
                                         (heartbeat-echo-02) sends one LEZ unit to the
                                         funded escrow's custody; the swap still settles,
                                         the ending's recipient gets the lot only and the
                                         unit stays on the escrow account (TM-0032,
                                         ADR 0221)
    node-e2e.py --pair Zcash zec-kill-maker-claim (TakerSellsLez): the Maker killed
                                         with its LEZ claim held in its sidecar, at its
                                         preparation and in flight; both swaps complete
                                         (issue #187; needs LEZ_TEST_HOOKS=1)
    node-e2e.py --pair Zcash zec-maker-claim-collision (TakerSellsLez): the Maker's
                                         follow-up LEZ claim loses its nonce six times to
                                         other transactions of the Maker's account (a
                                         sidecar test hook sends them), is re-planned each
                                         time and lands (issue #176; needs LEZ_TEST_HOOKS=1)
    node-e2e.py --pair Zcash zec-activate-after-expiry (TakerSellsLez): an offer with a
                                         60 s TTL taken, the Maker's actor activation
                                         held by a test hook, the Maker Node stopped and
                                         started again after the offer expired, the hold
                                         cleared; the Maker activates at its recorded
                                         acceptance and the swap completes (needs
                                         LEZ_TEST_HOOKS=1)
    node-e2e.py --pair Zcash zec-maker-cli-refund (TakerSellsForeign): zec-maker-refund with
                                         every Maker call made by lez-maker-cli; the Maker's
                                         LEZ refund is asked for with `lez-maker-cli refund` (U3)
    node-e2e.py --pair Zcash zec-maker-cli-claim (TakerSellsLez): the Maker's own LEZ claim
                                         held in its sidecar, `lez-maker-cli claim` admitted
                                         while it is, the hold cleared; the swap completes
                                         once (U3; needs LEZ_TEST_HOOKS=1)
    node-e2e.py --pair Zcash zec-taker-cli-refund  zec-taker-refund with the Taker driven by
                                         lez-taker-cli (U4)
    node-e2e.py --pair Zcash zec-kill-maker-refund / zec-kill-taker-refund  zec-maker-refund
                                         with the role's container SIGKILLed while both
                                         legs wait for the refund times and again once the
                                         Taker's refund is admitted (R4)
    node-e2e.py --pair Monero xmr-taker-cli  xmr-happy with the Taker driven by lez-taker-cli (U4)
    node-e2e.py --pair Zcash zec-claim-at-one-confirmation  zec-happy with the Claim
                                         pressed while the Zcash funding is one deep,
                                         below the pre-reveal gate (two): the Node
                                         reports the claim queued with both counts,
                                         nothing is sent, the second confirmation is
                                         mined and the swap completes (issue #130; what
                                         LEZ_ZEC_CLAIM_AT_ONE_CONFIRMATION=1 does to
                                         zec-happy)

The ZEC refund windows come from the agreement, not the timing profile, and
the agreement is made under the Nodes' one ZEC profile (LEZ_ZEC_PROFILE;
selling LEZ its Taker-reveals-first twin). Selling LEZ, the refund journeys
take under deterministic-local-devnet-v8 and every other ZEC scenario under
-v7 (16-block Zcash refund window, 120 s margin); selling ZEC, under -v6 and
-v5 (all four NU7, the devnet Zebra 7's branch): regress.sh starts the Nodes
on -v6 for the refund journeys and on -v5 otherwise, and a scenario run by
hand under the other profile says which one it needs. The LEZ refund opens
the profile's LEZ refund delay (4 min under -v6, 8 min under -v8, 12 min
under -v5/-v7) after the agreement's LEZ anchor and the Zcash refund at an
absolute zebra height (the Maker's Zcash anchor plus the profile's refund
blocks: + 16 under -v7/-v8, + 8 under -v5/-v6); the refund scenarios read
those from the swap the Taker's Node recorded and wait for them rather than
guessing, so neither needs a BTC timing profile. Selling LEZ
the Taker claims Zcash only while its funding is two blocks deep, the tip is
more than the profile's reveal margin (3 blocks) below the refund height and
the LEZ refund time minus the margin has not passed; the harness mines no
depth block past that.

Every scenario runs in either Bitcoin direction: `--direction TakerSellsForeign`
(the default; the Taker locks Bitcoin, the Maker LEZ) or `--direction
TakerSellsLez` (the Taker locks LEZ first, the Maker Bitcoin, the Taker claims
Bitcoin). The summary of a reverse run is `runtime/e2e/<scenario>-lez.json`;
a Zcash run's is `runtime/e2e/<scenario>.json` (TakerSellsLez) or
`runtime/e2e/<scenario>-foreign.json` (TakerSellsForeign).

With LEZ_E2E_NATIVE_RUN_ROOT set, the Nodes are native ones on this host
(started from their Logos packages by lez_swap_node; the chains stay in the
stack's containers): the harness reaches their owner sockets under that
directory with this host's curl, runs what it would run in a Node's container
beside the Node (paths in the launcher's native layout under
LEZ_E2E_NATIVE_HOME, by default the run root's parent), stops a Node with its
supervisor's hold file (<home>/<role>.hold) and restarts it by ending it,
reads its log from <home>/<role>.node.log. The scenarios that cut a loopback
forward or the Chat socket inside a container are refused (NATIVE_REFUSED).

With LEZ_CHAINS_RPC_ONLY=1, the chains are not containers on this host
(they are another host's, reached over their RPC ports): the harness talks to
Bitcoin Core over JSON-RPC (LEZ_E2E_BTC_RPC_URL, default
http://127.0.0.1:18443/, with the cookie in LEZ_BTC_RPC_COOKIE_FILE, default
runtime/secrets/btc-rpc-cookie) instead of `docker exec ... bitcoin-cli`, and a
scenario that stops or starts a chain's container fails at once, saying so.

The BTC refund scenarios need the `refund` (or the `fast`) timing profile
(`LEZ_TIMING_PROFILE=refund scripts/up.sh`, which recreates the Nodes and the
miner; regress.sh switches by itself); the harness refuses to start them under
the `local` profile.
"""
from __future__ import annotations

import argparse
import base64
import contextlib
import datetime
import fnmatch
import hashlib
import io
import json
import os
import pathlib
import re
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.request

DEPLOY_ROOT = pathlib.Path(__file__).resolve().parent.parent
RUNTIME = DEPLOY_ROOT / "runtime"


def release_env(deploy_root: pathlib.Path) -> dict:
    """A release bundle's release.env (scripts/package-dist.sh), beside its
    compose.yaml: the published images, the escrow program and the release
    commit. Empty in a checkout, which has none."""
    path = deploy_root / "release.env"
    if not (path.is_file() and (deploy_root / "compose.yaml").is_file()):
        return {}
    keys = ("LEZ_IMAGE_PREFIX", "LEZ_IMAGE_TAG", "LEZ_ESCROW_IMAGE_ID", "LEZ_RELEASE_COMMIT")
    found: dict = {}
    for line in path.read_text().splitlines():
        key, sep, value = line.partition("=")
        if sep and key in keys and value.strip() and key not in found:
            found[key] = value.strip()
    return found


# In a release bundle every name its release.env gives and the environment does
# not is taken from it, as scripts/release-env.sh does for the shell scripts: the
# compose commands this runs resolve the release's images, the custody-credit
# scenarios its escrow program, and gen-config.sh and the other scripts it starts
# inherit both (#190). The stack is up from start.sh, so its images are present.
RELEASE_ENV = release_env(DEPLOY_ROOT)
RELEASE_BUNDLE = (DEPLOY_ROOT / "release.env").is_file() and (DEPLOY_ROOT / "compose.yaml").is_file()
if RELEASE_BUNDLE:
    for _key, _value in RELEASE_ENV.items():
        os.environ.setdefault(_key, _value)
    os.environ.setdefault("LEZ_IMAGES", "present")
    os.environ["LEZ_RELEASE_BUNDLE"] = "1"
# A regression lane (scripts/lane.sh) is one Maker/Taker pair with its own
# Bitcoin Core, miner and Zebra on the shared LEZ network. Unset, these name
# lane 1, the stack itself: lez-* containers, runtime/, zebra on :18232.
if os.environ.get("LEZ_LANE", "1") != "1" and "LEZ_LANE_RUNTIME" not in os.environ:
    # Run by hand with only LEZ_LANE set: take the lane's names from lane.sh.
    names = subprocess.run(["bash", "-c", "set -a; source runtime/runtime.env; set +a; source scripts/lane.sh; env -0"],
                           cwd=DEPLOY_ROOT, capture_output=True, check=True).stdout
    for pair in names.split(b"\0"):
        key, _, value = pair.decode().partition("=")
        if key.startswith("LEZ_"):
            os.environ[key] = value
elif "LEZ_CONTAINER_PREFIX" not in os.environ:
    # Lane 1 without its names (by hand, or regress.sh's one-lane run, which
    # exports runtime.env but not lane.sh): the stack's names and ports from
    # lane.sh, another stack than the default one when this deploy directory's
    # runtime.env names it.
    names = subprocess.run(["bash", "-c", "source scripts/lane.sh && env -0"],
                           cwd=DEPLOY_ROOT, capture_output=True, check=True).stdout
    for pair in names.split(b"\0"):
        key, _, value = pair.decode().partition("=")
        if key.startswith("LEZ_STACK_") or key in ("LEZ_CONTAINER_PREFIX", "LEZ_INDEXER_PORT", "LEZ_SEQUENCER_PORT",
                                                   "LEZ_ZEBRA_URL"):
            os.environ.setdefault(key, value)
PREFIX = os.environ.get("LEZ_CONTAINER_PREFIX", "lez")
# The stack's indexer and sequencer on the host (scripts/lane.sh: its port offset).
STACK_INDEXER_URL = os.environ.get("LEZ_STACK_INDEXER_URL", "http://127.0.0.1:8779/")
STACK_SEQUENCER_URL = f"http://127.0.0.1:{os.environ.get('LEZ_SEQUENCER_PORT', '3040')}/"
# The lane's own files: role identities and keys (lez/), corridors (zec/),
# summaries (e2e/) and exported evidence (evidence/). runtime.env and the
# heartbeat's status stay in RUNTIME.
LANE_RUNTIME = DEPLOY_ROOT / os.environ.get("LEZ_LANE_RUNTIME", "runtime")
ROUTE = {"pair": "Bitcoin", "direction": "TakerSellsForeign"}  # --direction / --pair replace it
REVERSE = False  # True when the Taker sells LEZ (locks LEZ first, claims the foreign coin)
FOREIGN_UNITS = 1_000_000
LEZ_UNITS = 1_000
ZEBRA_URL = os.environ.get("LEZ_ZEBRA_URL", "http://127.0.0.1:18232/")  # Compose publishes zebra's RPC on the host loopback
# The public Zcash Testnet lane (scripts/public-zec-testnet.sh): zebra is a
# Testnet node or provider, so nothing is ever mined; a wait for blocks waits
# for the chain's own (at most LEZ_ZEC_BLOCK_WAIT_SECONDS each), and every ZEC
# wait is LEZ_ZEC_TIMEOUT_SCALE times its devnet length. The route's credential
# is a file (Zebra's .cookie, or a provider key sent as x-api-key), read per call.
ZEC_PUBLIC = os.environ.get("LEZ_ZEC_PUBLIC_TESTNET") == "1"
# The lot of a Zcash offer the harness publishes: 1 ZEC for 50 000 LEZ units
# on the devnet; on the public lane LEZ_ZEC_TESTNET_PRINCIPAL_ZATOSHIS
# (zec-public-testnet.env: 0.01 TAZ) for the same 50 000 LEZ units.
ZEC_LEZ_UNITS = 50_000
ZEC_FOREIGN_UNITS = int(os.environ.get("LEZ_ZEC_TESTNET_PRINCIPAL_ZATOSHIS", "1000000")) if ZEC_PUBLIC else 100_000_000
if ZEC_FOREIGN_UNITS <= 0 or ZEC_FOREIGN_UNITS % ZEC_LEZ_UNITS:
    raise SystemExit(f"LEZ_ZEC_TESTNET_PRINCIPAL_ZATOSHIS must be a positive multiple of {ZEC_LEZ_UNITS} zatoshis")
ZEC_BLOCK_WAIT_SECONDS = int(os.environ.get("LEZ_ZEC_BLOCK_WAIT_SECONDS", "900"))
ZEC_TIMEOUT_SCALE = int(os.environ.get("LEZ_ZEC_TIMEOUT_SCALE", "1")) if ZEC_PUBLIC else 1
NODES = {"maker": (f"{PREFIX}-maker-node", "/run/lez/maker/node.sock"),
         "taker": (f"{PREFIX}-taker-node", "/run/lez/taker/node.sock")}
# Native Nodes: both role Nodes run on this host, each started from its Logos
# package by a Logos host (docs/architecture/logos-native-packaging.md, "The
# Node on macOS"), with only the chains in the stack's containers. Their owner
# sockets are LEZ_E2E_NATIVE_RUN_ROOT/<role>/node.sock (the launcher's
# LEZ_NODE_RUN_ROOT), reached with this host's curl. The scenarios that stop,
# restart or reach into a Node's container are refused.
NATIVE_RUN_ROOT = os.environ.get("LEZ_E2E_NATIVE_RUN_ROOT", "")
# The native Nodes' LEZ_NODE_HOME (state, ZEC corridor, Delivery); each role's
# hold file (lez_swap_node's start_node argument: while it exists the Node is
# kept down) and the Node's own log file (the launcher's LEZ_NODE_LOG_FILE).
NATIVE_HOME = pathlib.Path(os.environ.get("LEZ_E2E_NATIVE_HOME") or (pathlib.Path(NATIVE_RUN_ROOT).parent if NATIVE_RUN_ROOT else "."))
NATIVE_FILES = {role: {"hold": os.environ.get(f"LEZ_E2E_NATIVE_{role.upper()}_HOLD") or str(NATIVE_HOME / f"{role}.hold"),
                       "log": os.environ.get(f"LEZ_E2E_NATIVE_{role.upper()}_LOG") or str(NATIVE_HOME / f"{role}.node.log")}
                for role in ("maker", "taker")}
# Scenarios that cut a loopback forward or the Chat socket inside a Node's
# container: a native Node reaches the chains directly, with nothing to cut.
NATIVE_REFUSED = {"late-claim-confirms", "late-claim-unmined", "early-lock", "offline-after-lock",
                  "refund-then-maker-lock", "zec-early-lock", "zec-early-refund", "zec-refund-then-maker-lock",
                  "zec-taker-refund",
                  "zec-offline-after-lock", "zec-maker-early-claim", "zec-slow-funding", "zec-kill-maker-claim",
                  "zec-activate-after-expiry", "zec-maker-cli-claim", "claim-send-fails",
                  "zec-maker-claim-collision",
                  # the XMR scenarios that write a Node's test hooks or switch,
                  # stop a wallet-rpc container or run the Maker's probe
                  "xmr-taker-refund", "xmr-taker-refund-kill", "xmr-taker-clock-ahead", "xmr-punish-replans",
                  "xmr-refund-after-punish-time",
                  "xmr-maker-claim-without-authorization", "xmr-maker-early-punish", "xmr-unfunded-punish",
                  "xmr-taker-cheats"}
# What a release bundle cannot run: release images carry no devnet test hooks
# (LEZ_TEST_HOOKS=1 is refused under LEZ_RELEASE_BUILD), and a bundle neither
# tests/ nor the repository's sources (package-dist.sh). The release Taker
# image does carry the test payer zec-local-poc-transfer (feature test-payer),
# so every Zcash test that needs no hook runs. Each entry is a pattern of regress.sh
# test ids (<node|ui>:<pair>:<scenario>:<direction>) and why. In a bundle
# regress.sh leaves these out, saying so, and run() refuses them by name;
# deploy/README.md ("Prebuilt images") lists the same set.
RELEASE_HOOKS = "needs the devnet test hooks (LEZ_TEST_HOOKS=1), which no release image carries"
RELEASE_UNAVAILABLE = (
    ("node:xmr:xmr-taker-clock-ahead:*", RELEASE_HOOKS),
    ("node:xmr:xmr-punish-replans:*", RELEASE_HOOKS),
    ("node:xmr:xmr-refund-after-punish-time:*", RELEASE_HOOKS),
    ("node:xmr:xmr-taker-cheats:*", RELEASE_HOOKS),
    ("node:xmr:xmr-kill-maker:*", RELEASE_HOOKS + " (its claim kill points hold the claim in the Maker's sidecar)"),
    ("node:zec:zec-kill-maker-claim:*", RELEASE_HOOKS),
    ("node:btc:claim-send-fails:*", RELEASE_HOOKS),
    ("node:zec:zec-maker-claim-collision:*", RELEASE_HOOKS),
    ("node:zec:zec-activate-after-expiry:*", RELEASE_HOOKS),
    ("node:btc:maker-price-module:*", "compiles the repository's TEST price module (crates/logos-price-c-api), "
                                      "which a release bundle does not carry"),
    ("node:btc:maker-price-module-stale:*", "compiles the repository's TEST price module (crates/logos-price-c-api), "
                                            "which a release bundle does not carry"),
    ("node:zec:zec-maker-cli-claim:*", RELEASE_HOOKS),
)


def release_unavailable(test_id: str) -> str | None:
    """Why a release bundle cannot run this regress.sh test, None when it can."""
    return next((why for pattern, why in RELEASE_UNAVAILABLE if fnmatch.fnmatchcase(test_id, pattern)), None)


HEALTH ={"maker": ("maker_health", {}), "taker": ("taker_health", {"schema_version": 1})}
MINER = f"{PREFIX}-btc-miner"
# The market wallets the lane's Nodes settle as (zec-balance-refusal names them).
MAKER_WALLET = os.environ.get("LEZ_LANE_MAKER_WALLET", "maker-munich-01")
TAKER_WALLET = os.environ.get("LEZ_LANE_TAKER_WALLET", "taker-zurich-01")
BTC_CLI = ["docker", "exec", f"{PREFIX}-bitcoin-core", "bitcoin-cli",
           "-conf=/run-config/bitcoin.conf", "-datadir=/var/lib/bitcoin"]
# The chains are another host's, reached only over their RPC ports.
CHAINS_RPC_ONLY = os.environ.get("LEZ_CHAINS_RPC_ONLY") == "1"
BTC_RPC_URL = os.environ.get("LEZ_E2E_BTC_RPC_URL", "http://127.0.0.1:18443/")
BTC_RPC_COOKIE = pathlib.Path(os.environ.get("LEZ_BTC_RPC_COOKIE_FILE") or DEPLOY_ROOT / "runtime/secrets/btc-rpc-cookie")
MINER_ADDRESS = "bcrt1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqc8gma6"
TERMINAL = {"completed", "refunded", "attention_required"}


class Failure(Exception):
    """A scenario assertion failed."""


class NotExercised(Failure):
    """The scenario could not produce the situation it tests (a race it
    provokes went the other way); nothing was found wrong. The process exits
    with NOT_EXERCISED_EXIT so a runner can try the scenario again."""


NOT_EXERCISED_EXIT = 98


def runtime_child(root: pathlib.Path, name: str) -> pathlib.Path:
    """`root / name` for a name read back from a file or the environment.

    The name must be one plain path component (not empty, `.` or `..`, no
    separator or NUL), and the joined path must stay directly under `root`.
    """
    if (not name or name in {".", ".."} or "/" in name or "\\" in name or "\0" in name
            or pathlib.PurePath(name).parts != (name,)):
        raise Failure(f"{name!r} is not a single path component")
    path = root / name
    base = os.path.abspath(root)
    if os.path.dirname(os.path.abspath(path)) != base:
        raise Failure(f"{name!r} leaves {root}")
    return path


def configured_file(variable: str) -> pathlib.Path:
    """The file an environment variable names; a path that walks the tree
    with `..` or holds a NUL is refused."""
    value = os.environ[variable]
    if "\0" in value or ".." in pathlib.PurePath(value).parts:
        raise Failure(f"{variable} must not walk the tree: {value!r}")
    return pathlib.Path(value)


NOT_EXERCISED: list[str] = []


def log(message: str) -> None:
    print(f"[{time.strftime('%H:%M:%S')}] {message}", flush=True)


def rpc(role: str, method: str, params: object, timeout: int = 300) -> dict:
    """One owner-RPC call; returns the full JSON-RPC envelope."""
    if role == "taker" and TAKER_CLI:
        return taker_cli_rpc(method, params)
    if role == "maker" and MAKER_CLI:
        return maker_cli_rpc(method, params)
    container, socket = NODES[role]
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": [params]})
    # No -i: curl takes the body from --data and never reads stdin, while the
    # attached stream leaves `docker exec` waiting on a stdin that the detached
    # runner never closes. The curl inside the container has long exited by
    # then, so --max-time does not bound the wait and the scenario hangs until
    # its own timeout. Every other exec here already runs without -i.
    via = ["docker", "exec", container]
    if NATIVE_RUN_ROOT:
        via, socket = [], str(pathlib.Path(NATIVE_RUN_ROOT) / role / "node.sock")
    result = subprocess.run(
        [*via, "curl", "-sS", "--max-time", str(timeout), "--unix-socket", socket,
         "-H", "content-type: application/json", "--data", body, "http://localhost/"],
        capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0 or not result.stdout.strip():
        return {"error": {"code": -1, "message": f"transport: {result.stderr.strip()[:200]}"}}
    return json.loads(result.stdout)


def call(role: str, method: str, params: object, timeout: int = 300) -> dict:
    reply = rpc(role, method, params, timeout)
    if "error" in reply:
        raise Failure(f"{role} {method} failed: {json.dumps(reply['error'])[:300]}")
    return reply["result"]


def expect_error(label: str, role: str, method: str, params: object, category: str | None = None) -> None:
    reply = rpc(role, method, params)
    if "error" not in reply:
        raise Failure(f"{label}: expected an error, got {json.dumps(reply.get('result'))[:200]}")
    error = reply["error"]
    got = (error.get("data") or {}).get("category") if isinstance(error.get("data"), dict) else None
    if category and got != category:
        raise Failure(f"{label}: expected category {category}, got {json.dumps(error)[:200]}")
    log(f"  rejected as expected: {label} ({got or error.get('message')})")


def bitcoin_rpc_argument(text: str) -> object:
    # bitcoin-cli's own reading of an argument: JSON when it parses, else a string.
    try:
        return json.loads(text)
    except ValueError:
        return text


def bitcoin_rpc(*command: str) -> object:
    """A `bitcoin-cli [-rpcwallet=<w>] [-named] <method> <args>` call as JSON-RPC
    to Bitcoin Core (LEZ_CHAINS_RPC_ONLY)."""
    wallet, named, rest = None, False, list(command)
    while rest and rest[0].startswith("-"):
        option = rest.pop(0)
        if option.startswith("-rpcwallet="):
            wallet = option.split("=", 1)[1]
        elif option == "-named":
            named = True
        else:
            raise Failure(f"bitcoin-cli option {option} has no JSON-RPC equivalent here")
    if not rest:
        raise Failure("bitcoin-cli without a method")
    method, arguments = rest[0], rest[1:]
    params: object = ({key: bitcoin_rpc_argument(value) for key, value in (a.split("=", 1) for a in arguments)}
                      if named else [bitcoin_rpc_argument(a) for a in arguments])
    url = BTC_RPC_URL.rstrip("/") + "/" + (f"wallet/{wallet}" if wallet else "")
    body = json.dumps({"jsonrpc": "1.0", "id": "node-e2e", "method": method, "params": params}).encode()
    request = urllib.request.Request(url, body, {"content-type": "application/json"})
    request.add_unredirected_header(
        "Authorization", "Basic " + base64.b64encode(BTC_RPC_COOKIE.read_text().strip().encode()).decode())
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            reply = json.loads(response.read())
    except urllib.error.HTTPError as error:
        reply = json.loads(error.read() or b"{}")
    except (OSError, ValueError) as error:
        raise Failure(f"bitcoin-cli {method} failed: {error}") from error
    if reply.get("error"):
        raise Failure(f"bitcoin-cli {method} failed: {json.dumps(reply['error'])[:200]}")
    return reply.get("result")


def bitcoin(*command: str) -> object:
    if CHAINS_RPC_ONLY:
        return bitcoin_rpc(*command)
    result = subprocess.run(BTC_CLI + list(command), capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise Failure(f"bitcoin-cli {command[0]} failed: {result.stderr.strip()[:200]}")
    text = result.stdout.strip()
    try:
        return json.loads(text)
    except ValueError:
        return text


def mine(blocks: int) -> None:
    bitcoin("generatetoaddress", str(blocks), MINER_ADDRESS)


def docker(*command: str) -> None:
    if CHAINS_RPC_ONLY and command[-1].startswith(f"{PREFIX}-") and not command[-1].endswith(("-maker-node", "-taker-node")):
        raise Failure(f"docker {' '.join(command)}: this scenario stops or starts a chain's container, "
                      "and LEZ_CHAINS_RPC_ONLY says the chains are not containers here")
    subprocess.run(["docker", *command], check=True, capture_output=True)


# ---- a Node's container, or a native Node on this host --------------------------

def native_pid(role: str) -> int | None:
    """The native role Node's pid: the process serving its owner socket."""
    socket = str(pathlib.Path(NATIVE_RUN_ROOT) / role / "node.sock")
    found = subprocess.run(["pgrep", "-f", "--", f"--socket {socket}"], capture_output=True, text=True, check=False).stdout.split()
    return int(found[0]) if found else None


def native_bin(role: str) -> str:
    """The installed role package's bin/, where the running native Node was started from."""
    pid = native_pid(role)
    if pid is None:
        raise Failure(f"no native {role} Node runs (socket {NATIVE_RUN_ROOT}/{role}/node.sock)")
    # Linux: `comm` is the bare, truncated name; the executable is /proc/<pid>/exe.
    # macOS has no /proc, and its `comm` is the full path.
    exe = pathlib.Path(f"/proc/{pid}/exe")
    if exe.exists():
        return str(pathlib.Path(os.readlink(exe)).parent)
    program = subprocess.run(["ps", "-o", "comm=", "-p", str(pid)], capture_output=True, text=True, check=False).stdout.strip()
    return str(pathlib.Path(program).parent)


def node_path(role: str, text: str) -> str:
    """A path (or a script naming paths) as the role's Node sees it: the
    container's own for a container, the native layout for a native Node."""
    if not NATIVE_RUN_ROOT:
        return text
    for other in ("maker", "taker"):
        text = text.replace(f"/run/lez/{other}/node.log", NATIVE_FILES[other]["log"])
    text = text.replace("/var/lib/lez/zec", str(NATIVE_HOME / "zec"))
    for other in ("maker", "taker"):
        text = text.replace(f"/var/lib/lez/{other}", str(NATIVE_HOME / other))
    text = text.replace("/run/lez/", f"{NATIVE_RUN_ROOT.rstrip('/')}/")
    if "/usr/local/bin/" in text:
        text = text.replace("/usr/local/bin/", f"{native_bin(role)}/")
    return text


def node_command(role: str, argv: list[str]) -> list[str]:
    """`argv` run where the role's Node runs: `docker exec` into its container,
    or on this host (paths translated) beside a native Node."""
    if not NATIVE_RUN_ROOT:
        return ["docker", "exec", NODES[role][0], *argv]
    return [node_path(role, part) for part in argv]


def node_command_stdin(role: str, argv: list[str]) -> list[str]:
    """node_command for a command that reads the caller's stdin (`input=`):
    `docker exec` passes stdin on only with -i, and without it the command
    reads an empty stdin."""
    command = node_command(role, argv)
    return [*command[:2], "-i", *command[2:]] if not NATIVE_RUN_ROOT else command


def node_run(role: str, *argv: str) -> None:
    """`argv` where the role's Node runs (node_command); fails on a non-zero exit."""
    subprocess.run(node_command(role, list(argv)), check=True, capture_output=True)


def node_stop(role: str) -> None:
    """Take the role's Node down: its container stopped, or a native Node held
    down by its supervisor (the hold file) and ended."""
    if not NATIVE_RUN_ROOT:
        docker("stop", NODES[role][0])
        return
    pathlib.Path(NATIVE_FILES[role]["hold"]).touch()
    pid = native_pid(role)
    if pid is not None:
        os.kill(pid, 15)
    deadline = time.time() + 30
    while native_pid(role) is not None and time.time() < deadline:
        time.sleep(0.5)
    if native_pid(role) is not None:
        raise Failure(f"the native {role} Node did not stop")


def node_start(role: str, check: bool = True) -> None:
    """Bring the role's Node back (its container started, or a native Node's hold released)."""
    if not NATIVE_RUN_ROOT:
        if check:
            docker("start", NODES[role][0])
        else:
            subprocess.run(["docker", "start", NODES[role][0]], check=False, capture_output=True)
        return
    pathlib.Path(NATIVE_FILES[role]["hold"]).unlink(missing_ok=True)


def node_restart(role: str) -> None:
    """Restart the role's Node: its container, or a native Node ended and
    started again by its supervisor; waits until the new Node runs."""
    if not NATIVE_RUN_ROOT:
        docker("restart", NODES[role][0])
        return
    old = native_pid(role)
    if old is not None:
        os.kill(old, 15)
    deadline = time.time() + 60
    while time.time() < deadline:
        new = native_pid(role)
        if new is not None and new != old:
            return
        time.sleep(0.5)
    raise Failure(f"the native {role} Node did not start again")


class LogClock:
    """A native Node's log file has no timestamps: what `docker logs --since`
    gives a container is read here from the file's size at that moment,
    sampled twice a second while the harness runs."""

    def __init__(self) -> None:
        self.samples: dict[str, list[tuple[float, int]]] = {"maker": [], "taker": []}
        self.started = False

    def start(self) -> None:
        if self.started:
            return
        self.started = True
        threading.Thread(target=self.sample, daemon=True).start()

    def sample(self) -> None:
        while True:
            for role, samples in self.samples.items():
                try:
                    samples.append((time.time(), os.path.getsize(NATIVE_FILES[role]["log"])))
                except OSError:
                    pass
            time.sleep(0.5)

    def offset(self, role: str, since: str) -> int:
        if since.endswith("s") and since[:-1].isdigit():
            moment = time.time() - int(since[:-1])
        else:
            moment = datetime.datetime.fromisoformat(since.replace("Z", "+00:00")).timestamp()
        before = [size for when, size in self.samples[role] if when <= moment]
        return before[-1] if before else 0


LOG_CLOCK = LogClock()


def node_log_since(role: str, since: str) -> str:
    """The role Node's output since `since` (RFC 3339, or `<n>s`)."""
    if not NATIVE_RUN_ROOT:
        read = subprocess.run(["docker", "logs", "--since", since, NODES[role][0]], capture_output=True,
                              text=True, check=False, stdin=subprocess.DEVNULL)
        return read.stdout + read.stderr
    path = NATIVE_FILES[role]["log"]
    offset = LOG_CLOCK.offset(role, since)
    with open(path, "rb") as handle:
        if offset > os.path.getsize(path):
            offset = 0
        handle.seek(offset)
        return handle.read().decode(errors="replace")


def wait_healthy(role: str, timeout: int = 180) -> None:
    container, _ = NODES[role]
    deadline = time.time() + timeout
    if NATIVE_RUN_ROOT:
        # A native Node has no container health check: ask the Node itself, as
        # the check does (lez-runtime-healthcheck uds ... <role>_health).
        method, params = HEALTH[role]
        while time.time() < deadline:
            if (rpc(role, method, params, timeout=10).get("result") or {}).get("ready") is True:
                return
            time.sleep(3)
        raise Failure(f"the native {role} Node did not report ready within {timeout}s")
    while time.time() < deadline:
        status = subprocess.run(["docker", "inspect", container, "--format", "{{.State.Health.Status}}"],
                                capture_output=True, text=True, check=False).stdout.strip()
        if status == "healthy":
            return
        time.sleep(3)
    raise Failure(f"{container} did not become healthy within {timeout}s")


def timing_profile() -> dict:
    values = {}
    for line in (RUNTIME / "runtime.env").read_text().splitlines():
        if line.startswith(("LEZ_TIMING_PROFILE=", "LEZ_BTC_", "LEZ_LEZ_", "MINE_INTERVAL=", "LEZ_MAKER_ACTOR_",
                            "LEZ_TAKER_OBSERVER_")):
            key, _, value = line.partition("=")
            values[key] = value
    return values


def profile_seconds(profile: dict, key: str, default: int) -> int:
    """A profile's number of seconds; an empty value is the Node's default."""
    value = profile.get(key, "")
    return int(value) if value.strip().isdigit() else default


def maker_attention_seconds(profile: dict) -> int:
    """How long the Maker must be watched for it to have looked several times
    over: five rounds of its actor's requeue plus failure backoff (gen-config.sh:
    2 + 10 s on the devnet's profiles; the Node's 5 + 30 s on `local`), and never
    less than the 90 s the scenarios have always held."""
    rounds = (profile_seconds(profile, "LEZ_MAKER_ACTOR_REQUEUE_SECONDS", 5)
              + profile_seconds(profile, "LEZ_MAKER_ACTOR_FAILURE_BACKOFF_SECONDS", 30))
    return max(90, 5 * rounds)


# ---- what a wait saw (#103 item 12) -----------------------------------------------
# A wait that times out says what it waited for and what it saw last, and a long
# wait leaves a trail a reader can hold against the chain: each wait loop logs its
# state when it changes and at least every WAIT_LOG_SECONDS while it does not,
# every line with LEZ's finalized height and the sequencer's tip. A frozen chain
# then reads as finality standing still beside a moving tip, and a slow Node as a
# state that does not move while finality does.
WAIT_LOG_SECONDS = 60


def lez_rpc_number(url: str, method: str) -> int | None:
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": []}).encode()
    request = urllib.request.Request(url, data=body, headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return int(json.load(response)["result"])
    except (OSError, ValueError, KeyError, TypeError):
        return None


def lez_chain_reading() -> dict:
    """LEZ's finalized height and the sequencer's tip as the host sees them: the
    finality heartbeat's status when it is fresh (it reads both every tick), else
    the stack's published indexer and sequencer ports. Never through a Node's
    loopback forwarder, which a scenario may have cut, and it never raises: a
    reading that failed is logged as `?`."""
    status = heartbeat_status()
    if status is not None:
        return {"finalized": status.get("finalized"), "tip": status.get("tip"), "source": "heartbeat"}
    return {"finalized": lez_rpc_number(STACK_INDEXER_URL, "getLastFinalizedBlockId"),
            "tip": lez_rpc_number(STACK_SEQUENCER_URL, "getLastBlockId"), "source": "rpc"}


def format_chain(reading: dict) -> str:
    finalized, tip = reading.get("finalized"), reading.get("tip")
    lag = f" ({tip - finalized} unfinalized)" if isinstance(finalized, int) and isinstance(tip, int) else ""
    return (f"LEZ finalized {'?' if finalized is None else finalized}, "
            f"tip {'?' if tip is None else tip}{lag} [{reading.get('source', '?')}]")


def format_wait_line(what: str, state: str, waited: float, reading: dict) -> str:
    return f"  [{int(waited)} s] waiting for {what}: {state} | {format_chain(reading)}"


def timeout_message(what: str, timeout: float, state: str, reading: dict) -> str:
    return f"timed out after {int(timeout)} s waiting for {what}; last seen: {state}; {format_chain(reading)}"


class Wait:
    """One wait loop's evidence and deadline:

        wait = Wait("the Maker's refund", timeout)
        while wait.running():
            wait.note(phase, lambda: f"maker {phase} | taker {state}")
            ...
        raise wait.failure()

    `note(key, state)` writes a line when `key` (cheap to compare) differs from
    the last one, or WAIT_LOG_SECONDS after the last line when it does not;
    `state` (a string, or a callable so that a costly detail is read only when a
    line is written) is what the line says, `str(key)` when it is left out."""

    def __init__(self, what: str, timeout: float, clock=time.time, every: float = WAIT_LOG_SECONDS):
        self.what, self.timeout, self.clock, self.every = what, timeout, clock, every
        self.started = clock()
        self.deadline = self.started + timeout
        self.key: object = None
        self.state = "nothing read yet"
        self.logged_at: float | None = None

    def running(self) -> bool:
        return self.clock() < self.deadline

    def note(self, key: object, state=None) -> bool:
        now = self.clock()
        if self.logged_at is not None and key == self.key and now - self.logged_at < self.every:
            return False
        self.key = key
        self.state = (state() if callable(state) else state) if state is not None else str(key)
        self.logged_at = now
        log(format_wait_line(self.what, self.state, now - self.started, lez_chain_reading()))
        return True

    def failure(self, kind: type[Failure] = Failure) -> Failure:
        return kind(timeout_message(self.what, self.timeout, self.state, lez_chain_reading()))


# ---- swap steps -------------------------------------------------------------------

def revision_for(method: str) -> int | None:
    for entry in call("maker", method, {}):
        route = (entry.get("value") or {}).get("route") or {}
        if route == ROUTE:
            return int(entry["revision"])
    return None


def publish_offer(stamp: str, suffix: str = "") -> str:
    request = {
        "request_id": f"e2e-route-{stamp}{suffix}",
        "configuration": {"route": ROUTE, "enabled": True, "price_source": "local",
                          "minimum_foreign_units": FOREIGN_UNITS, "maximum_foreign_units": FOREIGN_UNITS,
                          "offer_ttl_seconds": 3600},
        "price": {"route": ROUTE, "lez_units_per_lot": 1, "foreign_units_per_lot": 1000},
    }
    pair_revision, price_revision = revision_for("maker_pair_list"), revision_for("maker_local_price_list")
    if pair_revision is not None:
        request["expected_pair_revision"] = pair_revision
    if price_revision is not None:
        request["expected_price_revision"] = price_revision
    call("maker", "maker_local_route_save_v1", request)
    offer_id = f"offer-e2e-{stamp}{suffix}"
    call("maker", "maker_offer_publish", {"request_id": f"e2e-publish-{stamp}{suffix}", "offer_id": offer_id, "route": ROUTE})
    log(f"  Maker published {offer_id}")
    return offer_id


def discover(offer_id: str, timeout: int = 60) -> dict:
    deadline = time.time() + timeout
    while time.time() < deadline:
        for entry in call("taker", "taker_offer_list_v1", {"schema_version": 1, "route": ROUTE})["offers"]:
            if entry["offer"]["id"] == offer_id:
                return entry
        time.sleep(2)
    raise Failure(f"Taker did not discover {offer_id} within {timeout}s")


def take_request(offer_id: str, entry: dict, request_id: str) -> dict:
    return {"schema_version": 1, "request_id": request_id, "offer_id": offer_id, "route": ROUTE,
            "maker_identity": entry["maker_identity"], "signed_envelope_sha256": entry["signed_envelope_sha256"],
            "foreign_units": FOREIGN_UNITS, "expected_lez_units": LEZ_UNITS}


def sign_funding(required: dict) -> str:
    """A Taker Node without a Bitcoin wallet answers where to pay. The lock is
    then signed, not sent, in a wallet the Node has no access to (the Maker's,
    here only because it is the other funded wallet on the regtest node)."""
    log(f"  funding required: {required['amount_sat']} sat to {required['address']}; signing outside the Node")
    wallet = "-rpcwallet=lez-maker"
    outputs = json.dumps([{required["address"]: f"{required['amount_sat'] / 1e8:.8f}"}])
    funded = bitcoin(wallet, "walletcreatefundedpsbt", "[]", outputs, "0", json.dumps({"lockUnspents": True}))
    signed = bitcoin(wallet, "walletprocesspsbt", funded["psbt"])
    return bitcoin("finalizepsbt", signed["psbt"])["hex"]


# A take that answers dependency-unavailable is retried on this schedule. The
# cheap races it was written for (a LEZ read that overtook the moving tip, Core
# briefly busy) clear in seconds, but the Maker also answers it while it is
# still locking LEZ for an earlier swap -- it serialises that step and tells the
# Taker to come back once the lock lands, which takes minutes on a loaded host.
# Thirty seconds of retries turned that wait into a scenario failure.
TAKE_RETRY_BACKOFF = (10, 20, 40, 60, 60, 60)


def initiate(request: dict) -> dict:
    """One take, retried with the same request id so a retry replays the take
    from its durable record instead of starting another."""
    for attempt in range(len(TAKE_RETRY_BACKOFF) + 1):
        reply = rpc("taker", "taker_swap_initiate_v1", request, timeout=420)
        if "result" in reply:
            return reply["result"]
        if reply["error"].get("code") == -32018 and "funding_transaction_hex" not in request:
            request["funding_transaction_hex"] = sign_funding(reply["error"]["data"])
            continue
        if reply["error"].get("code") != -32010 or attempt == len(TAKE_RETRY_BACKOFF):
            raise Failure(f"taker taker_swap_initiate_v1 failed: {json.dumps(reply['error'])[:300]}")
        delay = TAKE_RETRY_BACKOFF[attempt]
        log(f"  take answered dependency-unavailable "
            f"({(reply['error'].get('data') or {}).get('category')}); retrying in {delay} s")
        time.sleep(delay)
    raise Failure("unreachable")


def take(offer_id: str, stamp: str, suffix: str = "") -> tuple[str, dict]:
    entry = discover(offer_id)
    request = take_request(offer_id, entry, f"e2e-take-{stamp}{suffix}")
    result = initiate(request)
    swap_id = result["swap"]["swap_id"]
    log(f"  Taker took {offer_id}: swap {swap_id[:12]} ({result['swap']['state']})")
    return swap_id, request


def taker_view(swap_id: str) -> dict:
    # The monitor answers `taker_monitor_unavailable` while the observer holds
    # the actor's state store; a few retries separate that from a real outage.
    for attempt in range(12):
        reply = rpc("taker", "taker_swap_monitor_v1", {"schema_version": 1, "swap_id": swap_id})
        if "result" in reply:
            return reply["result"].get("swap", reply["result"])
        if (reply["error"].get("data") or {}).get("category") != "taker_monitor_unavailable" or attempt == 11:
            raise Failure(f"taker taker_swap_monitor_v1 failed: {json.dumps(reply['error'])[:300]}")
        time.sleep(5)
    raise Failure("unreachable")


def maker_view(swap_id: str) -> dict:
    return call("maker", "maker_actor_monitor_v1", {"id": swap_id})


def maker_phase(swap_id: str) -> str:
    """Progress-log helper only: a stopped or unreachable Maker reads as such."""
    reply = rpc("maker", "maker_actor_monitor_v1", {"id": swap_id}, timeout=30)
    if "error" in reply:
        return "unreachable" if reply["error"].get("code") == -1 else reply["error"].get("message", "?")
    view = reply["result"]
    return ((view.get("progress") or {}).get("observation") or {}).get("phase") or view.get("schedule_state") or "?"


# Every `Phase` except `offered`, i.e. every observation the Maker can report that proves it
# has seen the Taker's lock on chain. Written as what disqualifies rather than what is allowed
# because maker_phase() falls back to the Maker's *scheduler* state when there is no
# observation yet — `leased`, `reserved`, `activated` and friends are not phases at all, and an
# allowlist of them cannot be complete. Getting that wrong fails a scenario that is working.
MAKER_OBSERVED_TAKER_LOCK = (
    "awaiting_taker_confirmations", "taker_lock_confirmed", "awaiting_maker_confirmations",
    "both_legs_locked", "taker_lock_reorged", "maker_lock_reorged", "claim_evidence_available",
    "completed", "maker_leg_refunded", "taker_leg_refunded", "refunded",
    "maker_recovery_available",
)


def maker_lock_recorded(swap_id: str) -> str | None:
    """The Maker's own record of its own lock, on whichever chain carries it in this
    direction: LEZ when the Taker sells Bitcoin, Bitcoin when the Taker sells LEZ.

    Asking the Maker for the effect, rather than reading its phase, is deliberate. A phase
    has to be compared against a list of names, and the list is the part that goes wrong:
    `maker_phase` falls back to the Maker's scheduler state when there is no observation
    yet, and `queued` and `leased` are scheduler states nobody enumerated. An effect either
    exists or it does not.
    """
    for effect in (maker_view(swap_id).get("effects") or []):
        if effect.get("kind") != "maker_lock":
            continue
        if (effect.get("chain") == "Bitcoin") == REVERSE:
            return effect.get("transaction_id")
    return None


def wait_maker_past_lock(swap_id: str, timeout: int = 600) -> str:
    """Waits until the Maker's own record shows its lock is in, which is what
    frees the one LEZ escrow slot for the next Taker-sells-BTC swap."""
    wait = Wait(f"the Maker's own lock record for {swap_id[:12]}", timeout)
    while wait.running():
        recorded = maker_lock_recorded(swap_id)
        if recorded is not None:
            return recorded
        phase = maker_phase(swap_id)
        wait.note(phase, f"maker {phase}, no maker_lock effect")
        time.sleep(3)
    raise wait.failure()


def lock(swap_id: str) -> str:
    # Locking plans and broadcasts through Bitcoin Core and the swap's sidecar; a
    # transient dependency outage (-32010) is retried, the request is idempotent.
    for attempt in range(1, 5):
        reply = rpc("taker", "taker_swap_lock_v1", {"schema_version": 1, "swap_id": swap_id}, timeout=120)
        if "result" in reply or reply.get("error", {}).get("code") != -32010 or attempt == 4:
            break
        log(f"  lock unavailable (attempt {attempt}): {json.dumps(reply['error'])[:120]}; retrying in 15s")
        time.sleep(15)
    if "error" in reply:
        raise Failure(f"taker taker_swap_lock_v1 failed: {json.dumps(reply['error'])}")
    result = reply["result"]
    log(f"  Taker locked {result.get('chain', '?')}: {result['transaction_id'][:12]} (replay={result.get('was_replay')})")
    return result["transaction_id"]


def wait_taker(swap_id: str, states: set[str], timeout: int, mine_every: int = 0, describe: str = "") -> dict:
    """Polls the Taker view until its state is in `states`; fails on any other terminal state."""
    wait = Wait(f"the Taker's {swap_id[:12]} to reach {'/'.join(sorted(states))} {describe}".rstrip(), timeout)
    next_mine = time.time() + mine_every if mine_every else None
    while wait.running():
        view = taker_view(swap_id)
        state = view["state"]
        wait.note(state, lambda: f"taker {state} (gen {view.get('progress_generation')}) | maker {maker_phase(swap_id)}")
        if state in states:
            return view
        if state in TERMINAL:
            raise Failure(f"swap {swap_id[:12]} ended in {state} while waiting for {sorted(states)} {describe}")
        if next_mine and time.time() >= next_mine:
            mine(1)
            next_mine = time.time() + mine_every
        time.sleep(3)
    raise wait.failure()


# A claim right after the Taker Node started again may be refused with the
# documented transient envelope (ADR 0143): -32010, category
# taker_action_execution_unavailable, while the swap's LEZ sidecar the Node
# respawns is not answering yet. The admission is durable; a desk presses
# again with the same request id, which replays it. After a restart the
# harness does the same, on this schedule; any other refusal stays an answer.
CLAIM_RETRY_BACKOFF = (5, 5, 10, 10, 15, 15)


def claim(swap_id: str, stamp: str, suffix: str = "", after_restart: bool = False) -> dict:
    view = wait_taker(swap_id, {"claim_available"}, timeout=1500, describe="(Maker funding)")
    request = {"schema_version": 1, "request_id": f"e2e-claim-{stamp}{suffix}", "swap_id": swap_id,
               "expected_generation": view["progress_generation"]}
    for attempt in range(len(CLAIM_RETRY_BACKOFF) + 1):
        reply = rpc("taker", "taker_swap_claim_v1", request, timeout=300)
        error = reply.get("error") or {}
        transient = (error.get("code") == -32010
                     and (error.get("data") or {}).get("category") == "taker_action_execution_unavailable")
        if "result" in reply or not (after_restart and transient) or attempt == len(CLAIM_RETRY_BACKOFF):
            break
        delay = CLAIM_RETRY_BACKOFF[attempt]
        log(f"  claim after the restart answered taker_action_execution_unavailable (attempt {attempt + 1}); "
            f"replaying it in {delay} s")
        time.sleep(delay)
    if "error" in reply:
        raise Failure(f"taker taker_swap_claim_v1 failed: {json.dumps(reply['error'])[:300]}")
    result = reply["result"]
    log(f"  Taker claimed {ROUTE['pair'] if REVERSE else 'LEZ'} (replay={result.get('was_replay')})")
    return result


def wait_completed(swap_id: str, timeout: int = 1800) -> None:
    wait_taker(swap_id, {"completed"}, timeout, describe="(Maker follow-up claim)")
    wait = Wait(f"the Maker to report {swap_id[:12]} completed and terminal", 300)
    while wait.running():
        view = maker_view(swap_id)
        phase = maker_phase(swap_id)
        if view.get("schedule_state") == "terminal" and phase == "completed":
            log(f"  both Nodes report {swap_id[:12]} completed")
            return
        wait.note((phase, view.get("schedule_state")), f"maker {phase} (schedule {view.get('schedule_state')})")
        time.sleep(3)
    raise wait.failure()


# Shapes RFP F2 asks for, checked on the real transaction rather than trusted from
# the code that built it: a cooperative claim is an ordinary Taproot key-path spend
# (one witness item, the 64-byte Schnorr signature, no script and no control block),
# and a refund is the script path (signature, script, control block).
BITCOIN_CLAIM_KINDS = ("revealing_claim", "followup_claim")
BITCOIN_REFUND_KINDS = ("maker_refund", "taker_refund")


def bitcoin_effects(swap_id: str, kinds: tuple[str, ...]) -> list[str]:
    view = taker_view(swap_id)
    return [effect["transaction_id"] for effect in (view.get("effects") or [])
            if effect.get("chain") == "Bitcoin" and effect.get("kind") in kinds]


def assert_witness_shape(transaction_id: str, items: int, label: str) -> None:
    decoded = bitcoin("getrawtransaction", transaction_id, "1")
    inputs = decoded["vin"]
    if len(inputs) != 1:
        raise Failure(f"{label} {transaction_id[:12]} spends {len(inputs)} inputs, expected one")
    witness = inputs[0].get("txinwitness") or []
    if len(witness) != items:
        raise Failure(f"{label} {transaction_id[:12]} has {len(witness)} witness items, expected {items}: {witness}")
    if items == 1 and len(witness[0]) != 128:
        raise Failure(f"{label} {transaction_id[:12]} witness item is {len(witness[0]) // 2} bytes, expected a 64-byte Schnorr signature")


def assert_cooperative_claim_is_key_path(swap_id: str) -> str:
    """F2: the cooperative claim leaves no script footprint on Bitcoin."""
    claims = bitcoin_effects(swap_id, BITCOIN_CLAIM_KINDS)
    if len(claims) != 1:
        raise Failure(f"expected one Bitcoin claim for {swap_id[:12]}, found {len(claims)}")
    assert_witness_shape(claims[0], 1, "the cooperative Bitcoin claim")
    log(f"  the Bitcoin claim {claims[0][:12]} is a Taproot key-path spend: one 64-byte signature, no script")
    return claims[0]


def assert_refund_is_script_path(swap_id: str, required: bool) -> str | None:
    """The refund is the other branch: signature, script, control block.

    Only one leg of a swap is Bitcoin, so a scenario that refunds the LEZ leg alone has
    nothing to assert here. The caller knows which it is and says so, because "no Bitcoin
    refund was recorded" must not be allowed to pass for "the refund had the right shape".
    """
    refunds = bitcoin_effects(swap_id, BITCOIN_REFUND_KINDS)
    if not refunds:
        if required:
            raise Failure(f"no Bitcoin refund was recorded for {swap_id[:12]}")
        return None
    assert_witness_shape(refunds[0], 3, "the Bitcoin refund")
    log(f"  the Bitcoin refund {refunds[0][:12]} is a script-path spend: three witness items")
    return refunds[0]


def happy_swap(stamp: str, suffix: str = "") -> str:
    offer_id = publish_offer(stamp, suffix)
    swap_id, _ = take(offer_id, stamp, suffix)
    lock(swap_id)
    claim(swap_id, stamp, suffix)
    wait_completed(swap_id)
    return swap_id


# ---- scenarios --------------------------------------------------------------------

def scenario_happy(stamp: str) -> dict:
    swap_id = happy_swap(stamp)
    return {"swap_id": swap_id, "bitcoin_claim": assert_cooperative_claim_is_key_path(swap_id)}


def scenario_replay(stamp: str) -> dict:
    offer_id = publish_offer(stamp)
    again = call("maker", "maker_offer_publish", {"request_id": f"e2e-publish-{stamp}", "offer_id": offer_id, "route": ROUTE})
    if again.get("was_replay") is not True:
        raise Failure(f"offer publication replay was not idempotent: {again}")
    entry = discover(offer_id)
    request = take_request(offer_id, entry, f"e2e-take-{stamp}")
    first = initiate(request)
    second = initiate(request)
    if second.get("was_replay") is not True or second["swap"]["swap_id"] != first["swap"]["swap_id"]:
        raise Failure(f"take replay was not idempotent: {second}")
    swap_id = first["swap"]["swap_id"]
    log(f"  take replayed for {swap_id[:12]}")
    txid = lock(swap_id)
    if lock(swap_id) != txid:
        raise Failure("lock replay broadcast a different transaction")
    view = wait_taker(swap_id, {"claim_available"}, timeout=1500)
    params = {"schema_version": 1, "request_id": f"e2e-claim-{stamp}", "swap_id": swap_id,
              "expected_generation": view["progress_generation"]}
    call("taker", "taker_swap_claim_v1", params, timeout=300)
    replay = call("taker", "taker_swap_claim_v1", params, timeout=300)
    if replay.get("was_replay") is not True:
        raise Failure(f"claim replay was not idempotent: {replay}")
    log("  claim replayed")
    wait_completed(swap_id)
    listed = [s for s in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"] if s["swap_id"] == swap_id]
    if len(listed) != 1 or listed[0]["state"] != "completed":
        raise Failure(f"swap list disagrees after replays: {listed}")
    return {"swap_id": swap_id, "lock_txid": txid}


def scenario_wrong_inputs(stamp: str) -> dict:
    offer_id = publish_offer(stamp)
    record = next(r for r in call("maker", "maker_offer_list", {}) if r["offer"]["id"] == offer_id)
    expect_error("reusing a publish request id for another offer", "maker", "maker_offer_publish",
                 {"request_id": f"e2e-publish-{stamp}", "offer_id": offer_id + "-other", "route": ROUTE})
    expect_error("withdrawing with a stale revision", "maker", "maker_offer_withdraw",
                 {"request_id": f"e2e-stale-{stamp}", "offer_id": offer_id, "expected_revision": record["revision"] + 5})
    entry = discover(offer_id)
    bad_hash = take_request(offer_id, entry, f"e2e-badhash-{stamp}")
    bad_hash["signed_envelope_sha256"] = [(b + 1) % 256 for b in entry["signed_envelope_sha256"]]
    expect_error("taking with a mismatched envelope hash", "taker", "taker_swap_initiate_v1", bad_hash)
    off_preset = take_request(offer_id, entry, f"e2e-offpreset-{stamp}")
    off_preset["foreign_units"] = FOREIGN_UNITS - 1
    expect_error("taking an off-preset amount", "taker", "taker_swap_initiate_v1", off_preset)
    wrong_quote = take_request(offer_id, entry, f"e2e-wrongquote-{stamp}")
    wrong_quote["expected_lez_units"] = LEZ_UNITS + 1
    expect_error("taking with a wrong LEZ quote", "taker", "taker_swap_initiate_v1", wrong_quote)
    expect_error("locking an unknown swap", "taker", "taker_swap_lock_v1",
                 {"schema_version": 1, "swap_id": "00" * 32}, "lock_swap_unknown")
    expect_error("claiming an unknown swap", "taker", "taker_swap_claim_v1",
                 {"schema_version": 1, "request_id": f"e2e-noswap-{stamp}", "swap_id": "00" * 32, "expected_generation": 0})
    swap_id, _ = take(offer_id, stamp)
    expect_error("claiming before the Maker funded", "taker", "taker_swap_claim_v1",
                 {"schema_version": 1, "request_id": f"e2e-early-{stamp}", "swap_id": swap_id, "expected_generation": 0})
    deadline = time.time() + 30
    while time.time() < deadline and offer_id in {e["offer"]["id"] for e in call("taker", "taker_offer_list_v1", {"schema_version": 1})["offers"]}:
        time.sleep(2)
    if offer_id in {e["offer"]["id"] for e in call("taker", "taker_offer_list_v1", {"schema_version": 1})["offers"]}:
        raise Failure("the consumed lot is still discoverable")
    expect_error("taking the consumed lot again", "taker", "taker_swap_initiate_v1",
                 take_request(offer_id, entry, f"e2e-again-{stamp}"))
    log("  consumed lot left Delivery and cannot be taken again")
    # finish the swap so the stack is left clean
    lock(swap_id)
    claim(swap_id, stamp)
    wait_completed(swap_id)
    return {"swap_id": swap_id}


def kill_node(role: str) -> dict:
    """R4: the role's container killed with SIGKILL, not stopped. The container
    is the party's Basecamp, and the Node runs in it as a child of Basecamp's
    lez_swap_node module (modules/lez-role-node/node-entrypoint.sh), so the
    kill takes Basecamp, the Node and its helpers down together, none of them
    given a chance to clean up. Asserts the container exited by the signal
    (exit code 137, not killed for memory), then starts it again."""
    container, _ = NODES[role]
    log(f"  killing {container} with SIGKILL")
    docker("kill", "--signal", "KILL", container)
    state = json.loads(subprocess.run(["docker", "inspect", container, "--format", "{{json .State}}"],
                                      capture_output=True, text=True, check=True).stdout)
    if state.get("Running") or state.get("ExitCode") != 137 or state.get("OOMKilled"):
        raise Failure(f"{container} did not exit by SIGKILL: running {state.get('Running')}, exit code "
                      f"{state.get('ExitCode')}, OOMKilled {state.get('OOMKilled')}")
    log(f"  {container} exited by SIGKILL (exit code 137, not OOM-killed); starting it again")
    docker("start", container)
    wait_healthy(role)
    return {"container": container, "exit_code": state["ExitCode"], "oom_killed": state["OOMKilled"],
            "finished_at": state.get("FinishedAt")}


def scenario_restart(stamp: str, role: str) -> dict:
    """The role's Node restarted between the lock and the claim (docker restart:
    SIGTERM); the swap completes. kill-<role> is the SIGKILL matrix (scenario_kill_walk)."""
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    container, _ = NODES[role]
    log(f"  restarting {container}")
    node_restart(role)
    wait_healthy(role)
    claim(swap_id, stamp)
    wait_completed(swap_id)
    return {"swap_id": swap_id, "restarted": container}


# ---- kill-<role> (R4): SIGKILL at every durable transition ---------------------------
# The Taker view's states between the take and a terminal state (TakerSwapStateV1),
# each a point at which kill-<role> kills the role's container, every point on a
# fresh swap that must then end completed or refunded as both Nodes and both
# chains' balances agree (assert_settled_consistently). The refund path's points
# (both legs locked while the refund times run, the Taker's refund admitted) are
# one maker-refund swap killed twice (scenario_maker_refund's kill_role).
BTC_KILL_POINTS = (
    ("taken", {"not_activated", "awaiting_first_lock"}),
    ("first lock sent", {"awaiting_first_lock"}),
    ("first lock final", {"awaiting_second_lock"}),
    ("both legs locked", {"claim_available"}),
    ("claim sent", {"claim_in_progress"}),
)


def kill_at(role: str, swap_id: str, point: str, states: set[str]) -> dict:
    """Kills the role's container (kill_node) once the Taker's view shows the
    swap at `point`; a swap already past it is not the case the point tests."""
    view = taker_view(swap_id)
    if view["state"] not in states:
        raise NotExercised(f"{swap_id[:12]} was already {view['state']} at the kill point '{point}' "
                           f"({'/'.join(sorted(states))})")
    at = {"point": point, "taker_state": view["state"], "maker_phase": maker_phase(swap_id),
          "taker_effects": [effect.get("kind") for effect in view.get("effects") or []]}
    log(f"  kill point '{point}': taker {at['taker_state']} (effects {at['taker_effects']}), maker {at['maker_phase']}")
    return {**at, **kill_node(role)}


def scenario_kill_walk(stamp: str, role: str) -> dict:
    """R4: the role's container killed with SIGKILL at each of BTC_KILL_POINTS,
    one fresh swap per point, then the refund path's two points on one
    maker-refund swap; every swap settles consistently with the balances."""
    require_fast_profile()
    walked = []
    for index, (point, states) in enumerate(BTC_KILL_POINTS):
        suffix = f"-k{index}"
        before = party_balances()
        swap_id, _ = take(publish_offer(stamp, suffix), stamp, suffix)
        killed = kill_at(role, swap_id, point, states) if point == "taken" else None
        lock(swap_id)
        if point == "first lock sent":
            killed = kill_at(role, swap_id, point, states)
        elif point in ("first lock final", "both legs locked"):
            wait_taker(swap_id, states | {"claim_available"}, timeout=1500, describe=f"(kill point {point})")
            killed = kill_at(role, swap_id, point, states)
        claim(swap_id, stamp, suffix, after_restart=killed is not None)
        if point == "claim sent":
            killed = kill_at(role, swap_id, point, states)
        view = wait_taker(swap_id, {"completed", "refunded"}, timeout=1800, describe=f"(killed at {point})")
        phase = wait_maker_terminal(swap_id, timeout=600, describe=f"(killed at {point})")
        walked.append({"swap_id": swap_id, "kill": killed, **assert_settled_consistently(before, view["state"], phase)})
    refund = scenario_maker_refund(stamp, kill_role=role)
    walked.append(refund)
    return {"role": role, "points": walked}


def scenario_survivor(stamp: str) -> dict:
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    claim(swap_id, stamp)
    wait_taker(swap_id, {"claim_in_progress", "both_legs_locked", "completed"}, timeout=600)
    log("  stopping the Taker Node right after its revealing claim")
    node_stop("taker")
    try:
        wait = Wait("the Maker to complete without the Taker", 1800)
        while wait.running():
            phase = maker_phase(swap_id)
            if phase == "completed":
                break
            wait.note(phase, f"maker {phase}, the Taker Node stopped")
            time.sleep(5)
        else:
            raise wait.failure()
    finally:
        node_start("taker")
        wait_healthy("taker")
    wait_completed(swap_id, timeout=900)
    return {"swap_id": swap_id}


# ---- late claims (#103 item 14) ------------------------------------------------------
# A revealing claim that has been sent but is not yet on chain, with the Taker Node
# stopped across it: (a) late-claim-confirms, the claim confirms while the Taker is
# down; (b) late-claim-unmined, it is never mined until the refund path is open.
# Selling LEZ the claim is the Taker's Bitcoin spend of the Maker's lock, held in the
# mempool by stopping the lane's regtest miner (the harness mines what it needs); the
# refund path is opened in (b) by mining empty blocks (generateblock with no
# transactions) at the profile's own pace (MINE_INTERVAL), so the Maker's refund
# matures no faster than the agreement's block-time bound allows. Selling Bitcoin the
# claim is the Taker's LEZ claim, and LEZ has no mempool: (a) cuts the Taker's
# indexer forwarder the moment its claim is submitted, so the Taker cannot see it
# finalize, and stops it; (b) cuts its sequencer forwarder before the claim, so the
# claim the Node admits is never included.
TAKER_CLAIM_PENDING = {"claim_in_progress"}


def taker_claim_effect(view: dict) -> dict | None:
    for effect in view.get("effects") or []:
        if effect.get("kind") == "revealing_claim":
            return effect
    return None


def wait_bitcoin_claim_in_mempool(swap_id: str, timeout: int = 120) -> str:
    """The Taker's revealing Bitcoin claim, broadcast and waiting in the mempool
    (the miner is stopped): the mempool transaction that spends the Maker's
    lock, as Core decodes it, which is also the claim the Taker's view records
    when it lists one."""
    # The Taker can be at claim_available a drive before the Maker's own view records its lock.
    recorded = Wait(f"the Maker's record of its Bitcoin lock for {swap_id[:12]}", 90)
    maker_lock = maker_lock_recorded(swap_id)
    while maker_lock is None and recorded.running():
        recorded.note("none", lambda: f"maker {maker_phase(swap_id)}, no Bitcoin lock on record yet")
        time.sleep(2)
        maker_lock = maker_lock_recorded(swap_id)
    if maker_lock is None:
        raise Failure(f"the Maker has no Bitcoin lock on record for {swap_id[:12]}")
    wait = Wait(f"the Taker's Bitcoin claim of {swap_id[:12]} (a spend of {maker_lock[:12]}) in the mempool", timeout)
    while wait.running():
        pool = bitcoin("getrawmempool")
        for txid in pool:
            spent = {vin.get("txid") for vin in bitcoin("getrawtransaction", txid, "1").get("vin", [])}
            if maker_lock in spent:
                effect = taker_claim_effect(taker_view(swap_id))
                if effect and effect.get("transaction_id") not in (None, txid):
                    raise Failure(f"the mempool spends the Maker's lock with {txid[:12]}, but the Taker records "
                                  f"its claim as {effect['transaction_id'][:12]}")
                return txid
        wait.note(len(pool), f"mempool {[t[:12] for t in pool]}, none spends {maker_lock[:12]}")
        time.sleep(2)
    raise wait.failure()


def mine_empty_block() -> str:
    """A regtest block with no transaction in it: the mempool stays as it is."""
    return bitcoin("generateblock", MINER_ADDRESS, "[]")["hash"]


def drive_to_settlement(swap_id: str, stamp: str, timeout: int) -> tuple[dict, str]:
    """Lets both Nodes finish on their own, mining one block per round and
    doing only what each party's operator is offered: the Taker's refund when
    its row offers it (with its Bitcoin refund script matured first, once), the
    Maker's being queued already. Returns the Taker's last view and the Maker's
    phase once both are terminal."""
    profile = timing_profile()
    wait = Wait(f"both Nodes to settle {swap_id[:12]}", timeout)
    matured = False
    while wait.running():
        view = taker_view(swap_id)
        maker = maker_view(swap_id)
        phase = maker_phase(swap_id)
        if view["state"] == "attention_required":
            raise Failure(f"the Taker needs attention on {swap_id[:12]}: {view.get('attention_reason')}")
        if view["state"] in {"completed", "refunded"} and maker.get("schedule_state") == "terminal":
            return view, phase
        wait.note((view["state"], view.get("available_action"), phase),
                  f"taker {view['state']} offering {view.get('available_action')} | maker {phase} "
                  f"(schedule {maker.get('schedule_state')})")
        if view.get("available_action") == "refund":
            if not REVERSE and not matured:
                mine(int(profile["LEZ_BTC_REFUND_CSV_BLOCKS"]) + 1)
                matured = True
            rpc("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": f"e2e-refund-{stamp}",
                                                 "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                timeout=300)
        mine(1)
        time.sleep(5)
    raise wait.failure()


def assert_settled_consistently(before: dict, taker_state: str, maker_phase_end: str) -> dict:
    """No funds lost or doubly taken: the balances fit a completed or a refunded
    swap, and the one the Taker's Node reports."""
    after = party_balances()
    deltas = settlement_deltas(before, after)
    outcome = classify_settlement(deltas, REVERSE)
    log("  balances: " + "; ".join(f"{role} BTC {d['btc_sat']:+d} sat, LEZ {d['lez_units']:+d}"
                                   for role, d in deltas.items()))
    if outcome is None:
        raise Failure("the balances fit neither a completed nor a refunded swap (funds lost or taken twice): "
                      f"completed: {'; '.join(settlement_problems(deltas, 'completed', REVERSE))} / "
                      f"refunded: {'; '.join(settlement_problems(deltas, 'refunded', REVERSE))}")
    if outcome != taker_state:
        raise Failure(f"the balances say {outcome} but the Taker's Node reports {taker_state}")
    expected_maker = {"completed"} if outcome == "completed" else {"refunded", "maker_leg_refunded", "taker_leg_refunded"}
    if maker_phase_end not in expected_maker:
        raise Failure(f"the balances say {outcome} but the Maker's Node ended at {maker_phase_end}")
    log(f"  settled {outcome}: both Nodes and both chains agree")
    return {"balances_before": before, "balances_after": after, "deltas": deltas, "outcome": outcome}


def stop_taker() -> None:
    log("  stopping the Taker Node")
    node_stop("taker")


def start_taker() -> None:
    node_start("taker", check=False)
    wait_healthy("taker")


def late_claim_setup(stamp: str) -> tuple[str, dict]:
    """Take, lock and wait until the Taker may claim; the balances before the take."""
    before = party_balances()
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    wait_taker(swap_id, {"claim_available"}, timeout=1500, describe="(Maker funding)")
    return swap_id, before


def send_claim(swap_id: str, stamp: str) -> dict:
    view = taker_view(swap_id)
    return rpc("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                               "swap_id": swap_id, "expected_generation": view["progress_generation"]},
               timeout=300)


def scenario_late_claim_confirms(stamp: str) -> dict:
    """#103 item 14 (a): the Taker's revealing claim is sent, the Taker Node is
    stopped before it has seen the claim confirmed, and the claim confirms
    while it is down. The Maker must complete alone from the claim on chain,
    the Taker on its restart, and both chains must show the lots traded."""
    swap_id, before = late_claim_setup(stamp)
    evidence: dict = {}
    miner_stopped = False
    try:
        if REVERSE:
            log("  stopping the miner so the Taker's Bitcoin claim waits in the mempool")
            docker("stop", MINER)
            miner_stopped = True
            reply = send_claim(swap_id, stamp)
            if "error" in reply:
                raise Failure(f"taker_swap_claim_v1 failed: {json.dumps(reply['error'])[:300]}")
            claim_txid = wait_bitcoin_claim_in_mempool(swap_id)
            stop_taker()
            if claim_txid not in bitcoin("getrawmempool"):
                raise Failure(f"the claim {claim_txid[:12]} left the mempool before the Taker was down")
            [block] = bitcoin("generatetoaddress", "1", MINER_ADDRESS)
            if claim_txid not in bitcoin("getblock", block, "1")["tx"]:
                raise Failure(f"block {block[:12]} did not include the claim {claim_txid[:12]}")
            log(f"  the claim {claim_txid[:12]} confirmed in {block[:12]} with the Taker Node down")
            docker("start", MINER)
            miner_stopped = False
            evidence = {"claim": claim_txid, "claim_block": block}
        else:
            reply = send_claim(swap_id, stamp)
            # Blind the Taker to LEZ finality the moment the claim is out, then stop it.
            cut_lez_view("taker")
            if "error" in reply:
                raise Failure(f"taker_swap_claim_v1 failed: {json.dumps(reply['error'])[:300]}")
            view = taker_view(swap_id)
            effect = taker_claim_effect(view)
            if view["state"] not in TAKER_CLAIM_PENDING or not effect or not effect.get("pending"):
                raise NotExercised(f"the Taker had already seen its LEZ claim final ({view['state']}, "
                                   f"{json.dumps(effect)[:120]}) before it could be cut off")
            claim_txid = effect["transaction_id"]
            stop_taker()
            wait = Wait(f"the Taker's LEZ claim {claim_txid[:12]} included", 120)
            while wait.running():
                included = lez_transaction_block("maker", claim_txid)
                if included is not None:
                    break
                wait.note(None, "not included yet")
                time.sleep(2)
            else:
                raise wait.failure()
            wait_lez_final_through(included, timing_profile(), "the Taker's claim")
            log(f"  the claim {claim_txid[:12]} is final in LEZ block {included} with the Taker Node down")
            evidence = {"claim": claim_txid, "claim_block": included}
        wait = Wait("the Maker to complete with the Taker down", 900)
        while wait.running():
            phase = maker_phase(swap_id)
            if phase == "completed":
                break
            wait.note(phase, f"maker {phase}, the Taker Node stopped")
            time.sleep(5)
        else:
            raise wait.failure()
        log("  the Maker completed alone from the claim on chain")
    finally:
        if miner_stopped:
            subprocess.run(["docker", "start", MINER], check=False, capture_output=True)
        if not REVERSE:
            restore_lez_view("taker")  # a no-op on a stopped container; its start brings its own forwarders
        start_taker()
    wait_completed(swap_id, timeout=900)
    settlement = assert_settlement(before, "completed", "after the late claim")
    return {"swap_id": swap_id, **evidence, **settlement}


def scenario_late_claim_unmined(stamp: str) -> dict:
    """#103 item 14 (b): the Taker's revealing claim is sent but never mined, the
    Taker Node is stopped across the claim window, and nothing includes the
    claim until the refund path is open: the claim window closed (the
    agreement's earlier refund time) and, selling LEZ, the Maker's Bitcoin
    refund script matured, reached by empty blocks at the profile's pace with
    the claim still in the mempool. What each side does meanwhile is logged
    and, selling Bitcoin, the Maker is asserted not to claim (the secret never
    left the Taker). Then the Taker starts again with its route back or the
    miner resumes, the Maker's operator asks for its refund as the desk offers
    it, and both Nodes are left to settle (the Taker's refund asked for if its
    row offers one). The swap may end either way, but the balances must fit a
    completed or a refunded swap and agree with both Nodes: no party ends with
    both lots or without its own."""
    profile = timing_profile()
    pace = profile_seconds(profile, "MINE_INTERVAL", 2)
    swap_id, before = late_claim_setup(stamp)
    terms = taker_view(swap_id)["terms"]
    window_closes = int(terms["earlier_refund_latest_unix_seconds"])
    evidence: dict = {}
    if REVERSE:
        log("  stopping the miner so the Taker's Bitcoin claim waits in the mempool")
        docker("stop", MINER)
        try:
            reply = send_claim(swap_id, stamp)
            if "error" in reply:
                raise Failure(f"taker_swap_claim_v1 failed: {json.dumps(reply['error'])[:300]}")
            claim_txid = wait_bitcoin_claim_in_mempool(swap_id)
            stop_taker()
            maker_lock = maker_lock_recorded(swap_id)
            lock_height = int(bitcoin("getblockheader", str(bitcoin("getrawtransaction", maker_lock, "1")["blockhash"]))
                              ["height"]) if maker_lock else None
            refund_height = int(terms.get("bitcoin_refund_height") or 0) or (
                lock_height + int(profile["LEZ_BTC_SECOND_LOCK_REFUND_CSV_BLOCKS"]) if lock_height else None)
            if refund_height is None:
                raise Failure("neither the terms nor the Maker's lock give the Maker's Bitcoin refund height")
            log(f"  the claim {claim_txid[:12]} waits in the mempool with the Taker down; mining empty blocks every "
                f"{pace}s until the window closes ({window_closes}) and the Maker's refund opens at height {refund_height}")
            # Each round reads Core and the Maker before it mines, so it takes longer than the pace.
            bound = max(0, window_closes - time.time()) + (refund_height - int(bitcoin("getblockcount"))) * (pace + 3) + 600
            wait = Wait("the refund path to open with the claim unmined", bound)
            while wait.running():
                height = int(bitcoin("getblockcount"))
                if time.time() >= window_closes + 30 and height >= refund_height:
                    break
                if claim_txid not in bitcoin("getrawmempool"):
                    raise Failure(f"the claim {claim_txid[:12]} left the mempool although no block took it")
                wait.note(maker_phase(swap_id), lambda: f"maker {maker_phase(swap_id)}, height {height}, "
                                                        f"claim {claim_txid[:12]} in the mempool")
                mine_empty_block()
                time.sleep(pace)
            else:
                raise wait.failure()
            log(f"  the refund path is open at height {bitcoin('getblockcount')}; the claim was never mined; "
                f"the Maker is at {maker_phase(swap_id)}")
            evidence = {"claim": claim_txid, "maker_refund_height": refund_height}
            queue_maker_refund(swap_id, stamp, evidence)
        finally:
            docker("start", MINER)
            start_taker()
    else:
        log("  cutting the Taker's sequencer forwarder so the claim it sends is never included")
        zec_cut_routes("taker", "sequencer")
        try:
            reply = send_claim(swap_id, stamp)
            view = taker_view(swap_id)
            effect = taker_claim_effect(view)
            admitted = "result" in reply or view["state"] in TAKER_CLAIM_PENDING or bool(effect)
            log(f"  claim request {'admitted' if admitted else 'refused'}: "
                f"{json.dumps(reply.get('result') or reply.get('error'))[:160]}; taker {view['state']}, "
                f"claim effect {json.dumps(effect)[:120]}")
            if not admitted:
                raise Failure("the Taker Node did not admit a claim it could not submit, so no claim was sent; "
                              "this mechanism cannot hold a LEZ claim unincluded")
            claim_txid = (effect or {}).get("transaction_id")
            stop_taker()
            wait_until(window_closes + 30, "for the claim window to close with the claim never included",
                       lambda: f"maker {maker_phase(swap_id)}"
                               + (f", claim {claim_txid[:12]} included: {lez_transaction_block('maker', claim_txid)}"
                                  if claim_txid else ""))
            if claim_txid and lez_transaction_block("maker", claim_txid) is not None:
                raise Failure(f"the claim {claim_txid[:12]} was included although the Taker's sequencer route was cut")
            phase = maker_phase(swap_id)
            if phase in {"claim_evidence_available", "completed"}:
                raise Failure(f"the Maker reached {phase} although the claim never reached the chain")
            log(f"  the claim window closed with the claim never included; the Maker is at {phase}")
            evidence = {"claim": claim_txid}
            queue_maker_refund(swap_id, stamp, evidence)
        finally:
            zec_restore_routes("taker", "sequencer")  # a no-op on a stopped container; its start brings its own
            start_taker()
    try:
        taker_view_end, maker_phase_end = drive_to_settlement(
            swap_id, stamp, timeout=3 * int(profile["LEZ_LEZ_DISCOVERY_MAX_BLOCKS"])
            + int(profile["LEZ_BTC_LATER_REFUND_SECONDS"]) + 900)
    finally:
        if REVERSE:
            note_late_bitcoin_claim(evidence)
    settlement = assert_settled_consistently(before, taker_view_end["state"], maker_phase_end)
    return {"swap_id": swap_id, **evidence, "taker_terminal_state": taker_view_end["state"],
            "maker_terminal_phase": maker_phase_end, **settlement}


def note_late_bitcoin_claim(evidence: dict) -> None:
    """Bitcoin cannot expire a claim: the one held in the mempool is mined once
    the miner resumes, after the claim window, unless the Maker's refund took
    the lock first. Mined, it spent the Maker's lock, and the Maker must take
    the secret from it to its LEZ claim before the Taker's later refund time;
    the balances then say whether it did. Recorded either way, so a failure
    names which race it ran (the first run's claim was mined in the block
    after the refund opened, and the Maker never claimed)."""
    claim = evidence.get("claim")
    if not claim:
        return
    try:
        block = bitcoin("getrawtransaction", claim, "1").get("blockhash")
    except Failure:
        block = None
    height = int(bitcoin("getblockheader", block)["height"]) if block else None
    evidence["claim_mined_at_height"] = height
    log(f"  the held claim {claim[:12]} " + (f"was mined after all, at height {height}" if height is not None
                                            else "is not on chain"))


def queue_maker_refund(swap_id: str, stamp: str, evidence: dict) -> None:
    """The Maker's operator asks for its refund once the window has closed; the
    Node may refuse (a claim it can still see, say), which is recorded."""
    if maker_view(swap_id).get("schedule_state") == "terminal":
        evidence["maker_refund_request"] = "not needed: terminal"
        return
    reply = rpc("maker", "maker_actor_refund_v1", {"request_id": f"e2e-maker-refund-{stamp}", "id": swap_id,
                                                   "expected_generation": maker_view(swap_id)["lease_generation"]})
    evidence["maker_refund_request"] = reply.get("result") or reply.get("error")
    log(f"  the Maker's refund asked for: {json.dumps(evidence['maker_refund_request'])[:200]}")


def ensure_coins(wallet: str, count: int) -> None:
    """Two concurrent swaps need two spendable coins in the wallet that locks
    Bitcoin: each funding plan locks its inputs, so a wallet with one coin can
    fund one swap at a time."""
    spendable = [u for u in bitcoin(f"-rpcwallet={wallet}", "listunspent") if float(u["amount"]) >= 0.02]
    if len(spendable) >= count:
        return
    log(f"  splitting the {wallet} wallet into {count} coins")
    for _ in range(count - len(spendable) + 1):
        address = bitcoin(f"-rpcwallet={wallet}", "getnewaddress", "", "bech32m")
        bitcoin(f"-rpcwallet={wallet}", "sendtoaddress", str(address), "0.05")
    mine(1)
    time.sleep(3)


def node_balances(role: str) -> dict:
    """What the desk shows under the account: the Node's own wallet balances."""
    if role == "maker":
        view = call("maker", "maker_wallet_balances_v1", {})
    else:
        view = call("taker", "taker_wallet_balances_v1", {"schema_version": 1})
    return {"btc_trusted_sat": (view.get("bitcoin") or {}).get("trusted_sat"),
            "lez_units": (view.get("lez") or {}).get("balance_atomic_units")}


# ---- balances on both chains (#103 items 10 and 14) ---------------------------------
# What each party holds, read from the chains rather than from the Nodes: its Node's
# Core wallet (getbalances, trusted + pending + immature, so that a coinbase maturing
# during the test moves nothing) and its LEZ account's finalized balance at the
# indexer, with the LEZ fees and fee budgets it paid added back
# (lez_settlement_balance): LEZ to the unit. A party that sends
# Bitcoin pays at most two transactions' fees in one swap (a lock and its refund,
# or a claim): BTC_FEE_TOLERANCE_SAT is two transactions of at most 400 vB at the
# lock fee cap of 25 sat/vB (LEZ_BTC_LOCK_FEE_MAX_SAT_PER_VB); a lock and its refund
# cost 4,100 sat in that run.
BTC_FEE_TOLERANCE_SAT = 20_000


def wallet_total_sat(wallet: str) -> int:
    mine = bitcoin(f"-rpcwallet={wallet}", "getbalances")["mine"]
    return sum(round(float(mine.get(kind, 0)) * 100_000_000) for kind in ("trusted", "untrusted_pending", "immature"))


def party_balances() -> dict:
    """{role: {"btc_sat", "lez_units"}} for both parties, from the chains."""
    return {role: {"btc_sat": wallet_total_sat(node_bitcoin_wallet(role)),
                   "lez_units": lez_settlement_balance(lez_owner_account(role))}
            for role in ("maker", "taker")}


def settlement_deltas(before: dict, after: dict) -> dict:
    return {role: {asset: after[role][asset] - before[role][asset] for asset in before[role]} for role in before}


def expected_settlement(outcome: str, reverse: bool, foreign_units: int, lez_units: int) -> dict:
    """The nominal deltas of a swap that ended `completed` or `refunded`, fees
    aside: completed, each party has the other's lot; refunded, its own back."""
    if outcome == "refunded":
        return {role: {"btc_sat": 0, "lez_units": 0} for role in ("maker", "taker")}
    if outcome != "completed":
        raise ValueError(outcome)
    seller = -1 if not reverse else 1  # the Taker's Bitcoin: it sells it forward, buys it reversed
    return {"taker": {"btc_sat": seller * foreign_units, "lez_units": -seller * lez_units},
            "maker": {"btc_sat": -seller * foreign_units, "lez_units": seller * lez_units}}


def settlement_problems(deltas: dict, outcome: str, reverse: bool, foreign_units: int | None = None,
                        lez_units: int | None = None, btc_tolerance: int = BTC_FEE_TOLERANCE_SAT) -> list[str]:
    """What in `deltas` does not fit `outcome`: LEZ to the unit; Bitcoin up to
    the nominal and at most btc_tolerance below it for a party that sent a
    Bitcoin transaction (the one that locked Bitcoin, and in a completed swap
    the one that claimed it), to the satoshi for the other."""
    expected = expected_settlement(outcome, reverse, FOREIGN_UNITS if foreign_units is None else foreign_units,
                                   LEZ_UNITS if lez_units is None else lez_units)
    locker = "maker" if reverse else "taker"
    problems = []
    for role in ("maker", "taker"):
        got, want = deltas[role], expected[role]
        if got["lez_units"] != want["lez_units"]:
            problems.append(f"{role} LEZ {got['lez_units']:+d}, expected {want['lez_units']:+d}")
        sent_bitcoin = role == locker or outcome == "completed"
        low = want["btc_sat"] - (btc_tolerance if sent_bitcoin else 0)
        if not low <= got["btc_sat"] <= want["btc_sat"]:
            problems.append(f"{role} BTC {got['btc_sat']:+d} sat, expected {want['btc_sat']:+d}"
                            + (f" less at most {btc_tolerance} sat of fees" if sent_bitcoin else " exactly"))
    return problems


def classify_settlement(deltas: dict, reverse: bool, **amounts) -> str | None:
    """`completed` or `refunded` when the deltas fit that outcome, else None:
    a party holding both lots or neither."""
    for outcome in ("completed", "refunded"):
        if not settlement_problems(deltas, outcome, reverse, **amounts):
            return outcome
    return None


def assert_settlement(before: dict, outcome: str, label: str) -> dict:
    """Reads the balances again and fails unless they moved as `outcome` says."""
    after = party_balances()
    deltas = settlement_deltas(before, after)
    problems = settlement_problems(deltas, outcome, REVERSE)
    log(f"  balances {label}: " + "; ".join(f"{role} BTC {d['btc_sat']:+d} sat, LEZ {d['lez_units']:+d}"
                                             for role, d in deltas.items()))
    if problems:
        raise Failure(f"the balances do not fit a {outcome} swap ({label}): {'; '.join(problems)}")
    return {"balances_before": before, "balances_after": after, "deltas": deltas, "outcome": outcome}


def lez_transaction_block(role: str, transaction_id: str) -> int | None:
    """The block that role's own sequencer route (its loopback forwarder to
    3040) has a LEZ transaction in, None while the sequencer has not included it.
    The sequencer serves what it has included whether or not Bedrock has
    finalized it: it is where a LEZ transaction can be seen unconfirmed."""
    if not (len(transaction_id) == 64 and all(c in "0123456789abcdef" for c in transaction_id)):
        raise Failure(f"the LEZ lock's transaction id {transaction_id!r} is not a 32-byte hex hash")
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "getTransaction", "params": [transaction_id]})
    result = subprocess.run(node_command(role, ["curl", "-sS", "-m", "10",
                             "-H", "content-type: application/json", "--data", body, "http://127.0.0.1:3040/"]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    try:
        reply = json.loads(result.stdout)
    except ValueError as error:
        raise Failure(f"the {role}'s sequencer route did not answer getTransaction: "
                      f"{result.stdout[:120]} {result.stderr[:120]}") from error
    if "error" in reply:
        raise Failure(f"the {role}'s sequencer refused getTransaction: {json.dumps(reply['error'])[:200]}")
    found = reply.get("result")
    return int(found[1]) if found else None


def lez_owner_account(role: str) -> str:
    """The LEZ account the role's Node pays from: its balance view's owner
    account, else the lane identity's (the market wallet its signer holds)."""
    if role == "maker":
        reply = rpc("maker", "maker_wallet_balances_v1", {})
    else:
        reply = rpc("taker", "taker_wallet_balances_v1", {"schema_version": 1})
    account = ((reply.get("result") or {}).get("lez") or {}).get("owner_account_base58")
    return account or json.loads((LANE_RUNTIME / "lez" / role / "identity.json").read_text())["account_id"]


def node_bitcoin_wallet(role: str) -> str:
    """The Core wallet the role's Node funds and is paid from (its balance view)."""
    if role == "maker":
        view = call("maker", "maker_wallet_balances_v1", {})
    else:
        view = call("taker", "taker_wallet_balances_v1", {"schema_version": 1})
    wallet = (view.get("bitcoin") or {}).get("wallet")
    if not wallet:
        raise Failure(f"the {role} Node names no Core wallet ({json.dumps(view.get('bitcoin'))[:120]}); "
                      "this scenario reads what that wallet spends")
    return wallet


def wallet_sends_since(wallet: str, block_hash: str) -> list[str]:
    """Transactions the Core wallet has sent since a block, in a later block or
    in the mempool: Core's own record of what left the wallet on chain. A
    funding that is only planned (inputs locked, nothing broadcast) is not one."""
    since = bitcoin(f"-rpcwallet={wallet}", "listsinceblock", block_hash, "1", "false", "true")
    return sorted({entry["txid"] for entry in since.get("transactions", []) if entry.get("category") == "send"})


def wait_lez_final_through(height: int, profile: dict, why: str) -> None:
    """Waits until the indexer has finalized `height`, so that anything
    submitted up to it can be read final; bounded by the profile's LEZ step and
    stall allowance (gen-config.sh: 20 + 40 s on the devnet)."""
    wait = Wait(f"LEZ finality to reach block {height} ({why})",
                3 * (profile_seconds(profile, "LEZ_LEZ_STEP_SECONDS", 20)
                     + profile_seconds(profile, "LEZ_LEZ_STALL_SECONDS", 40)))
    while wait.running():
        reading = lez_chain_reading()
        if isinstance(reading.get("finalized"), int) and reading["finalized"] >= height:
            return
        wait.note(reading.get("finalized"), format_chain(reading))
        time.sleep(2)
    raise wait.failure()


def scenario_early_lock_reverse(stamp: str) -> dict:
    """R1 mirrored: the Taker locks LEZ first, so the lock the Maker must not act on
    early is a LEZ one, and the lock it must not send is Bitcoin.

    What "seen but not confirmed" is on LEZ: the sequencer serves a transaction as
    soon as it includes it, and Bedrock finalizes it seconds later; a Node knows a
    LEZ lock is final only from the indexer, whose blocks are the finalized ones
    (the sidecar's observation reads its fixed finalized window there). LEZ has no
    mempool, and its finality cannot be held back without freezing the chain every
    lane shares, so the Maker is denied the finality source instead: its loopback
    forwarder to the indexer is stopped while its forwarder to the sequencer keeps
    running. The Taker's lock is then read back over the Maker's own sequencer
    route, included: the lock is in front of the Maker, and nothing it can read
    says it is final. For the profile's attention span (maker_attention_seconds)
    the Maker must not lock, which is checked three ways on every poll: its phase
    (nothing that implies an observed first leg), its own record (no maker_lock
    effect: maker_lock_recorded, not the Taker's view) and the chain (no send from
    the Maker's Core wallet since the hold began, in a block or in the mempool:
    listsinceblock). Once the view is back the Maker locks, and the same chain
    check is required to see that lock, so it cannot have been blind."""
    profile = timing_profile()
    held = maker_attention_seconds(profile)
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    wallet = node_bitcoin_wallet("maker")
    log("  cutting the Maker's indexer forwarder, its only source of LEZ finality; its sequencer forwarder stays")
    cut_lez_view("maker")
    try:
        wait_lez_view("maker", restored=False)
        start_block = str(bitcoin("getbestblockhash"))
        txid = lock(swap_id)
        wait = Wait(f"the Taker's LEZ lock {txid[:12]} on the Maker's own sequencer route", 120)
        while wait.running():
            included = lez_transaction_block("maker", txid)
            if included is not None:
                break
            wait.note(None, "not included yet")
            time.sleep(2)
        else:
            raise wait.failure()
        log(f"  the Taker's LEZ lock {txid[:12]} is in block {included} on the Maker's sequencer route, and the "
            f"Maker cannot read finality; watching it for {held}s")
        deadline = time.time() + held
        while time.time() < deadline:
            phase = maker_phase(swap_id)
            if phase in MAKER_OBSERVED_TAKER_LOCK:
                raise Failure(f"the Maker reached {phase} on a LEZ lock it could not see finalized (R1)")
            recorded = maker_lock_recorded(swap_id)
            if recorded is not None:
                raise Failure(f"the Maker recorded its Bitcoin lock {recorded[:12]} on a LEZ lock it could not see "
                              "finalized (R1)")
            sent = wallet_sends_since(wallet, start_block)
            if sent:
                raise Failure(f"the Maker's Core wallet {wallet} sent {[t[:12] for t in sent]} while it could not see "
                              "the Taker's lock finalized: a Bitcoin lock on chain or in the mempool (R1)")
            time.sleep(5)
        log(f"  for {held}s the Maker stayed at {maker_phase(swap_id)}: no maker_lock in its record, no send from "
            f"{wallet} since block {start_block[:12]} | {format_chain(lez_chain_reading())}")
    finally:
        restore_lez_view("maker")
    wait_lez_view("maker", restored=True)
    log("  the Maker can read LEZ finality again; it may now lock")
    maker_lock = wait_maker_past_lock(swap_id, timeout=900)
    sent = wallet_sends_since(wallet, start_block)
    if maker_lock not in sent:
        raise Failure(f"the Maker recorded its Bitcoin lock {maker_lock[:12]} but {wallet} shows no such send since "
                      f"{start_block[:12]} ({[t[:12] for t in sent]}): the chain check above could not have seen it")
    log(f"  the Maker's lock {maker_lock[:12]} is a send from {wallet}, so the check above was able to see one")
    claim(swap_id, stamp)
    wait_completed(swap_id)
    return {"swap_id": swap_id, "taker_lez_lock": txid, "seen_in_block": included, "held_seconds": held,
            "maker_bitcoin_lock": maker_lock, "bitcoin_claim": assert_cooperative_claim_is_key_path(swap_id)}


def scenario_early_lock(stamp: str) -> dict:
    """R1: the Maker does not lock until the Taker's lock is confirmed.

    Forward the Taker's lock is the Bitcoin one, and on regtest the harness decides when a
    transaction confirms: the miner is held so the lock sits in the mempool, below the
    agreement's required confirmations, and the Maker must sit with it. Its LEZ lock is
    checked absent in its own record (maker_lock_recorded) and on the chain (its LEZ
    account's finalized balance unchanged once finality has caught up with everything the
    sequencer had at the end of the hold). Mirrored the Taker's lock is LEZ:
    scenario_early_lock_reverse.
    """
    if REVERSE:
        return scenario_early_lock_reverse(stamp)
    profile = timing_profile()
    held = maker_attention_seconds(profile)
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    required = int(taker_view(swap_id)["terms"].get("required_bitcoin_confirmations") or 1)
    account = lez_owner_account("maker")
    balance = lez_account_balance(account)
    log("  stopping the miner so the Taker's lock stays unconfirmed")
    docker("stop", MINER)
    try:
        txid = lock(swap_id)
        confirmations = (bitcoin("getrawtransaction", txid, "1") or {}).get("confirmations", 0)
        if confirmations:
            raise Failure(f"the lock already has {confirmations} confirmations; the miner was not held")
        if txid not in bitcoin("getrawmempool"):
            raise Failure(f"the Taker's lock {txid[:12]} is not in the mempool: the Maker could not see it at all")
        log(f"  the Taker's lock {txid[:12]} is in the mempool with 0 of {required} required confirmations; "
            f"watching the Maker for {held}s")
        deadline = time.time() + held
        while time.time() < deadline:
            phase = maker_phase(swap_id)
            if phase in MAKER_OBSERVED_TAKER_LOCK:
                raise Failure(f"the Maker reached {phase} while the Taker's lock was unconfirmed")
            # Forward the Maker's lock is the LEZ one, so it is the Maker's own record that
            # has to stay empty; a Bitcoin effect filter would never match and would leave
            # this assertion always true.
            if maker_lock_recorded(swap_id) is not None:
                raise Failure("the Maker locked LEZ before the Taker's lock confirmed")
            time.sleep(5)
        # The chain: a LEZ lock submitted in the hold is final once finality has
        # passed what the sequencer had at its end; the Maker's account must not
        # have paid anything by then.
        tip = lez_chain_reading().get("tip")
        if isinstance(tip, int):
            wait_lez_final_through(tip, profile, "everything submitted during the hold")
        if lez_account_balance(account) != balance:
            raise Failure(f"the Maker's LEZ account {account[:12]} went from {balance} to "
                          f"{lez_account_balance(account)} while the Taker's lock was unconfirmed (R1)")
        log(f"  the Maker stayed at {maker_phase(swap_id)} for {held}s with the lock unconfirmed; its LEZ account "
            f"still holds {balance} | {format_chain(lez_chain_reading())}")
        mine(1)
        log("  the Taker's lock is confirmed; the Maker may now lock")
        wait_maker_past_lock(swap_id, timeout=900)
    finally:
        docker("start", MINER)
        wait_healthy("maker")
    claim(swap_id, stamp)
    wait_completed(swap_id)
    return {"swap_id": swap_id, "lock_txid": txid, "held_seconds": held, "required_confirmations": required,
            "bitcoin_claim": assert_cooperative_claim_is_key_path(swap_id)}


# The two off-chain channels of this stack (docs/architecture/deployment-components-
# and-rpcs.md, "Component map"): the Maker Node's Chat listener is a Unix socket on
# the maker_socket volume, which the Taker's Basecamp mounts at the same path, and
# Delivery is the delivery_dir volume, written by the Maker and mounted read-only by
# the Taker. Both Nodes run as uid 4713 (compose.yaml `user:`) with no capabilities.
# The cut denies the inodes themselves: the socket to mode 0000 (connect(2) needs
# write permission on it) and the directory to 0000 (no listing, no lookup), so every
# non-root process on either side of the shared volume, the Taker Node included, is
# refused by the kernel, and a fresh connect or read is impossible rather than merely
# pointed elsewhere. Chat opens one connection per call (local_rpc.rs), so a
# connection that was open at the cut is a call in flight; the cut waits for the
# Maker's last accepted connection on the socket to close and then requires that no
# connection appears again (ChatConnections). Restoring puts back the modes the Nodes
# check for (owner_socket_is_available: 0600; Delivery: 0700).
CHAT_SOCKET = "/run/lez/maker/chat.sock"
DELIVERY_DIR = "/delivery"
CHAT_SOCKET_MODE, DELIVERY_MODE = "0600", "0700"
CHAT_DRAIN_SECONDS = 60


def offchain_cut_commands(prefix: str) -> list[list[str]]:
    maker = f"{prefix}-maker-node"
    return [["docker", "exec", maker, "chmod", "0000", CHAT_SOCKET],
            ["docker", "exec", maker, "chmod", "0000", DELIVERY_DIR]]


def offchain_restore_commands(prefix: str) -> list[list[str]]:
    maker = f"{prefix}-maker-node"
    return [["docker", "exec", maker, "chmod", CHAT_SOCKET_MODE, CHAT_SOCKET],
            ["docker", "exec", maker, "chmod", DELIVERY_MODE, DELIVERY_DIR]]


# Run in the Taker's container as its Node's user: what that user can still reach.
TAKER_OFFCHAIN_PROBE = (
    "import errno, json, os, socket, sys\n"
    "chat, delivery = sys.argv[1], sys.argv[2]\n"
    "out = {}\n"
    "s = socket.socket(socket.AF_UNIX)\n"
    "s.settimeout(5)\n"
    "try:\n"
    "    s.connect(chat); out['chat'] = 'connected'\n"
    "except OSError as e:\n"
    "    out['chat'] = errno.errorcode.get(e.errno, str(e.errno))\n"
    "finally:\n"
    "    s.close()\n"
    "try:\n"
    "    os.listdir(delivery); out['delivery'] = 'readable'\n"
    "except OSError as e:\n"
    "    out['delivery'] = errno.errorcode.get(e.errno, str(e.errno))\n"
    "fds = 0\n"
    "for pid in filter(str.isdigit, os.listdir('/proc')):\n"
    "    try:\n"
    "        names = os.listdir(f'/proc/{pid}/fd')\n"
    "    except OSError:\n"
    "        continue\n"
    "    for fd in names:\n"
    "        try:\n"
    "            fds += os.readlink(f'/proc/{pid}/fd/{fd}').startswith(delivery)\n"
    "        except OSError:\n"
    "            pass\n"
    "out['delivery_fds'] = fds\n"
    "out['uid'] = os.getuid()\n"
    "print(json.dumps(out))\n"
)


def taker_offchain_probe() -> dict:
    """What the Taker's side can still do: connect to the Maker's Chat socket,
    list Delivery, and how many open file descriptors in its container point
    into Delivery. Run as the container's user, the one its Node runs as."""
    result = subprocess.run(node_command("taker", ["python3", "-c", TAKER_OFFCHAIN_PROBE,
                             CHAT_SOCKET, DELIVERY_DIR]), capture_output=True, text=True, check=False,
                            stdin=subprocess.DEVNULL)
    try:
        return json.loads(result.stdout)
    except ValueError as error:
        raise Failure(f"the Taker-side probe did not run: {result.stdout[:120]} {result.stderr[:200]}") from error


def connected_chat_sockets(proc_net_unix: str, path: str = CHAT_SOCKET) -> int:
    """Connections accepted on `path` that are still open, from a /proc/net/unix
    listing: an accepted socket carries its listener's address, and state 03 is
    connected (the listener itself is 01)."""
    count = 0
    for line in proc_net_unix.splitlines()[1:]:
        fields = line.split()
        if len(fields) >= 8 and fields[7] == path and fields[5] == "03":
            count += 1
    return count


class ChatConnections(threading.Thread):
    """Samples the Maker's open connections on its Chat socket every two seconds
    (its container's /proc/net/unix) while a cut is meant to hold, and remembers
    every sample that showed one."""

    def __init__(self) -> None:
        super().__init__(daemon=True)
        self.stopped = threading.Event()
        self.samples = 0
        self.seen: list[tuple[str, int]] = []

    def read(self) -> int | None:
        result = subprocess.run(node_command("maker", ["cat", "/proc/net/unix"]),
                                capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
        return connected_chat_sockets(result.stdout) if result.returncode == 0 else None

    def run(self) -> None:
        while not self.stopped.wait(2):
            open_now = self.read()
            if open_now is None:
                continue
            self.samples += 1
            if open_now:
                self.seen.append((time.strftime("%H:%M:%S"), open_now))

    def stop(self) -> None:
        self.stopped.set()
        self.join(timeout=30)


def wait_chat_drained() -> None:
    """A call in flight at the cut keeps its connection until it ends; waits for
    the Maker to hold none (bounded by the Chat client's call timeout)."""
    wait = Wait("the Maker's Chat connections open at the cut to close", CHAT_DRAIN_SECONDS)
    probe = ChatConnections()
    while wait.running():
        open_now = probe.read()
        if open_now == 0:
            return
        wait.note(open_now, f"{open_now} connection(s) still open on {CHAT_SOCKET}")
        time.sleep(2)
    raise wait.failure()


def health(role: str) -> dict:
    if role == "maker":
        return call("maker", "maker_health", {})
    return call("taker", "taker_health", {"schema_version": 1})


def cut_delivery_and_chat() -> ChatConnections:
    """Cuts both channels and proves the cut from both sides before anything
    else happens: the Taker's user can still connect and list beforehand (so the
    probe is not blind), is refused both afterwards with EACCES, holds no file
    descriptor in Delivery, the Maker holds no Chat connection once a call in
    flight has ended, and both Nodes report chat and delivery unavailable and
    are degraded. Returns the Chat watch, running until the restore."""
    before = taker_offchain_probe()
    if before.get("chat") != "connected" or before.get("delivery") != "readable":
        raise Failure(f"before the cut the Taker's side already cannot reach Chat or Delivery: {before}")
    for command in offchain_cut_commands(PREFIX):
        subprocess.run(command, check=True, capture_output=True, stdin=subprocess.DEVNULL)
    after = taker_offchain_probe()
    if after.get("chat") != "EACCES" or after.get("delivery") != "EACCES" or after.get("delivery_fds"):
        raise Failure(f"the cut does not hold on the Taker's side (uid {after.get('uid')}): {after}")
    log(f"  the Taker's side (uid {after['uid']}) is refused: connect {after['chat']}, list Delivery "
        f"{after['delivery']}, {after['delivery_fds']} descriptors into it")
    wait_chat_drained()
    watch = ChatConnections()
    watch.start()
    for role in ("maker", "taker"):
        wait = Wait(f"the {role} Node to report chat and delivery unavailable", 120)
        while wait.running():
            reported = health(role)
            if reported.get("chat") == "unavailable" and reported.get("delivery") == "unavailable":
                break
            wait.note((reported.get("chat"), reported.get("delivery")),
                      f"chat {reported.get('chat')}, delivery {reported.get('delivery')}")
            time.sleep(5)
        else:
            raise wait.failure()
        if not reported.get("degraded"):
            raise Failure(f"the {role} reports both dependencies unavailable but is not degraded")
    log("  both Nodes report chat and delivery unavailable, and degraded; the Maker holds no Chat connection")
    return watch


def assert_cut_held(watch: ChatConnections) -> dict:
    """At the end of what ran under the cut: the Taker's side is still refused
    and no Chat connection was seen open at any sample since the drain."""
    watch.stop()
    after = taker_offchain_probe()
    if after.get("chat") != "EACCES" or after.get("delivery") != "EACCES" or after.get("delivery_fds"):
        raise Failure(f"the cut no longer held at the end: {after}")
    if watch.seen:
        raise Failure(f"a Chat connection was open on the Maker during the cut: {watch.seen[:5]}")
    if watch.samples == 0:
        raise Failure("the Maker's /proc/net/unix could not be read during the cut; nothing shows Chat stayed unused")
    log(f"  the cut held: {watch.samples} samples of the Maker's Chat socket, none with a connection; "
        "the Taker's side still refused")
    return {"chat_samples": watch.samples, "chat_connections_seen": 0, "taker_probe_at_end": after}


def restore_delivery_and_chat() -> None:
    for command in offchain_restore_commands(PREFIX):
        subprocess.run(command, check=False, capture_output=True, stdin=subprocess.DEVNULL)


def assert_restored() -> None:
    """Both channels back: the Taker's side connects and lists again and neither
    Node is degraded."""
    probe = taker_offchain_probe()
    if probe.get("chat") != "connected" or probe.get("delivery") != "readable":
        raise Failure(f"after the restore the Taker's side still cannot reach Chat or Delivery: {probe}")
    for role in ("maker", "taker"):
        wait = Wait(f"the {role} Node to leave degraded once both dependencies returned", 120)
        while wait.running():
            reported = health(role)
            if not reported.get("degraded"):
                break
            wait.note((reported.get("chat"), reported.get("delivery")),
                      f"chat {reported.get('chat')}, delivery {reported.get('delivery')}, degraded")
            time.sleep(5)
        else:
            raise wait.failure()
    log("  both dependencies are back and neither Node is degraded")


# R2 at the later transitions: the counterparty killed while the cut holds, the
# Taker once both legs are locked (it must claim after its restart), the Maker once
# the Taker's claim is sent (it must make its follow-up claim after its restart).
OFFLINE_COUNTERPARTY = {"both legs locked": "taker", "claim sent": "maker"}


def kill_under_cut(role: str) -> dict:
    """The role's container killed (kill_node) while Chat and Delivery are cut;
    it must start again without them. A Maker started again makes a new Chat
    socket (node-entrypoint.sh removes the old one), so the cut is applied to
    that socket again once the Maker answers, and proven again from the
    Taker's side; the Chat watch samples the new container throughout."""
    killed = kill_node(role)
    if role == "maker":
        for command in offchain_cut_commands(PREFIX):
            subprocess.run(command, check=True, capture_output=True, stdin=subprocess.DEVNULL)
    return {**killed, "taker_probe_after_restart": assert_taker_side_cut()}


def assert_taker_side_cut(maker_stopped: bool = False) -> dict:
    """The Taker's side still refused both channels (taker_offchain_probe).
    With the Maker stopped its Node may have removed its Chat socket on the
    way down: no socket at all (ENOENT) is no Chat either."""
    probe = taker_offchain_probe()
    chat_refused = {"EACCES", "ENOENT"} if maker_stopped else {"EACCES"}
    if probe.get("chat") not in chat_refused or probe.get("delivery") != "EACCES" or probe.get("delivery_fds"):
        raise Failure(f"the cut does not hold on the Taker's side: {probe}")
    log(f"  the Taker's side is still refused: connect {probe['chat']}, list Delivery {probe['delivery']}")
    return probe


def start_maker_after_cut(cut: bool) -> None:
    """Starts the stopped Maker; after a cut the modes are put back as soon as
    its container runs, before its Node is waited for."""
    node_start("maker")
    if cut:
        restore_delivery_and_chat()
    wait_healthy("maker")


def scenario_offline_after_lock(stamp: str, at: str = "first lock") -> dict:
    """R2: once the first lock is on chain the swap proceeds on chain state alone.

    Both off-chain dependencies are cut at `at` (cut_delivery_and_chat: the
    kernel refuses the Taker's Node user a connect to Chat and a read of Delivery, as
    proven from the Taker's container) and stay cut until the swap is complete, while
    the Maker's open Chat connections are sampled throughout and must stay none.
    `at` is the first lock (offline-after-lock), both legs locked
    (offline-after-second-lock) or the Taker's claim sent (offline-after-claim).
    After the first lock neither Node is restarted; at the later transitions
    the counterparty is killed under the cut as well and must start without
    Chat and Delivery (OFFLINE_COUNTERPARTY, kill_under_cut).
    """
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    if at != "first lock":
        wait_taker(swap_id, {"claim_available"}, timeout=1500, describe="(Maker funding)")
    if at == "claim sent":
        claim(swap_id, stamp)
    log(f"  cutting Logos Chat and Delivery at '{at}'")
    watch = None
    killed = None
    try:
        watch = cut_delivery_and_chat()
        if at != "first lock":
            killed = kill_under_cut(OFFLINE_COUNTERPARTY[at])
        if at != "claim sent":
            claim(swap_id, stamp)
        wait_completed(swap_id)
        held = assert_cut_held(watch)
        log("  the swap completed with both off-chain dependencies cut")
    finally:
        if watch is not None:
            watch.stop()
        restore_delivery_and_chat()
    assert_restored()
    return {"swap_id": swap_id, "at": at, "cut": held, "killed": killed,
            "bitcoin_claim": assert_cooperative_claim_is_key_path(swap_id)}


def maker_cli(*arguments: str) -> object:
    """One lez-maker-cli command in the Maker's container, as the Node's owner
    (the container's user); its JSON answer."""
    result = subprocess.run(["docker", "exec", NODES["maker"][0], "lez-maker-cli", *arguments],
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"lez-maker-cli {arguments[0]} failed ({result.returncode}): {result.stderr.strip()[-300:]}")
    return json.loads(result.stdout)


def assert_cli_health(role: str, reported: dict, degraded: bool) -> dict:
    """`lez-<role>-cli health` as a script reads it (docs/cli-reference.md):
    the Node answered ready, and with `degraded` false Delivery and Chat are
    available and nothing is degraded, with it true both are unavailable and
    the Node says degraded (the command still exits 0). The Maker lists the
    scenario's route with a dependency state; the Taker names the methods it
    serves and a capability row for the scenario's pair and direction."""
    want = "unavailable" if degraded else "available"
    problems = [f"{field} {reported.get(field)!r}, expected {expected!r}" for field, expected in
                (("schema_version", 1), ("ready", True), ("degraded", degraded), ("delivery", want), ("chat", want))
                if reported.get(field) != expected or type(reported.get(field)) is not type(expected)]
    if role == "maker":
        listed = [entry.get("state") for entry in reported.get("routes") or [] if entry.get("route") == ROUTE]
        if len(listed) != 1 or listed[0] not in {"disabled", "available"}:
            problems.append(f"routes names {ROUTE} as {listed}, expected once, disabled or available")
    else:
        methods = reported.get("registered_methods") or {}
        missing = [name for name in ("health", "offer_list", "swap_list", "initiate", "monitor", "claim", "refund", "lock")
                   if methods.get(name) is not True]
        if missing:
            problems.append(f"registered_methods lacks {missing}")
        capabilities = reported.get("pair_capabilities") or []
        if not any(row.get("pair") == ROUTE["pair"] and row.get("supported_direction") == ROUTE["direction"]
                   for row in capabilities):
            problems.append(f"pair_capabilities has no row for {ROUTE}")
    if problems:
        raise Failure(f"lez-{role}-cli health is not as documented: {'; '.join(problems)}: {json.dumps(reported)[:400]}")
    log(f"  lez-{role}-cli health: ready, degraded {str(degraded).lower()}, delivery and chat {want}")
    return reported


def assert_cli_balances(role: str, read) -> dict:
    """`lez-<role>-cli balances` (`read` runs it): schema 1, the Core wallet
    and the LEZ owner account each with a state and exact integer amounts, an
    available wallet named, and the LEZ balance the one the indexer holds for
    that account (finalized state on both sides; read again for up to 30 s
    while a block lands between the two reads)."""
    deadline = time.time() + 30
    while True:
        view = read()
        bitcoin, lez = view.get("bitcoin") or {}, view.get("lez") or {}
        whole = lambda value: isinstance(value, int) and not isinstance(value, bool) and value >= 0
        problems = []
        if view.get("schema_version") != 1:
            problems.append(f"schema_version {view.get('schema_version')!r}")
        if bitcoin.get("state") not in {"available", "unavailable", "disabled"} or lez.get("state") != "available":
            problems.append(f"states bitcoin {bitcoin.get('state')!r}, lez {lez.get('state')!r}")
        if bitcoin.get("state") == "available" and not (isinstance(bitcoin.get("wallet"), str) and bitcoin["wallet"]):
            problems.append("an available Core wallet without a name")
        problems += [f"{name} {amount!r} is not a whole number" for name, amount in
                     (*((key, bitcoin.get(key)) for key in ("trusted_sat", "untrusted_pending_sat", "immature_sat")),
                      *((key, lez.get(key)) for key in ("balance_atomic_units", "nonce"))) if not whole(amount)]
        if not (isinstance(lez.get("owner_account_base58"), str) and lez["owner_account_base58"]):
            problems.append("no LEZ owner account")
        if problems:
            raise Failure(f"lez-{role}-cli balances is not as documented: {'; '.join(problems)}: {json.dumps(view)[:400]}")
        indexed = lez_account_balance(lez["owner_account_base58"])
        if indexed == lez["balance_atomic_units"]:
            break
        if time.time() >= deadline:
            raise Failure(f"lez-{role}-cli balances reads {lez['balance_atomic_units']} LEZ units for "
                          f"{lez['owner_account_base58']}, the indexer {indexed}")
        time.sleep(3)
    log(f"  lez-{role}-cli balances: Core wallet {bitcoin.get('wallet')} ({bitcoin['state']}, {bitcoin['trusted_sat']} sat "
        f"trusted), LEZ {lez['balance_atomic_units']} units as the indexer holds")
    return view


def scenario_maker_cli(stamp: str) -> dict:
    """U3/F9: the happy swap with every Maker call made by the operator CLI the
    role image ships (`docker exec <maker> lez-maker-cli`), the Taker's as
    always. The CLI has no command for maker_local_route_save_v1, which the
    other scenarios use to save the pair and its price at once, so the route is
    configured with configure-pair (disabled), set-local-price, then
    configure-pair (enabled), each against the revision `pairs` and `prices`
    list, so the test does not need an earlier test's price on its lane; then publish-offer, offers, monitor
    until the Maker reports the swap completed and terminal, and history;
    health and balances answer the documented fields (assert_cli_health,
    assert_cli_balances: the LEZ balance is the indexer's). The owner boundary: the same CLI as another user (nobody, 65534) is refused
    connecting to the Node's 0600 socket, so no request is made."""
    route = ["--pair", "bitcoin", "--direction", "taker-sells-lez" if REVERSE else "taker-sells-foreign"]
    revision = lambda records: next((["--expected-revision", str(r["revision"])] for r in records
                                     if r["value"]["route"] == ROUTE), [])
    # A route is enabled only once it has a local price, and a lane's Maker has
    # none for this route until a test saved one: disabled, priced, enabled.
    for step, enabled in (("off", "false"), ("on", "true")):
        maker_cli("configure-pair", "--request-id", f"e2e-cli-pair-{stamp}-{step}", *revision(maker_cli("pairs")), *route,
                  "--enabled", enabled, "--price-source", "local", "--minimum-foreign-units", str(FOREIGN_UNITS),
                  "--maximum-foreign-units", str(FOREIGN_UNITS), "--offer-ttl-seconds", "3600")
        if step == "off":
            maker_cli("set-local-price", "--request-id", f"e2e-cli-price-{stamp}", *revision(maker_cli("prices")), *route,
                      "--lez-units-per-lot", "1", "--foreign-units-per-lot", "1000")
    offer_id = f"offer-e2e-cli-{stamp}"
    maker_cli("publish-offer", "--request-id", f"e2e-cli-publish-{stamp}", "--offer-id", offer_id, *route)
    listed = [record for record in maker_cli("offers") if record["offer"]["id"] == offer_id]
    if len(listed) != 1 or listed[0]["offer"]["pair_configuration"]["route"] != ROUTE:
        raise Failure(f"lez-maker-cli offers does not list {offer_id} on {ROUTE}: {listed}")
    log(f"  Maker CLI configured the route, set its price and published {offer_id} ({listed[0]['status']})")
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    claim(swap_id, stamp)
    wait_taker(swap_id, {"completed"}, 1800, describe="(Maker follow-up claim)")
    wait = Wait(f"lez-maker-cli monitor to report {swap_id[:12]} completed and terminal", 300)
    while wait.running():
        view = maker_cli("monitor", "--id", swap_id)
        phase = ((view.get("progress") or {}).get("observation") or {}).get("phase") or view.get("schedule_state")
        if view.get("schedule_state") == "terminal" and phase == "completed":
            break
        wait.note((phase, view.get("schedule_state")), f"maker {phase} (schedule {view.get('schedule_state')})")
        time.sleep(3)
    else:
        raise wait.failure()
    history = [entry for entry in maker_cli("history") if entry.get("id") == swap_id]
    if [entry["phase"] for entry in history] != ["Completed"]:
        raise Failure(f"lez-maker-cli history does not list {swap_id[:12]} Completed: {history}")
    log(f"  lez-maker-cli monitor reports {swap_id[:12]} completed and terminal; history lists it Completed")
    owner_reads = {"health": assert_cli_health("maker", maker_cli("health"), degraded=False),
                   "balances": assert_cli_balances("maker", lambda: maker_cli("balances"))}
    owner_before = {"pairs": maker_cli("pairs"), "prices": maker_cli("prices"), "history": maker_cli("history")}
    denied = wrong_owner_matrix("maker", MAKER_CLI_OWNER_COMMANDS, {"stamp": stamp, "swap": swap_id, "offer": offer_id})
    # What the refused writes would have left, read back as the owner: nothing.
    owner_after = {"pairs": maker_cli("pairs"), "prices": maker_cli("prices"), "history": maker_cli("history")}
    stray = [record["offer"]["id"] for record in maker_cli("offers") if record["offer"]["id"] == f"offer-e2e-other-{stamp}"]
    if owner_after != owner_before or stray:
        raise Failure(f"a refused command left a trace in the Maker Node: offers {stray}, pairs/prices/history "
                      f"{'changed' if owner_after != owner_before else 'unchanged'}")
    log("  as the owner afterwards: no offer, pair, price or swap from the refused commands")
    return {"swap_id": swap_id, "offer_id": offer_id, "history": history, "owner_reads": owner_reads,
            "wrong_owner": denied}


# Every lez-maker-cli / lez-taker-cli command that calls its Node's owner RPC, with
# arguments the CLI accepts (placeholders from the scenario). Not in the tables, as
# they make no owner RPC: the Maker's delivery-identity (a key file only), both
# CLIs' start and stop (systemd), and the Taker's top-level monitor, claim and
# refund (the actor's own files).
MAKER_CLI_OWNER_COMMANDS = (
    ("pairs",), ("prices",), ("health",), ("quote", "--pair", "bitcoin"), ("offers",), ("history",),
    ("configure-pair", "--request-id", "e2e-other-pair-{stamp}", "--pair", "bitcoin", "--enabled", "false",
     "--minimum-foreign-units", "1", "--maximum-foreign-units", "1", "--offer-ttl-seconds", "60"),
    ("set-local-price", "--request-id", "e2e-other-price-{stamp}", "--pair", "bitcoin",
     "--lez-units-per-lot", "1", "--foreign-units-per-lot", "1"),
    ("publish-offer", "--request-id", "e2e-other-publish-{stamp}", "--offer-id", "offer-e2e-other-{stamp}",
     "--pair", "bitcoin"),
    ("withdraw-offer", "--request-id", "e2e-other-withdraw-{stamp}", "--offer-id", "{offer}", "--expected-revision", "1"),
    ("create-swap", "--id", "e2e-other-swap-{stamp}", "--pair", "bitcoin", "--confirmations", "1",
     "--maker-refund-basis", "block-height", "--maker-refund-at", "100", "--taker-refund-at", "200",
     "--earlier-refund-latest", "100", "--later-refund-earliest", "200", "--required-margin", "1"),
    ("status", "--id", "{swap}"), ("alerts", "--id", "{swap}"), ("acknowledge-alert", "--id", "{swap}", "--alert", "1"),
    ("monitor", "--id", "{swap}"),
    ("claim", "--id", "{swap}", "--request-id", "e2e-other-claim-{stamp}", "--expected-generation", "0"),
    ("refund", "--id", "{swap}", "--request-id", "e2e-other-refund-{stamp}", "--expected-generation", "0"),
    ("balances",),
)
TAKER_CLI_OWNER_COMMANDS = (
    ("health",), ("balances",), ("swap", "offers"), ("swap", "list"),
    ("swap", "take", "--request-id", "e2e-other-take-{stamp}", "--offer-id", "{offer}", "--foreign-units", "1"),
    ("swap", "monitor", "--swap-id", "{swap}"), ("swap", "lock", "--swap-id", "{swap}"),
    ("swap", "claim", "--swap-id", "{swap}", "--request-id", "e2e-other-claim-{stamp}", "--expected-generation", "0"),
    ("swap", "refund", "--swap-id", "{swap}", "--request-id", "e2e-other-refund-{stamp}", "--expected-generation", "0"),
)


def wrong_owner_matrix(role: str, commands: tuple, values: dict) -> list[dict]:
    """U3: every command of the table run as another user (nobody, 65534) in
    the role's container must fail connecting to the Node's owner socket with
    a permission error: the kernel refuses the connect, so no request reaches
    the Node. The socket's mode and owner are recorded beside the table."""
    container, socket = NODES[role]
    cli = f"lez-{role}-cli"
    mode = subprocess.run(["docker", "exec", container, "stat", "-c", "%a %U", socket],
                          capture_output=True, text=True, check=False).stdout.strip()
    rows = []
    for command in commands:
        arguments = [argument.format(**values) for argument in command]
        denied = subprocess.run(["docker", "exec", "-u", "65534", container, cli, *arguments],
                                capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
        refused = (denied.returncode != 0 and f"connect local RPC socket {socket}" in denied.stderr
                   and "Permission denied" in denied.stderr)
        rows.append({"command": " ".join(command), "exit": denied.returncode, "refused_at_socket": refused,
                     "stderr": denied.stderr.strip()[-160:]})
        if not refused:
            raise Failure(f"{cli} {' '.join(arguments)} as uid 65534 was not refused at {socket}: exit "
                          f"{denied.returncode}, {denied.stdout.strip()[:160]} {denied.stderr.strip()[-200:]}")
    log(f"  as uid 65534 all {len(rows)} owner-RPC commands of {cli} are refused connecting to {socket} ({mode})")
    return [{"socket": mode}, *rows]


def scenario_taker_cli(stamp: str) -> dict:
    """The happy swap with the Taker driven by lez-taker-cli (through_taker_cli);
    then, as the owner, `swap list` (the swap completed, the row the owner RPC
    answers), `health` and `balances` (assert_cli_health, assert_cli_balances);
    then the Taker's wrong-owner table (TAKER_CLI_OWNER_COMMANDS)."""
    summary = through_taker_cli(scenario_happy)(stamp)
    offer = next(swap.get("offer_id") for swap in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"]
                 if swap["swap_id"] == summary["swap_id"])
    swaps_before = call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"]
    listed = taker_cli("swap", "list")
    rows = [swap for swap in listed.get("swaps") or [] if swap.get("swap_id") == summary["swap_id"]]
    # what identifies the swap and its end, not the fields a later read may refresh
    facts = lambda swap: {key: swap.get(key) for key in ("swap_id", "offer_id", "route", "state", "progress_generation")}
    if listed.get("schema_version") != 1 or len(rows) != 1 or rows[0].get("state") != "completed" \
            or rows[0].get("route") != ROUTE or facts(rows[0]) not in [facts(swap) for swap in swaps_before]:
        raise Failure(f"lez-taker-cli swap list does not list {summary['swap_id'][:12]} completed on {ROUTE} as the "
                      f"owner RPC does: {json.dumps(rows)[:300]}")
    log(f"  lez-taker-cli swap list: {summary['swap_id'][:12]} completed, the owner RPC's row, among "
        f"{len(listed['swaps'])} swap(s)")
    owner_reads = {"swap_list_row": rows[0],
                   "health": assert_cli_health("taker", taker_cli("health"), degraded=False),
                   "balances": assert_cli_balances("taker", lambda: taker_cli("balances"))}
    denied = wrong_owner_matrix("taker", TAKER_CLI_OWNER_COMMANDS,
                                {"stamp": stamp, "swap": summary["swap_id"], "offer": offer})
    if call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"] != swaps_before:
        raise Failure("a refused command changed the Taker Node's swap list")
    return {**summary, "owner_reads": owner_reads, "wrong_owner": denied}


# ---- the Taker's side through its operator CLI (taker-cli) --------------------------
# With TAKER_CLI set, every owner call a scenario makes to the Taker Node is a
# `docker exec <taker> lez-taker-cli` command instead (taker_cli_rpc), so the
# scenario's Taker side is what an operator types; the Maker's is unchanged.
TAKER_CLI = False
# The CLI's reads, polled every few seconds; every other command's exit and
# duration is logged (the CLI's own timeouts: take 7 min, lock 2, claim/refund 5).
TAKER_CLI_READS = {"offers", "list", "monitor"}


def taker_cli_arguments(method: str, params: dict) -> list[str]:
    """The lez-taker-cli command for one Taker owner RPC (docs/api/README.md)."""
    if method == "taker_offer_list_v1":
        route = params.get("route")
        return ["swap", "offers"] + (["--pair", route["pair"].lower(), "--direction",
                                      "taker-sells-lez" if route["direction"] == "TakerSellsLez"
                                      else "taker-sells-foreign"] if route else [])
    if method == "taker_swap_initiate_v1":
        funding = params.get("funding_transaction_hex")
        return (["swap", "take", "--request-id", params["request_id"], "--offer-id", params["offer_id"],
                 "--foreign-units", str(params["foreign_units"])]
                + (["--funding-transaction-hex", funding] if funding else []))
    if method in ("taker_swap_monitor_v1", "taker_swap_lock_v1"):
        return ["swap", method.split("_")[2], "--swap-id", params["swap_id"]]
    if method in ("taker_swap_claim_v1", "taker_swap_refund_v1"):
        return ["swap", method.split("_")[2], "--swap-id", params["swap_id"], "--request-id", params["request_id"],
                "--expected-generation", str(params["expected_generation"])]
    if method == "taker_wallet_balances_v1":
        # the Zcash funder's outputs and the Monero role wallet are asked for by flag
        return ["balances"] + [f"--{chain}" for chain in ("zcash", "monero") if params.get(chain)]
    commands = {"taker_swap_list_v1": ["swap", "list"], "taker_health": ["health"]}
    if method not in commands:
        raise Failure(f"lez-taker-cli has no command for {method}")
    return commands[method]


def cli_reply(cli: str, result: subprocess.CompletedProcess) -> dict:
    """What one CLI command printed, as rpc() answers: its JSON as the result,
    or the `local RPC error <code>: <message> <data>` both CLIs print on
    stderr as the error (lez-maker-cli after `Error: `); anything else that
    failed (no socket, a refused argument, the CLI's own timeout) is code -1,
    as a transport failure is."""
    if result.returncode == 0:
        return {"result": json.loads(result.stdout)}
    printed = re.search(r"local RPC error (-?\d+): (.*)", result.stderr)
    if printed is None:
        return {"error": {"code": -1, "message": f"{cli}: {result.stderr.strip()[-300:]}"}}
    code, text = int(printed.group(1)), printed.group(2).strip()
    # the server's data follows the message as compact JSON
    for at in (i for i in range(len(text)) if text.startswith(" {", i)):
        try:
            return {"error": {"code": code, "message": text[:at], "data": json.loads(text[at + 1:])}}
        except ValueError:
            continue
    return {"error": {"code": code, "message": text}}


def taker_cli_rpc(method: str, params: dict) -> dict:
    """One Taker owner call through lez-taker-cli, answered as rpc() answers:
    the printed JSON as the result, or the printed `local RPC error <code>:
    <message> <data>` as the error."""
    arguments = taker_cli_arguments(method, params)
    started = time.time()
    result = subprocess.run(["docker", "exec", NODES["taker"][0], "lez-taker-cli", *arguments],
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL, timeout=600)
    if arguments[0] == "swap" and arguments[1] not in TAKER_CLI_READS:
        log(f"  lez-taker-cli {' '.join(arguments[:2])}: exit {result.returncode} after {time.time() - started:.0f} s"
            + (f": {result.stderr.strip()[-300:]}" if result.returncode else ""))
    return cli_reply("lez-taker-cli", result)


def through_taker_cli(scenario):
    """`scenario` with the Taker driven by lez-taker-cli (TAKER_CLI)."""
    def run(stamp: str) -> dict:
        global TAKER_CLI
        TAKER_CLI = True
        try:
            return scenario(stamp)
        finally:
            TAKER_CLI = False
    return run


def taker_cli(*arguments: str) -> object:
    """One lez-taker-cli command in the Taker's container, as the Node's owner
    (the container's user); its JSON answer (the words it adds for Monero rows
    go to stderr)."""
    result = subprocess.run(["docker", "exec", NODES["taker"][0], "lez-taker-cli", *arguments],
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL, timeout=600)
    if result.returncode != 0:
        raise Failure(f"lez-taker-cli {' '.join(arguments[:2])} failed ({result.returncode}): "
                      f"{result.stderr.strip()[-300:]}")
    return json.loads(result.stdout)


# ---- the Maker's side through its operator CLI (maker-cli-refund, zec-maker-cli-*) ----
# With MAKER_CLI set, every owner call a scenario makes to the Maker Node is a
# `docker exec <maker> lez-maker-cli` command instead (maker_cli_rpc), so the
# scenario's Maker side is what an operator types; the Taker's is unchanged.
MAKER_CLI = False
# The CLI's commands that change something; each one's outcome is logged.
MAKER_CLI_WRITES = {"publish-offer", "withdraw-offer", "claim", "refund"}


def maker_cli_route(route: dict) -> list[str]:
    """A route as both CLIs take it: --pair and --direction."""
    return ["--pair", route["pair"].lower(),
            "--direction", "taker-sells-lez" if route["direction"] == "TakerSellsLez" else "taker-sells-foreign"]


def maker_cli_arguments(method: str, params: dict) -> list[str]:
    """The lez-maker-cli command for one Maker owner RPC (docs/cli-reference.md).
    A method the CLI has no command for, or parameters its command cannot
    carry (a filtered list), fails the scenario instead of going around the CLI."""
    if method == "maker_offer_publish":
        return ["publish-offer", "--request-id", params["request_id"], "--offer-id", params["offer_id"],
                *maker_cli_route(params["route"])]
    if method == "maker_offer_withdraw":
        return ["withdraw-offer", "--request-id", params["request_id"], "--offer-id", params["offer_id"],
                "--expected-revision", str(params["expected_revision"])]
    if method == "maker_price_quote":
        return ["quote", *maker_cli_route(params["route"])]
    if method in ("maker_actor_monitor_v1", "swap_status"):
        return ["monitor" if method == "maker_actor_monitor_v1" else "status", "--id", params["id"]]
    if method in ("maker_actor_claim_v1", "maker_actor_refund_v1"):
        return [method.split("_")[2], "--id", params["id"], "--request-id", params["request_id"],
                "--expected-generation", str(params["expected_generation"])]
    if method == "maker_wallet_balances_v1":
        return ["balances"] + (["--zcash"] if params.get("zcash") else [])
    commands = {"maker_pair_list": ["pairs"], "maker_local_price_list": ["prices"], "maker_health": ["health"],
                "maker_offer_list": ["offers"], "swap_history": ["history"]}
    if method not in commands or params:
        raise Failure(f"lez-maker-cli has no command for {method}{' with ' + json.dumps(params) if params else ''}")
    return commands[method]


def maker_cli_reply(arguments: list[str]) -> dict:
    """One lez-maker-cli command as the Node's owner, answered as rpc() answers
    (cli_reply). The CLI waits 30 s for the Node's reply."""
    result = subprocess.run(["docker", "exec", NODES["maker"][0], "lez-maker-cli", *arguments],
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL, timeout=120)
    return cli_reply("lez-maker-cli", result)


def maker_cli_save_route(request: dict) -> dict:
    """maker_local_route_save_v1 through the CLI, which has no command for it:
    the route's policy and its price are two commands there, and a price
    needs its route saved while an enabled route needs its price. So the
    route is saved disabled (configure-pair), priced (set-local-price) and
    then saved as asked, each against the revision `pairs` and `prices` list
    at that moment, as an operator reads them. The request ids are the
    request's own with the step's name."""
    configuration, price = request["configuration"], request["price"]
    if configuration.get("price_source") != "local":
        raise Failure(f"maker_local_route_save_v1 saves a local price; got source {configuration.get('price_source')}")
    route = maker_cli_route(configuration["route"])

    def revision(command: str) -> list[str]:
        return next((["--expected-revision", str(record["revision"])] for record in maker_cli(command)
                     if record["value"]["route"] == configuration["route"]), [])

    def configure(step: str, enabled: bool) -> dict:
        return maker_cli_reply(["configure-pair", "--request-id", f"{request['request_id']}-{step}", *revision("pairs"),
                                *route, "--enabled", "true" if enabled else "false", "--price-source", "local",
                                "--minimum-foreign-units", str(configuration["minimum_foreign_units"]),
                                "--maximum-foreign-units", str(configuration["maximum_foreign_units"]),
                                "--offer-ttl-seconds", str(configuration["offer_ttl_seconds"])])

    saved = configure("pair-off", False)
    if "error" in saved:
        return saved
    priced = maker_cli_reply(["set-local-price", "--request-id", f"{request['request_id']}-price", *revision("prices"),
                              *route, "--lez-units-per-lot", str(price["lez_units_per_lot"]),
                              "--foreign-units-per-lot", str(price["foreign_units_per_lot"])])
    if "error" in priced:
        return priced
    if configuration["enabled"]:
        saved = configure("pair-on", True)
        if "error" in saved:
            return saved
    return {"result": {"pair": saved["result"], "price": priced["result"]}}


def maker_cli_rpc(method: str, params: dict) -> dict:
    """One Maker owner call through lez-maker-cli, answered as rpc() answers."""
    if method == "maker_local_route_save_v1":
        return maker_cli_save_route(params)
    arguments = maker_cli_arguments(method, params)
    started = time.time()
    reply = maker_cli_reply(arguments)
    if arguments[0] in MAKER_CLI_WRITES:
        log(f"  lez-maker-cli {arguments[0]}: {'ok' if 'result' in reply else 'refused'} after "
            f"{time.time() - started:.0f} s" + (f": {json.dumps(reply['error'])[:300]}" if "error" in reply else ""))
    return reply


def through_maker_cli(scenario):
    """`scenario` with the Maker driven by lez-maker-cli (MAKER_CLI)."""
    def run(stamp: str) -> dict:
        global MAKER_CLI
        MAKER_CLI = True
        try:
            return scenario(stamp)
        finally:
            MAKER_CLI = False
    return run


def pascal(snake: str) -> str:
    """`maker_leg_refunded` as swap_history names the phase: `MakerLegRefunded`."""
    return "".join(word.capitalize() for word in snake.split("_"))


def maker_cli_action_evidence(swap_id: str, request_id: str, action: str, phases: set[str]) -> dict:
    """What an operator reads after a manual claim or refund, with
    `lez-maker-cli monitor` and `history`: the swap's actor is terminal at one
    of `phases`, its latest owner action is this request and is `completed`
    (the attempt that ended the swap carried it), and history lists the swap
    at the same phase."""
    wait = Wait(f"lez-maker-cli monitor to report {swap_id[:12]} terminal", 900)
    while wait.running():
        view = maker_cli("monitor", "--id", swap_id)
        phase = ((view.get("progress") or {}).get("observation") or {}).get("phase")
        if view.get("schedule_state") == "terminal":
            break
        wait.note((phase, view.get("schedule_state")), f"maker {phase} (schedule {view.get('schedule_state')})")
        time.sleep(3)
    else:
        raise wait.failure()
    if phase not in phases:
        raise Failure(f"lez-maker-cli monitor reports {swap_id[:12]} terminal at {phase}, not {sorted(phases)}")
    requested = view.get("manual_action") or {}
    if (requested.get("request_id"), requested.get("action"), requested.get("state")) != (request_id, action, "completed"):
        raise Failure(f"lez-maker-cli monitor does not show the {action} request {request_id} completed: {requested}")
    history = [entry for entry in maker_cli("history") if entry.get("id") == swap_id]
    if [entry["phase"] for entry in history] != [pascal(phase)]:
        raise Failure(f"lez-maker-cli history does not list {swap_id[:12]} {pascal(phase)}: {history}")
    log(f"  lez-maker-cli monitor: {swap_id[:12]} terminal at {phase}, the {action} request {request_id} completed; "
        f"history lists it {pascal(phase)}")
    return {"phase": phase, "manual_action": requested, "history": history[0]}


MAKER_REFUNDED_PHASES = {"refunded", "maker_leg_refunded", "taker_leg_refunded"}


def scenario_maker_cli_refund(stamp: str) -> dict:
    """U3, "manual claims/refunds": maker-refund with every Maker call made by
    the operator CLI (through_maker_cli). The route is saved and the offer
    published with configure-pair, set-local-price and publish-offer, the
    Maker's refund is asked for with `lez-maker-cli refund` at the
    `lease_generation` `lez-maker-cli monitor` reads, and monitor and history
    say how it ended (maker_cli_action_evidence). Both chains' balances must
    fit a refunded swap."""
    def refund_through_the_cli(stamp: str) -> dict:
        before = party_balances()
        summary = scenario_maker_refund(stamp, request_early=True)
        swap_id = summary["swap_id"]
        read = maker_cli_action_evidence(swap_id, f"e2e-maker-refund-{stamp}", "refund", MAKER_REFUNDED_PHASES)
        settled = assert_settled_consistently(before, taker_view(swap_id)["state"], read["phase"])
        return {**summary, "maker_cli": read, **settled}
    return through_maker_cli(refund_through_the_cli)(stamp)


# The Maker's state volume holds the TEST price modules: a directory of the
# Node's user, mode 0755, as the Node's file rules ask (logos_price_source.rs).
PRICE_MODULE_DIR = "/var/lib/lez/maker/price-module"


def install_test_price_module(variant: str) -> tuple[str, str]:
    """The repository's TEST price module (crates/logos-price-c-api/tests/
    fixtures/logos_price_fixture.c), compiled as the crate's test compiles it,
    in the image the Nodes are built in, with its FIXTURE_<variant> mode ("" for
    none), written into the Maker's container. Its source revision is the
    second it is asked in (FIXTURE_REVISION_FROM_TIME): the Maker keeps the
    head of each source's quotes, also from earlier runs on the same state,
    and refuses one revision with two observations. Its path there and its sha256."""
    crate = DEPLOY_ROOT.parent / "crates/logos-price-c-api"
    name = f"lez-test-price-fixture-{variant.lower() or 'ok'}.so"
    with tempfile.TemporaryDirectory() as out:
        subprocess.run(["docker", "run", "--rm", "--user", f"{os.getuid()}:{os.getgid()}",
                        "-v", f"{crate}:/crate:ro", "-v", f"{out}:/out", "rust:1.96.0-bookworm",
                        "cc", "-shared", "-fPIC", "-std=c11", "-Wall", "-Wextra", "-Werror", "-I", "/crate/include",
                        "-DFIXTURE_REVISION_FROM_TIME", *([f"-DFIXTURE_{variant}"] if variant else []),
                        "/crate/tests/fixtures/logos_price_fixture.c", "-o", f"/out/{name}"],
                       check=True, capture_output=True, stdin=subprocess.DEVNULL)
        module = (pathlib.Path(out) / name).read_bytes()
    path = f"{PRICE_MODULE_DIR}/{name}"
    subprocess.run(["docker", "exec", "-i", NODES["maker"][0], "sh", "-c",
                    f"umask 022 && mkdir -p {PRICE_MODULE_DIR} && cat >{path}"], input=module, check=True)
    return path, hashlib.sha256(module).hexdigest()


def recreate_maker_with_price_module(module: str = "", sha256: str = "") -> None:
    """The Maker's Basecamp recreated with LEZ_LOGOS_PRICE_MODULE and
    LEZ_LOGOS_PRICE_MODULE_SHA256 (empty: the default, no price module)."""
    compose = os.environ.get("LEZ_STACK_COMPOSE_ARGS", "--env-file runtime/runtime.env").split()
    subprocess.run(["docker", "compose", *compose, "up", "-d", "--no-build", "--force-recreate", "--no-deps", "maker-node"],
                   cwd=DEPLOY_ROOT, check=True, capture_output=True, stdin=subprocess.DEVNULL,
                   env={**os.environ, "LEZ_LOGOS_PRICE_MODULE": module, "LEZ_LOGOS_PRICE_MODULE_SHA256": sha256})
    wait_healthy("maker", timeout=300)
    arguments = subprocess.run(["docker", "exec", NODES["maker"][0], "ps", "-eo", "args"],
                               capture_output=True, text=True, check=False).stdout
    node = next((line for line in arguments.splitlines() if line.split(" ", 1)[0].endswith("/lez-maker-node")), "")
    if bool(module) != (f"--logos-price-module {module} --logos-price-module-sha256 {sha256}" in node):
        raise Failure(f"the recreated Maker Node does not run with price module {module or 'none'}: {node[-400:]}")
    log(f"  Maker's Basecamp recreated with {'price module ' + module if module else 'no price module'}")


def scenario_maker_price_module(stamp: str) -> dict:
    """F8: a Maker prices a route with a Logos C-API price module, the
    repository's TEST fixture (no real Logos price module exists). The Maker
    runs it through its package's lez-logos-price-worker (LEZ_LOGOS_PRICE_MODULE
    and its sha256); configure-pair selects the logos-c-api source; quote
    answers the module's price (5 LEZ units per 2 sat, observed 5 s before its revision); two
    offers are published at it, carrying the module's sha256 as their source
    identity; the Taker takes one and the swap completes. Then the Maker runs
    the fixture's UNAVAILABLE build instead: quote and publish fail closed with
    the typed unavailable error (-32003), and the offer still out is listed
    active by the Maker and still offered to the Taker. The Maker goes back to
    no price module however the scenario ends."""
    global FOREIGN_UNITS, LEZ_UNITS
    kept_units = FOREIGN_UNITS, LEZ_UNITS
    FOREIGN_UNITS, LEZ_UNITS = 200_000, 500_000  # the fixture's 5 LEZ units per 2 sat
    route = ["--pair", "bitcoin", "--direction", "taker-sells-foreign"]
    try:
        module, module_sha256 = install_test_price_module("")
        recreate_maker_with_price_module(module, module_sha256)
        revision = next((["--expected-revision", str(r["revision"])] for r in maker_cli("pairs")
                         if r["value"]["route"] == ROUTE), [])
        maker_cli("configure-pair", "--request-id", f"e2e-price-pair-{stamp}", *revision, *route,
                  "--enabled", "true", "--price-source", "logos-c-api", "--minimum-foreign-units", str(FOREIGN_UNITS),
                  "--maximum-foreign-units", str(FOREIGN_UNITS), "--offer-ttl-seconds", "3600")
        quote = maker_cli("quote", *route)
        if (quote["price"]["lez_units_per_lot"], quote["price"]["foreign_units_per_lot"],
                quote["source_revision"] - quote["observed_at_unix_seconds"]) != (5, 2, 5):
            raise Failure(f"quote is not the module's 5/2 observed 5 s before its revision: {quote}")
        log(f"  quote through the module: {quote['price']['lez_units_per_lot']} LEZ units per "
            f"{quote['price']['foreign_units_per_lot']} sat, source revision {quote['source_revision']}")
        offers = []
        for suffix in ("taken", "kept"):
            offer_id = f"offer-e2e-price-{suffix}-{stamp}"
            maker_cli("publish-offer", "--request-id", f"e2e-price-publish-{suffix}-{stamp}", "--offer-id", offer_id, *route)
            offer = next(r for r in maker_cli("offers") if r["offer"]["id"] == offer_id)["offer"]
            identity = offer.get("price_source_identity_sha256")
            identity = bytes(identity).hex() if isinstance(identity, list) else identity
            if identity != module_sha256 or offer["price"] != quote["price"]:
                raise Failure(f"{offer_id} is not at the module's price under its identity: {offer}")
            offers.append(offer_id)
        log(f"  published {', '.join(offers)} at the module's price, source identity {module_sha256[:16]}…")
        swap_id, _ = take(offers[0], stamp)
        lock(swap_id)
        claim(swap_id, stamp)
        wait_taker(swap_id, {"completed"}, 1800, describe="(Maker follow-up claim)")
        log(f"  swap {swap_id[:12]} on the module-priced offer completed")

        unavailable, unavailable_sha256 = install_test_price_module("UNAVAILABLE")
        recreate_maker_with_price_module(unavailable, unavailable_sha256)
        refused = {"quote": rpc("maker", "maker_price_quote", {"route": ROUTE}),
                   "publish": rpc("maker", "maker_offer_publish", {"request_id": f"e2e-price-publish-down-{stamp}",
                                                                   "offer_id": f"offer-e2e-price-down-{stamp}",
                                                                   "route": ROUTE})}
        for method, reply in refused.items():
            if (reply.get("error") or {}).get("code") != -32003:
                raise Failure(f"{method} with the module unavailable is not the typed unavailable error: {reply}")
        if any(r["offer"]["id"] == f"offer-e2e-price-down-{stamp}" for r in maker_cli("offers")):
            raise Failure("the refused publish left an offer behind")
        kept = next(r for r in maker_cli("offers") if r["offer"]["id"] == offers[1])
        if kept["status"] != "active":
            raise Failure(f"{offers[1]} is no longer active with the module unavailable: {kept['status']}")
        discover(offers[1])
        log(f"  module unavailable: quote and publish answer {refused['quote']['error']['message']!r} (-32003); "
            f"{offers[1]} is still active and offered to the Taker")
        maker_cli("withdraw-offer", "--request-id", f"e2e-price-withdraw-{stamp}", "--offer-id", offers[1],
                  "--expected-revision", str(kept["revision"]))
        return {"swap_id": swap_id, "offers": offers, "module_sha256": module_sha256, "quote": quote,
                "unavailable": {"module_sha256": unavailable_sha256,
                                **{method: reply["error"] for method, reply in refused.items()}}}
    finally:
        FOREIGN_UNITS, LEZ_UNITS = kept_units
        recreate_maker_with_price_module()
        subprocess.run(["docker", "exec", NODES["maker"][0], "rm", "-rf", PRICE_MODULE_DIR], check=False)


# What the Maker answers when its price source's answer fails validation: a
# quote older than --logos-price-max-age-seconds (30 s on the devnet: the
# launcher does not set it) makes the worker exit non-zero ("quote is stale",
# crates/logos-price-c-api/src/lib.rs), which the Maker reports as
# PriceSourceError::InvalidSource (docs/price-module-guide.md, section 4).
PRICE_SOURCE_INVALID = "external price source failed validation"
PRICE_MODULE_ZEC_ROUTE = {"pair": "Zcash", "direction": "TakerSellsLez"}


def taker_lists_offer(offer_id: str, route: dict, timeout: int = 60) -> dict:
    """The Taker's authenticated offer list for `route` names `offer_id`; its row."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        for entry in call("taker", "taker_offer_list_v1", {"schema_version": 1, "route": route})["offers"]:
            if entry["offer"]["id"] == offer_id:
                return entry
        time.sleep(2)
    raise Failure(f"the Taker does not list {offer_id} on {route} within {timeout}s")


def configure_pair_arguments(request_id: str, value: dict) -> list[str]:
    """configure-pair for one pair configuration as `pairs` prints it, against
    the route's current revision."""
    revision = next((["--expected-revision", str(record["revision"])] for record in maker_cli("pairs")
                     if record["value"]["route"] == value["route"]), [])
    return ["configure-pair", "--request-id", request_id, *revision, *maker_cli_route(value["route"]),
            "--enabled", "true" if value["enabled"] else "false",
            "--price-source", "local" if value["price_source"] == "local" else "logos-c-api",
            "--minimum-foreign-units", str(value["minimum_foreign_units"]),
            "--maximum-foreign-units", str(value["maximum_foreign_units"]),
            "--offer-ttl-seconds", str(value["offer_ttl_seconds"])]


def scenario_maker_price_module_stale(stamp: str) -> dict:
    """F8, the staleness bound, and a second pair priced by the module. The
    Maker runs the repository's TEST price module (as maker-price-module
    does); configure-pair selects the logos-c-api source for the Bitcoin route
    and for Zcash TakerSellsLez; each route's quote is the module's (5 LEZ
    units per 2 foreign units, observed 5 s before its revision) and one offer
    is published on each at that price under the module's sha256, which the
    Taker lists. Then the Maker runs the fixture's STALE build, whose quote is
    61 s old, past the Node's 30 s bound: quote and publish-offer on both
    routes fail closed with -32603 "external price source failed validation",
    no offer is left by a refused publish, and the two offers already out
    stay active at their price and listed by the Taker. With the first build
    back the quote answers again. No swap is made here: maker-price-module
    completes one on a module-priced offer. The Zcash route is put back as it
    was and the Maker goes back to no price module however the scenario ends."""
    global FOREIGN_UNITS, LEZ_UNITS
    kept_units = FOREIGN_UNITS, LEZ_UNITS
    FOREIGN_UNITS, LEZ_UNITS = 200_000, 500_000  # the fixture's 5 LEZ units per 2 sat
    routes = {"bitcoin": (dict(ROUTE), FOREIGN_UNITS), "zcash": (PRICE_MODULE_ZEC_ROUTE, ZEC_FOREIGN_UNITS)}
    zcash_before = next((record["value"] for record in maker_cli("pairs")
                         if record["value"]["route"] == PRICE_MODULE_ZEC_ROUTE), None)

    def module_quote(route: dict) -> dict:
        quote = maker_cli("quote", *maker_cli_route(route))
        if (quote["price"]["lez_units_per_lot"], quote["price"]["foreign_units_per_lot"],
                quote["source_revision"] - quote["observed_at_unix_seconds"]) != (5, 2, 5):
            raise Failure(f"the quote on {route} is not the module's 5/2 observed 5 s before its revision: {quote}")
        return quote

    def record_of(offer_id: str) -> dict | None:
        return next((record for record in maker_cli("offers") if record["offer"]["id"] == offer_id), None)

    try:
        module, module_sha256 = install_test_price_module("")
        recreate_maker_with_price_module(module, module_sha256)
        offers, quotes = {}, {}
        for name, (route, units) in routes.items():
            maker_cli(*configure_pair_arguments(f"e2e-stale-pair-{name}-{stamp}", {
                "route": route, "enabled": True, "price_source": "logos_c_api", "minimum_foreign_units": units,
                "maximum_foreign_units": units, "offer_ttl_seconds": 3600}))
            quotes[name] = module_quote(route)
            offer_id = f"offer-e2e-stale-{name}-{stamp}"
            maker_cli("publish-offer", "--request-id", f"e2e-stale-publish-{name}-{stamp}", "--offer-id", offer_id,
                      *maker_cli_route(route))
            offer = record_of(offer_id)["offer"]
            identity = offer.get("price_source_identity_sha256")
            identity = bytes(identity).hex() if isinstance(identity, list) else identity
            if identity != module_sha256 or offer["price"] != quotes[name]["price"]:
                raise Failure(f"{offer_id} is not at the module's price under its identity: {offer}")
            listed = taker_lists_offer(offer_id, route)
            if listed["offer"]["price"] != quotes[name]["price"]:
                raise Failure(f"the Taker lists {offer_id} at {listed['offer']['price']}, not the module's price")
            offers[name] = offer_id
            log(f"  {route['pair']} {route['direction']}: quote 5/2 at revision {quotes[name]['source_revision']}; "
                f"{offer_id} published under identity {module_sha256[:16]}… and listed by the Taker")

        stale, stale_sha256 = install_test_price_module("STALE")
        recreate_maker_with_price_module(stale, stale_sha256)
        refused = {}
        for name, (route, _) in routes.items():
            late = f"offer-e2e-stale-{name}-late-{stamp}"
            refused[name] = {
                "quote": maker_cli_reply(["quote", *maker_cli_route(route)]),
                "publish": maker_cli_reply(["publish-offer", "--request-id", f"e2e-stale-publish-{name}-late-{stamp}",
                                            "--offer-id", late, *maker_cli_route(route)])}
            for command, reply in refused[name].items():
                error = reply.get("error") or {}
                if "result" in reply or error.get("code") != -32603 or error.get("message") != PRICE_SOURCE_INVALID:
                    raise Failure(f"{command} on {route} with a 61 s old quote did not fail closed with -32603 "
                                  f"{PRICE_SOURCE_INVALID!r}: {json.dumps(reply)[:300]}")
            if record_of(late) is not None:
                raise Failure(f"the refused publish left {late} behind")
            kept = record_of(offers[name])
            if kept["status"] != "active" or kept["offer"]["price"] != quotes[name]["price"]:
                raise Failure(f"{offers[name]} did not stay active at its price with the module stale: {kept}")
            taker_lists_offer(offers[name], route)
            log(f"  {route['pair']} {route['direction']}, the module's quote 61 s old: quote and publish-offer answer "
                f"-32603 {PRICE_SOURCE_INVALID!r}; no offer left; {offers[name]} still active and listed by the Taker")

        recreate_maker_with_price_module(module, module_sha256)
        again = module_quote(routes["bitcoin"][0])
        if again["source_revision"] <= quotes["bitcoin"]["source_revision"]:
            raise Failure(f"the quote after the stale build did not move on: revision {again['source_revision']} after "
                          f"{quotes['bitcoin']['source_revision']}")
        log(f"  the first build back: the quote answers again, revision {again['source_revision']}")
        for name, offer_id in offers.items():
            maker_cli("withdraw-offer", "--request-id", f"e2e-stale-withdraw-{name}-{stamp}", "--offer-id", offer_id,
                      "--expected-revision", str(record_of(offer_id)["revision"]))
        return {"offers": offers, "module_sha256": module_sha256, "quotes": quotes,
                "stale": {"module_sha256": stale_sha256,
                          **{name: {command: reply["error"] for command, reply in replies.items()}
                             for name, replies in refused.items()}},
                "quote_after": again}
    finally:
        FOREIGN_UNITS, LEZ_UNITS = kept_units
        recreate_maker_with_price_module()
        # The Zcash route as it was before (the Zcash scenarios save it with the
        # local source themselves); one this scenario created is left disabled.
        restored = zcash_before or {"route": PRICE_MODULE_ZEC_ROUTE, "enabled": False, "price_source": "local",
                                    "minimum_foreign_units": ZEC_FOREIGN_UNITS,
                                    "maximum_foreign_units": ZEC_FOREIGN_UNITS, "offer_ttl_seconds": 3600}
        try:
            maker_cli(*configure_pair_arguments(f"e2e-stale-pair-zcash-back-{stamp}", restored))
        except Failure as failure:
            log(f"  could not put the Zcash route back: {failure}")
        subprocess.run(["docker", "exec", NODES["maker"][0], "rm", "-rf", PRICE_MODULE_DIR], check=False)


# What the Maker's Delivery adapter answers for a directory whose mode is not
# 0700 (RunLocalDeliveryError::InsecureDirectory, crates/node-common/src/
# run_local_delivery.rs), which the cut's `chmod 0000` makes it.
DELIVERY_REFUSED_DIRECTORY = "Delivery directory must be an owner-owned non-symlink directory with mode 0700"


def publish_under_outage(stamp: str) -> dict:
    """R8, the Maker's side of the outage (docs/delivery-chat-outage.md,
    section 3): `lez-maker-cli publish-offer` under the cut fails with -32603
    and the Delivery adapter's message, after the Node has committed the offer:
    `lez-maker-cli offers` lists it active. No Taker can discover it: the
    Taker's offer list is refused as `authenticated_delivery_unavailable`."""
    request = {"request_id": f"e2e-outage-publish-{stamp}", "offer_id": f"offer-e2e-outage-{stamp}", "route": dict(ROUTE)}
    reply = maker_cli_reply(maker_cli_arguments("maker_offer_publish", request))
    error = reply.get("error") or {}
    if "result" in reply or error.get("code") != -32603 or error.get("message") != DELIVERY_REFUSED_DIRECTORY:
        raise Failure(f"publish-offer under the outage did not fail with -32603 and the Delivery adapter's message: "
                      f"{json.dumps(reply)[:300]}")
    recorded = [record for record in maker_cli("offers") if record["offer"]["id"] == request["offer_id"]]
    if [record["status"] for record in recorded] != ["active"]:
        raise Failure(f"after the failed publish the Maker does not list {request['offer_id']} once, active: {recorded}")
    listing = rpc("taker", "taker_offer_list_v1", {"schema_version": 1, "route": ROUTE})
    refusal = listing.get("error") or {}
    category = (refusal.get("data") or {}).get("category") if isinstance(refusal.get("data"), dict) else None
    if "result" in listing or refusal.get("code") != -32010 or category != "authenticated_delivery_unavailable":
        raise Failure(f"the Taker's offer list under the outage was not refused as authenticated_delivery_unavailable: "
                      f"{json.dumps(listing)[:300]}")
    log(f"  publish-offer under the outage: -32603 {error['message']!r}; the Maker lists {request['offer_id']} active "
        f"(revision {recorded[0]['revision']}); the Taker's offer list is refused ({category})")
    return {"request": request, "error": error, "status": recorded[0]["status"], "revision": recorded[0]["revision"],
            "taker_offer_list": {"code": refusal.get("code"), "category": category}}


def assert_outage_offer_recovered(published: dict) -> dict:
    """After the restore: the offer published under the outage reaches the
    Taker with no second publish (the Maker writes the missing file at its
    next health call, RunLocalDelivery::reconcile; assert_restored has made
    several), its record is the one committed under the outage, and the same
    publish request now answers was_replay. The offer is then withdrawn: the
    scenario's swap is on the offer it took."""
    request = published["request"]
    entry = discover(request["offer_id"], timeout=120)
    record = next(record for record in maker_cli("offers") if record["offer"]["id"] == request["offer_id"])
    if (record["status"], record["revision"]) != (published["status"], published["revision"]):
        raise Failure(f"{request['offer_id']} is {record['status']} at revision {record['revision']} after the restore, "
                      f"not as committed under the outage ({published['status']}, {published['revision']})")
    replay = maker_cli("publish-offer", "--request-id", request["request_id"], "--offer-id", request["offer_id"],
                       *maker_cli_route(request["route"]))
    if replay.get("was_replay") is not True or replay.get("revision") != published["revision"]:
        raise Failure(f"the publish repeated after the restore is not a replay of the committed offer: {replay}")
    maker_cli("withdraw-offer", "--request-id", request["request_id"].replace("publish", "withdraw"),
              "--offer-id", request["offer_id"], "--expected-revision", str(record["revision"]))
    log(f"  restored, {request['offer_id']} reached the Taker with no second publish; the repeated publish is a "
        "replay; withdrawn")
    return {"discovered_envelope_sha256": entry.get("signed_envelope_sha256"), "replay": replay}


def take_after_outage(offer_id: str, stamp: str) -> tuple[str, dict]:
    """R8: Logos Chat and Delivery cut before the take (cut_delivery_and_chat,
    proven from the Taker's container; both Nodes report both unavailable and
    are degraded, which `lez-maker-cli health` and `lez-taker-cli health` say
    too, exiting 0). The Taker's take of an offer it discovered before the cut
    is refused as dependency-unavailable with its own category,
    `authenticated_delivery_unavailable` (it cannot confirm the offer is still
    live); afterwards no swap names the offer in the Taker's list, the Maker's
    offer record and swap history are as they were, and no Chat connection
    reached the Maker. Under the same cut the Maker publishes another offer
    (publish_under_outage): committed, the command failed, not discoverable.
    Once both are restored that offer reaches the Taker with no second publish
    (assert_outage_offer_recovered) and the same take request, with the same
    request id, takes the offer."""
    entry = discover(offer_id)
    request = take_request(offer_id, entry, f"e2e-take-{stamp}")
    maker_offer = lambda: next(r for r in call("maker", "maker_offer_list", {}) if r["offer"]["id"] == offer_id)
    maker_swaps = lambda: sorted(view.get("id") for view in call("maker", "swap_history", {}))
    offer_before, swaps_before = maker_offer(), maker_swaps()
    log("  cutting Logos Chat and Delivery before the take")
    watch = None
    try:
        watch = cut_delivery_and_chat()
        cli_health = {"maker": assert_cli_health("maker", maker_cli("health"), degraded=True),
                      "taker": assert_cli_health("taker", taker_cli("health"), degraded=True)}
        published = publish_under_outage(stamp)
        reply = rpc("taker", "taker_swap_initiate_v1", request, timeout=420)
        error = reply.get("error") or {}
        category = (error.get("data") or {}).get("category") if isinstance(error.get("data"), dict) else None
        if "result" in reply or error.get("code") != -32010 or category != "authenticated_delivery_unavailable":
            raise Failure(f"the take under the outage was not refused as authenticated_delivery_unavailable: "
                          f"{json.dumps(reply)[:300]}")
        log(f"  the Taker refused the take: {error.get('message')} ({category})")
        taken = [swap for swap in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"]
                 if swap.get("offer_id") == offer_id]
        offer_after, swaps_after = maker_offer(), maker_swaps()
        if taken or offer_after != offer_before or swaps_after != swaps_before:
            raise Failure(f"the refused take left a swap: Taker {taken}, Maker offer {offer_before} -> {offer_after}, "
                          f"Maker history {len(swaps_before)} -> {len(swaps_after)} swaps")
        log(f"  no swap on either Node: none in the Taker's list for {offer_id}, the Maker's offer record unchanged "
            f"({offer_after['status']}, revision {offer_after['revision']}) and its history too")
        # The refusal takes about a second, less than the Chat watch's period:
        # the cut is held until it has sampled the Maker's socket twice.
        deadline = time.time() + 30
        while watch.samples < 2 and time.time() < deadline:
            time.sleep(1)
        held = assert_cut_held(watch)
    finally:
        if watch is not None:
            watch.stop()
        restore_delivery_and_chat()
    assert_restored()
    recovered = assert_outage_offer_recovered(published)
    result = initiate(request)
    swap_id = result["swap"]["swap_id"]
    log(f"  restored, the same request {request['request_id']} took {offer_id}: swap {swap_id[:12]} "
        f"({result['swap']['state']}, replay={result.get('was_replay')})")
    return swap_id, {"refused": {"code": error.get("code"), "category": category}, "cut": held,
                     "maker_offer_status": offer_before["status"], "maker_offer_revision": offer_before["revision"],
                     "request_id": request["request_id"],
                     "cli_health_under_cut": {role: {key: reported.get(key) for key in ("ready", "degraded", "delivery", "chat")}
                                              for role, reported in cli_health.items()},
                     "publish_under_cut": {key: value for key, value in published.items() if key != "request"},
                     "published_offer_id": published["request"]["offer_id"], "publish_after_restore": recovered}


def scenario_outage_before_take(stamp: str) -> dict:
    """R8: Chat and Delivery down before the take; the take is refused and
    leaves no swap, and the same take succeeds once they are back
    (take_after_outage). The swap then completes."""
    offer_id = publish_offer(stamp)
    swap_id, outage = take_after_outage(offer_id, stamp)
    lock(swap_id)
    claim(swap_id, stamp)
    wait_completed(swap_id)
    return {"swap_id": swap_id, "outage": outage}


def scenario_concurrent(stamp: str, kill: bool = False) -> dict:
    """Two swaps interleaved end to end. With `kill` (concurrent-kill-maker, R5)
    the Maker's container is killed with SIGKILL once both swaps have both legs
    locked, and both must still complete."""
    ensure_coins("lez-maker" if REVERSE else "lez-taker", 2)
    ids = []
    if REVERSE:
        for suffix in ("-a", "-b"):
            offer_id = publish_offer(stamp, suffix)
            swap_id, _ = take(offer_id, stamp, suffix)
            ids.append((suffix, swap_id))
        for _, swap_id in ids:
            lock(swap_id)
    else:
        # The Maker locks LEZ here, and it prepares one LEZ escrow at a time: a
        # second swap taken while the first still owes its lock could miss its
        # cutoff on a slow-finality network and strand the Taker's Bitcoin for
        # the whole refund timelock. The Maker refuses it at the reservation,
        # before the Taker has locked anything, and admits it once the first
        # lock is confirmed. The two swaps still overlap from there on.
        offer_a, offer_b = publish_offer(stamp, "-a"), publish_offer(stamp, "-b")
        swap_a, _ = take(offer_a, stamp, "-a")
        expect_error("second Taker-sells-BTC swap while the Maker's LEZ lock is owed", "taker",
                     "taker_swap_initiate_v1", take_request(offer_b, discover(offer_b), f"e2e-take-{stamp}-b-early"),
                     category="initiation_execution_unavailable")
        lock(swap_a)
        wait_taker(swap_a, {"claim_available"}, timeout=1500, describe="(Maker funding)")
        # The Taker sees the Maker's LEZ lock as soon as it is final; the Maker
        # frees its escrow slot only once its own record has advanced past the
        # lock, which is a little later. The refusal is decided on the Maker's
        # view, so the second take waits for that, not for the Taker's.
        wait_maker_past_lock(swap_a, timeout=600)
        swap_b, _ = take(offer_b, stamp, "-b")
        lock(swap_b)
        ids = [("-a", swap_a), ("-b", swap_b)]
    killed = None
    if kill:
        for _, swap_id in ids:
            wait_taker(swap_id, {"claim_available"}, timeout=1500, describe="(both legs locked)")
        log(f"  both swaps have both legs locked (Maker {[maker_phase(s) for _, s in ids]})")
        killed = kill_node("maker")
    for suffix, swap_id in ids:
        claim(swap_id, stamp, suffix)
    for _, swap_id in ids:
        wait_completed(swap_id)
    return {"swap_ids": [s for _, s in ids], "killed": killed}


def scenario_mixed_pair(stamp: str) -> dict:
    """R5: a Bitcoin and a Zcash swap in flight at once on the same Maker and
    Taker, in the test's direction. The Zcash offer is published first, then
    the Bitcoin swap taken and locked, then the Zcash one taken; both must be
    non-terminal at the moment both have been taken and again when the Bitcoin
    claim is sent, and both complete on both Nodes."""
    direction = ROUTE["direction"]
    use_route("Zcash", direction)
    try:
        corridor = zec_provision()
    finally:
        use_route("Bitcoin", direction)
    btc_swap, _ = take(publish_offer(stamp, "-btc"), stamp, "-btc")
    lock(btc_swap)
    use_route("Zcash", direction)
    try:
        zec_swap = zec_take_or_resume(corridor["offer_id"], stamp, "-zec")
        config = zec_taker_actor_config(corridor["receipt_output"])
    finally:
        use_route("Bitcoin", direction)
    overlap = []

    def both_in_flight(when: str) -> None:
        states = {pair: taker_view(swap_id)["state"] for pair, swap_id in (("Bitcoin", btc_swap), ("Zcash", zec_swap))}
        phases = {pair: maker_phase(swap_id) for pair, swap_id in (("Bitcoin", btc_swap), ("Zcash", zec_swap))}
        if any(state in TERMINAL for state in states.values()):
            raise NotExercised(f"{when} one swap was already terminal: Taker {states}")
        overlap.append({"when": when, "taker": states, "maker": phases})
        log(f"  {when}, both in flight: Taker {states}, Maker {phases}")

    both_in_flight("both taken")
    claim(btc_swap, stamp, "-btc")
    both_in_flight("the Bitcoin claim sent")
    use_route("Zcash", direction)
    try:
        zec_finish(zec_swap, config, corridor, stamp, "-zec")
    finally:
        use_route("Bitcoin", direction)
    wait_completed(btc_swap)
    return {"bitcoin_swap": btc_swap, "zcash_swap": zec_swap, "overlap": overlap}


# The timing profiles a refund scenario can run on (gen-config.sh): `refund`
# is the one regress.sh gives them, `fast` the one the other scenarios run on.
REFUND_PROFILES = {"refund", "fast"}


def require_fast_profile() -> dict:
    profile = timing_profile()
    if profile.get("LEZ_TIMING_PROFILE") not in REFUND_PROFILES:
        raise Failure("this scenario needs LEZ_TIMING_PROFILE=refund or fast (scripts/up.sh recreates the Nodes)")
    return profile


def request_refund_until_terminal(swap_id: str, stamp: str, timeout: int, mine_every: int = 10,
                                  kill_role: str | None = None, killed: list | None = None) -> dict:
    """The refund is a repeatable operator action: the Node answers
    `taker_action_execution_unavailable` while the actor's recovery checks are
    not yet satisfied and admits the request once they are. One request id is
    replayed throughout: a replay re-drives the admitted recovery, and the Node's
    own observer keeps driving it between requests. A block is mined between
    attempts so Bitcoin maturity and finality advance on regtest; `mine_every`
    is the pause between attempts. With `kill_role` that role's container is
    killed once the refund is admitted (kill_at, appended to `killed`)."""
    wait = Wait(f"the Taker's refund of {swap_id[:12]} to land", timeout)
    attempt = 0
    category = None
    while wait.running():
        view = taker_view(swap_id)
        if view["state"] == "refunded":
            return view
        if view["state"] == "attention_required" or view["state"] == "completed":
            raise Failure(f"swap {swap_id[:12]} ended in {view['state']} instead of refunded")
        wait.note((view["state"], category),
                  lambda: f"taker {view['state']} (refund {category or 'admitted'}) | maker {maker_phase(swap_id)}")
        attempt += 1
        reply = rpc("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": f"e2e-refund-{stamp}",
                                                     "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                    timeout=300)
        if "result" in reply:
            category = None
            if not reply["result"].get("was_replay") or attempt % 5 == 1:
                log(f"  refund request {'replayed' if reply['result'].get('was_replay') else 'admitted'} "
                    f"(attempt {attempt}, state {view['state']})")
            if kill_role and not reply["result"].get("was_replay"):
                killed.append(kill_at(kill_role, swap_id, "refund admitted", {"refund_available", "refund_in_progress"}))
        else:
            category = (reply["error"].get("data") or {}).get("category")
            # progress_generation_conflict: the Node's observer advanced the
            # swap between the view and the request (it sweeps every 3 s on the
            # devnet's profiles); the next attempt reads a fresh view.
            if category not in {"taker_action_execution_unavailable", "taker_action_conflict", "taker_action_unavailable",
                                "progress_generation_conflict"}:
                raise Failure(f"taker_swap_refund_v1 failed: {json.dumps(reply['error'])[:300]}")
            if attempt % 5 == 1:
                log(f"  refund not yet accepted (attempt {attempt}: {category}); taker {view['state']} | maker: {maker_phase(swap_id)}")
        mine(1)
        time.sleep(mine_every)
    raise wait.failure()


def scenario_taker_refund(stamp: str, cut: bool = False) -> dict:
    """The Maker stopped right after the take, the Taker locks and refunds its
    leg alone. With `cut` (taker-refund-offline, R2) Chat and Delivery are cut
    before the Maker is stopped (cut_delivery_and_chat, proven from both sides)
    and stay cut through the Taker's lock and refund, the Taker's side refused
    at the end; they are restored when the Maker starts again."""
    profile = require_fast_profile()
    csv_blocks = int(profile["LEZ_BTC_REFUND_CSV_BLOCKS"])
    cutoff = int(profile["LEZ_BTC_MAKER_LOCK_CUTOFF_SECONDS"])
    # The Taker's leg is locked first and refunds later: Bitcoin once the CSV
    # matures (forward), LEZ once the later refund opens (reverse).
    opens = int(profile["LEZ_BTC_LATER_REFUND_SECONDS"]) if REVERSE else cutoff
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    if cut:
        log("  cutting Logos Chat and Delivery before the Maker stops and the Taker locks")
        cut_delivery_and_chat().stop()
    log(f"  stopping the Maker Node so it never {'locks Bitcoin' if REVERSE else 'funds'}")
    node_stop("maker")
    before = node_balances("taker")
    held = None
    try:
        txid = lock(swap_id)
        mine(csv_blocks + 1)
        log(f"  mined {csv_blocks + 1} blocks past the lock; the Maker cutoff is {cutoff}s after the take, "
            f"the Taker's refund opens {opens}s after it")
        request_refund_until_terminal(swap_id, stamp, timeout=opens + 1500)
        after = node_balances("taker")
        log(f"  Taker refunded; Taker Node balances {before} → {after}")
        if cut:
            held = assert_taker_side_cut(maker_stopped=True)
    finally:
        start_maker_after_cut(cut)
    if cut:
        assert_restored()
    # The Maker follows the Taker's refund to Bitcoin finality; keep regtest
    # blocks coming so finality does not wait on the two-minute miner alone.
    wait = Wait("the Maker to reconcile the refunded swap to a terminal state", 900)
    while wait.running():
        view = maker_view(swap_id)
        if view.get("schedule_state") == "terminal":
            log(f"  Maker reconciled to {maker_phase(swap_id)}")
            break
        wait.note(view.get("schedule_state"), lambda: f"maker {maker_phase(swap_id)} (schedule {view.get('schedule_state')})")
        mine(1)
        time.sleep(5)
    else:
        raise wait.failure()
    return {"swap_id": swap_id, "lock_txid": txid, "taker_balance_before": before,
            "taker_balance_after": after, "cut": cut, "taker_probe_at_refund": held,
            "bitcoin_refund": assert_refund_is_script_path(swap_id, required=not REVERSE)}


STALE_GENERATION = "generation is stale"


def maker_view_for_refund(swap_id: str) -> dict:
    """The Maker's view for a refund request, which must not go to a swap the
    actor has already ended on its own: that request could not be the one
    that refunds (maker-cli-refund asks before the deadline so it is). The
    request is not held back for an attempt in flight: a Zcash Maker keeps
    one attempt leased for minutes (b5, 2026-12-02)."""
    view = maker_view(swap_id)
    if view.get("schedule_state") == "terminal":
        raise Failure(f"the Maker's actor ended {swap_id[:12]} on its own "
                      f"({((view.get('progress') or {}).get('observation') or {}).get('phase')}) before the "
                      "refund request: the request would not be the one that refunds")
    return view


def maker_action_with_fresh_generation(method: str, swap_id: str, request_id: str, attempts: int = 5) -> dict:
    """A manual Maker action (refund, claim) is guarded by the actor's lease
    generation: the request names the generation it was decided on and the
    Node refuses it once the worker has moved on. Between reading the view and
    sending, the worker may run; that refusal (and only that one) is answered
    by reading the generation again and resending the same request id, a
    bounded number of times. Any other error still fails the scenario."""
    last = None
    for attempt in range(1, attempts + 1):
        view = maker_view(swap_id) if method != "maker_actor_refund_v1" else maker_view_for_refund(swap_id)
        reply = rpc("maker", method, {"request_id": request_id, "id": swap_id,
                                      "expected_generation": view["lease_generation"]})
        if "error" not in reply:
            if attempt > 1:
                log(f"  {method} accepted at generation {view['lease_generation']} (attempt {attempt})")
            return reply["result"]
        last = reply["error"]
        if STALE_GENERATION not in str(last.get("message", "")):
            raise Failure(f"maker {method} failed: {json.dumps(last)[:300]}")
        log(f"  {method}: generation {view['lease_generation']} was stale (attempt {attempt}); reading it again")
        time.sleep(3)
    raise Failure(f"maker {method} kept refusing a stale generation after {attempts} attempts: {json.dumps(last)[:200]}")


# How long before its refund deadline the operator CLI asks the Maker for its
# refund (maker-cli-refund): the actor recovers on its own from that deadline,
# so a request asked after it can lose to an attempt of its own that ends the
# swap first (the store then marks the request failed). Asked before it, no
# attempt can end the swap, and every attempt from the request on carries it.
MAKER_CLI_REFUND_LEAD_SECONDS = 30


def scenario_maker_refund(stamp: str, kill_role: str | None = None, request_early: bool = False) -> dict:
    """The Taker never claims; the Maker refunds its leg at its refund time, the
    Taker its own at the later one. With `kill_role` (kill-<role>'s refund
    swap) that role's container is killed while both legs wait for the refund
    times and again once the Taker's refund is admitted, and the balances must
    show both legs refunded."""
    profile = require_fast_profile()
    before = party_balances() if kill_role else None
    earlier = int(profile["LEZ_BTC_EARLIER_REFUND_SECONDS"])
    later = int(profile["LEZ_BTC_LATER_REFUND_SECONDS"])
    csv_blocks = int(profile["LEZ_BTC_REFUND_CSV_BLOCKS"])
    started = time.time()
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    wait_taker(swap_id, {"claim_available"}, timeout=1500, describe="(Maker funding)")
    # Both legs are locked; the Bitcoin leg's CSV must mature before its
    # refund, whichever role locked it.
    mine(csv_blocks + 1)
    killed = [kill_at(kill_role, swap_id, "both legs locked, refund times running", {"claim_available"})] \
        if kill_role else []
    log(f"  Maker locked; the Taker never claims. Waiting for the Maker's refund deadline ({earlier}s after the take)")
    if request_early:
        # the request goes in before the deadline: no attempt of the actor's own
        # can have refunded yet, and the request is the one that refunds
        wait_until(started + earlier - MAKER_CLI_REFUND_LEAD_SECONDS,
                   f"until {MAKER_CLI_REFUND_LEAD_SECONDS}s before the Maker's refund deadline")
    else:
        wait_until(started + earlier + 30, "for the Maker's refund deadline")
    result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-maker-refund-{stamp}")
    log(f"  Maker refund queued: {json.dumps(result)[:160]}")
    # The Maker asserts the absent lock only once its whole LEZ discovery window
    # is finalized, so a flat 15-minute wait raced the chain and failed a refund
    # the Node went on to complete. Size it from the profile's own window
    # (a LEZ block about every 2.2 s on the devnet, 3 s allowed) so the two
    # cannot drift apart again.
    wait = Wait("the Maker to refund its leg", 3 * int(profile["LEZ_LEZ_DISCOVERY_MAX_BLOCKS"]) + 600)
    while wait.running():
        phase = maker_phase(swap_id)
        if phase in {"maker_leg_refunded", "refunded"}:
            break
        wait.note(phase, f"maker {phase}")
        time.sleep(5)
    else:
        raise wait.failure()
    # The Taker's leg refunds at the later refund: its LEZ escrow's refund
    # time when it sold LEZ. Selling Bitcoin it is the CSV, mined above, and
    # the request is retried until the Node admits it, so nothing waits here.
    if REVERSE:
        wait_until(started + later + 30, "for the Taker's LEZ refund time")
    view = request_refund_until_terminal(swap_id, stamp, timeout=1500, kill_role=kill_role, killed=killed)
    log("  both legs refunded")
    summary = {"swap_id": swap_id, "bitcoin_refund": assert_refund_is_script_path(swap_id, required=True)}
    if kill_role:
        if len(killed) != 2:
            raise Failure(f"the refund swap was killed at {[k['point'] for k in killed]}, not at both refund points")
        phase = wait_maker_terminal(swap_id, timeout=600, describe="(after the refund kills)")
        summary.update(kill=killed, **assert_settled_consistently(before, view["state"], phase))
    return summary


def wait_until(unix_seconds: float, describe: str, state=None) -> None:
    """Sleeps until a moment, writing a wait line (wait_state's, or the chain's
    alone) when it starts and every WAIT_LOG_SECONDS until it ends."""
    remaining = unix_seconds - time.time()
    if remaining <= 0:
        return
    log(f"  waiting {int(remaining)}s {describe}")
    wait = Wait(describe, remaining)
    while (remaining := unix_seconds - time.time()) > 0:
        wait.note(None, state if state is not None else "sleeping")
        time.sleep(min(remaining, WAIT_LOG_SECONDS))


def wait_mempool_transaction(timeout: float) -> str:
    """The first transaction to reach Bitcoin Core's mempool. With the block
    miner stopped nothing else is broadcast, so it is the Maker's lock."""
    wait = Wait("the Maker's Bitcoin lock in the mempool (the miner held)", timeout)
    while wait.running():
        pool = bitcoin("getrawmempool")
        if isinstance(pool, list) and pool:
            return str(pool[0])
        wait.note("empty", "Bitcoin mempool empty")
        time.sleep(2)
    raise wait.failure()


# The Node containers reach the chains over loopback forwarders their entrypoint
# starts, one socat per service. Stopping the Taker's forwarder to the LEZ indexer
# blinds the Taker to LEZ and nothing else: the Maker keeps its own, so its lock
# is submitted, included and finalized on time. That is the LEZ counterpart of
# holding a Bitcoin lock in the mempool — the lock is real and timely, and the
# Taker has simply not seen it yet. LEZ has no mempool, so there is no other way
# to separate "the lock happened" from "the Taker observed it".
INDEXER_FORWARDER = "TCP-LISTEN:8779"


def cut_lez_view(role: str) -> None:
    subprocess.run(["docker", "exec", "-u", "root", NODES[role][0], "pkill", "-f", INDEXER_FORWARDER],
                   check=False, capture_output=True)


def restore_lez_view(role: str) -> None:
    # Clear first: a restore that runs while an earlier forwarder is still bound leaves two
    # of them, and the one that wins the port is not necessarily the one that works. Killing
    # before starting makes this idempotent, which matters because it runs from a `finally`
    # and may run when the view was never cut.
    cut_lez_view(role)
    subprocess.run(["docker", "exec", "-d", "-u", "root", NODES[role][0], "socat",
                    f"{INDEXER_FORWARDER},bind=127.0.0.1,fork,reuseaddr", "TCP:indexer:8779"],
                   check=False, capture_output=True)


def lez_readable(role: str) -> bool:
    """Whether that Node can read the LEZ indexer over its own loopback forwarder."""
    container, _ = NODES[role]
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "getLastFinalizedBlockId", "params": []})
    result = subprocess.run(node_command(role, ["curl", "-sf", "-m", "10",
                             "-H", "content-type: application/json", "--data", body, "http://127.0.0.1:8779/"]),
                            capture_output=True, text=True, check=False)
    try:
        return int(json.loads(result.stdout)["result"]) > 0
    except (ValueError, KeyError, TypeError):
        return False


def wait_lez_view(role: str, restored: bool, timeout: int = 120) -> None:
    """Waits until that Node's LEZ reads fail (or succeed again), so a scenario never
    races the forwarder it just stopped or started."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        if lez_readable(role) == restored:
            return
        time.sleep(3)
    raise Failure(f"the {role}'s LEZ view is still "
                  f"{'unreadable' if restored else 'readable'} after {timeout}s")


# Taker states that can only follow an observed maker lock.
TAKER_SAW_MAKER_LOCK = {"both_legs_locked", "claim_available", "claim_in_progress", "completed"}
# A refund request the Node may answer this way for a moment: its observer moved
# the swap between the view and the request, or its recovery checks wait for the
# next sweep.
REFUND_NOT_YET = {"progress_generation_conflict", "taker_action_conflict", "taker_action_execution_unavailable"}


def assert_maker_lock_unobserved(view: dict, when: str, required_confirmations: int | None) -> None:
    """The Taker's view lists no maker lock it could rely on, and its state is
    one that comes before the second lock. A LEZ lock has no confirmations to
    count (they stay 0), so with `required_confirmations` None any maker_lock
    effect fails; a Bitcoin one fails once it has the agreement's depth."""
    if view["state"] in TAKER_SAW_MAKER_LOCK:
        raise Failure(f"the Taker was at {view['state']} {when}: it had observed the Maker's lock")
    for effect in view.get("effects") or []:
        if effect.get("kind") != "maker_lock":
            continue
        confirmations = int(effect.get("confirmations") or 0)
        if required_confirmations is None or confirmations >= required_confirmations:
            raise Failure(f"the Taker's view records the Maker's lock {str(effect.get('transaction_id'))[:12]} "
                          f"({confirmations} confirmations) {when}")


def admit_refund_unobserved(swap_id: str, stamp: str, required_confirmations: int | None) -> dict:
    """Asks for the Taker's refund until the Node admits it, asserting the
    Taker had not observed the Maker's lock when it asked and right after the
    admission. Bounded by ten of the Taker observer's sweeps, at least 60 s."""
    sweep = profile_seconds(timing_profile(), "LEZ_TAKER_OBSERVER_SWEEP_SECONDS", 15)
    wait = Wait(f"the Taker to admit the refund of {swap_id[:12]} with the Maker's lock unobserved",
                max(60, 10 * sweep))
    while wait.running():
        view = taker_view(swap_id)
        assert_maker_lock_unobserved(view, "when the refund was asked for", required_confirmations)
        reply = rpc("taker", "taker_swap_refund_v1", {
            "schema_version": 1, "request_id": f"e2e-refund-{stamp}",
            "swap_id": swap_id, "expected_generation": view["progress_generation"]})
        if "result" in reply:
            admitted = taker_view(swap_id)
            assert_maker_lock_unobserved(admitted, "right after the refund was admitted", required_confirmations)
            log(f"  refund admitted at generation {view['progress_generation']} ({view['state']} → "
                f"{admitted['state']}); the Taker's view lists no maker lock it could rely on")
            return {"asked_in_state": view["state"], "admitted_state": admitted["state"],
                    "generation": view["progress_generation"]}
        category = (reply["error"].get("data") or {}).get("category")
        if category not in REFUND_NOT_YET:
            raise Failure(f"the Taker did not admit the refund with the Maker's lock unobserved: "
                          f"{json.dumps(reply['error'])[:200]}")
        wait.note(category, f"refund not yet admitted ({category}); taker {view['state']}")
        time.sleep(3)
    raise wait.failure()


def refund_maker_leg(swap_id: str, stamp: str, mine_every: int = 0) -> str:
    """The Maker's own leg, refunded as its operator does once the agreement's
    earlier refund time has passed (maker-refund): queued, then followed to a
    refunded phase. Its LEZ refund asserts the claim's absence over the whole
    discovery window, so the wait is the profile's window in blocks at 3 s each
    plus ten minutes, as in maker-refund."""
    profile = timing_profile()
    terms = maker_view(swap_id).get("terms") or taker_view(swap_id)["terms"]
    wait_until(int(terms["earlier_refund_latest_unix_seconds"]) + 30, "for the Maker's refund time")
    if maker_view(swap_id).get("schedule_state") != "terminal":
        try:
            result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-maker-refund-{stamp}")
            log(f"  Maker refund queued: {json.dumps(result)[:160]}")
        except Failure as error:
            if "conflicts with durable state" not in str(error):
                raise
            log("  the Maker's refund request is already recorded; continuing")
    wait = Wait("the Maker to refund its own leg", 3 * int(profile["LEZ_LEZ_DISCOVERY_MAX_BLOCKS"]) + 600)
    while wait.running():
        phase = maker_phase(swap_id)
        if phase in {"maker_leg_refunded", "refunded"}:
            return phase
        wait.note(phase, f"maker {phase}")
        if mine_every:
            mine(1)
        time.sleep(mine_every or 5)
    raise wait.failure()


def scenario_refund_admitted_forward(stamp: str) -> dict:
    """The forward mirror of scenario_refund_admitted_then_maker_lock: here the
    Taker locks Bitcoin first and the second lock, the one the observer has to
    project after a refund is already admitted, is the Maker's LEZ lock.

    The Maker locks on time and its lock finalizes on time; only the Taker's view
    of LEZ is cut, so the Taker reaches its cutoff having observed no maker lock,
    routes to recovery and admits a refund. That it had not observed the lock is
    asserted on its view when the refund is asked for and right after it is
    admitted (admit_refund_unobserved: no maker_lock effect, a state before the
    second lock); a Node that will not admit the refund without LEZ fails the
    scenario. Restoring the view then presents the observer with exactly the
    reported condition — an admitted refund and a canonical, timely, unprojected
    maker lock — and it must finish the swap on its own. The Maker then refunds
    its LEZ, and both parties' balances on both chains must be what they were
    before the take, less the Taker's two Bitcoin fees (assert_settlement)."""
    require_fast_profile()
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    terms = taker_view(swap_id)["terms"]
    cutoff = int(terms["maker_second_lock_cutoff_unix_seconds"])
    before = party_balances()
    # Lock first, then blind: the Taker's own Bitcoin lock is planned through its
    # sidecar, which reads LEZ.
    taker_lock = lock(swap_id)
    log(f"  Taker's Bitcoin lock {taker_lock[:12]} is in; cutting the Taker's view of LEZ")
    cut_lez_view("taker")
    try:
        wait_lez_view("taker", restored=False)
        # The Maker is not blind, so its own record is the honest witness that the
        # LEZ lock went out on time, well before the cutoff.
        maker_lock = wait_maker_past_lock(swap_id, timeout=max(120, cutoff - int(time.time()) - 60))
        log(f"  the Maker's LEZ lock {maker_lock[:12]} is in, {cutoff - int(time.time())}s before "
            "the cutoff, and the Taker cannot see it")
        wait_until(cutoff + 30, "for the cutoff to pass with the Taker still blind to LEZ",
                   lambda: f"taker {taker_view(swap_id)['state']} | maker {maker_phase(swap_id)}")
        admission = admit_refund_unobserved(swap_id, stamp, required_confirmations=None)
    finally:
        restore_lez_view("taker")
    wait_lez_view("taker", restored=True)
    log("  the Taker's view of LEZ is back; the maker lock is now canonical and unprojected")
    mine(int(require_fast_profile()["LEZ_BTC_REFUND_CSV_BLOCKS"]) + 1)
    # Hand off to the Node observer alone. Do NOT drive the actor from here; only
    # wait (mining to advance regtest finality) for it to reach refunded. The
    # Taker's Bitcoin refund window is its CSV, just mined; the later refund
    # time is a wall-clock bound only a LEZ refund has.
    wait = Wait(f"the Taker's observer to carry the admitted refund of {swap_id[:12]} to refunded", 1800)
    while wait.running():
        state = taker_view(swap_id)["state"]
        if state == "refunded":
            break
        if state in ("completed", "attention_required"):
            raise Failure(f"swap {swap_id[:12]} ended in {state}, not refunded")
        wait.note(state, lambda: f"taker {state} | maker {maker_phase(swap_id)}")
        mine(1)
        time.sleep(5)
    else:
        raise wait.failure()
    log("  observer recovered the swap unaided; the Maker refunds its LEZ lock")
    maker_phase_end = refund_maker_leg(swap_id, stamp)
    settlement = assert_settlement(before, "refunded", "both legs refunded")
    return {"swap_id": swap_id, "taker_lock_txid": taker_lock, "maker_lock": maker_lock, "cutoff": cutoff,
            "refund_admission": admission, "maker_terminal_phase": maker_phase_end, **settlement}


def scenario_refund_admitted_then_maker_lock(stamp: str) -> dict:
    """A refund admitted at revision one, then a maker lock that arrives after
    the cutoff but is still timely by median time. The observer's admitted-
    refund branch ran only `recover` (which observes: "the lock is canonical,
    project it") and never `drive`, so nothing projected the lock and the swap
    froze at TakerLockConfirmed forever — the Taker's LEZ locked, every refund
    admitted, nothing sent (public testnet, swap 54184a0e, 2026-09-16). The fix
    drives the projection first in the observation phases; the observer then
    carries the swap through recovery on its own.

    Runs both ways, because the second lock — the one the observer has to project
    — is a different chain in each. Reversed it is Bitcoin and the harness holds
    it in the mempool; forward it is LEZ, which has no mempool to hold, so the
    Taker's own view of LEZ is cut instead (see scenario_refund_admitted_forward).
    The recovery is left entirely to the Node observer — the harness never drives
    the actor by hand — so a pass is proof the patched observer completes it
    unaided. Reversed, the Taker may see the held lock in the mempool, so what is
    asserted at the admission is that it holds no maker lock with the agreement's
    confirmations and is before the second lock; a lock whose block's median time
    is past the cutoff (the miner was stopped too late for the case) is not the
    case this scenario is about and ends the try as NotExercised. Both parties'
    balances on both chains are compared once the Maker has refunded too."""
    if not REVERSE:
        return scenario_refund_admitted_forward(stamp)
    profile = require_fast_profile()
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    terms = taker_view(swap_id)["terms"]
    cutoff = int(terms["maker_second_lock_cutoff_unix_seconds"])
    opens = int(terms["later_refund_earliest_unix_seconds"])
    required = int(terms.get("required_bitcoin_confirmations") or 1)
    before = party_balances()
    # Stop the miner, not the Maker: the Maker broadcasts its Bitcoin lock on
    # time (once the Taker's LEZ lock finalizes), but held out of a block it
    # stays unconfirmed, so the Taker never observes a maker lock and routes to
    # recovery at the cutoff. Confirming it afterwards makes it present and
    # timely-by-median — exactly the wild condition (a slow inclusion), which a
    # Maker held down past its own cutoff cannot reproduce (it refuses to lock).
    log("  stopping the miner so the Maker's lock is broadcast on time but not yet confirmed")
    docker("stop", MINER)
    miner_down = True
    try:
        lock(swap_id)
        maker_lock = wait_mempool_transaction(timeout=max(60, cutoff - int(time.time()) - 30))
        log(f"  Maker's Bitcoin lock {maker_lock[:12]} is broadcast (in mempool), unconfirmed")
        wait_until(cutoff + 30, "for the cutoff to pass with the maker lock still unconfirmed",
                   lambda: f"taker {taker_view(swap_id)['state']} | maker {maker_phase(swap_id)}")
        admission = admit_refund_unobserved(swap_id, stamp, required_confirmations=required)
        [block_hash] = bitcoin("generatetoaddress", "1", MINER_ADDRESS)
        blk = bitcoin("getblock", block_hash, "1")
        if maker_lock not in blk["tx"]:
            raise Failure(f"block {block_hash[:12]} did not include the maker lock {maker_lock[:12]}")
        if int(blk["mediantime"]) > cutoff:
            raise NotExercised(f"the maker lock confirmed with block median {blk['mediantime']}, past the cutoff "
                               f"{cutoff}: late by median time, not the timely-but-unobserved lock this tests")
        log(f"  maker lock confirmed; block median {blk['mediantime']} vs cutoff {cutoff} (timely by median)")
        mine(int(profile["LEZ_BTC_REFUND_CSV_BLOCKS"]) + 1)
        # Hand off to the Node observer alone. Do NOT drive the actor from here;
        # only wait (mining to advance regtest finality) for it to reach refunded.
        wait_until(opens + 5, "for the Taker's LEZ refund window to open",
                   lambda: f"taker {taker_view(swap_id)['state']} | maker {maker_phase(swap_id)}")
        wait = Wait(f"the Taker's observer to carry the admitted refund of {swap_id[:12]} to refunded", 1800)
        while wait.running():
            st = taker_view(swap_id)["state"]
            if st == "refunded":
                break
            if st in ("completed", "attention_required"):
                raise Failure(f"swap {swap_id[:12]} ended in {st}, not refunded")
            wait.note(st, lambda: f"taker {st} | maker {maker_phase(swap_id)}")
            mine(1)
            time.sleep(5)
        else:
            raise wait.failure()
        log("  observer recovered the swap unaided; the Maker refunds its Bitcoin lock")
    finally:
        if miner_down:
            docker("start", MINER)
    maker_phase_end = refund_maker_leg(swap_id, stamp, mine_every=5)
    settlement = assert_settlement(before, "refunded", "both legs refunded")
    return {"swap_id": swap_id, "maker_lock_txid": maker_lock, "cutoff": cutoff, "median_time": int(blk["mediantime"]),
            "refund_admission": admission, "maker_terminal_phase": maker_phase_end, **settlement}


def taker_swap_directory(swap_id: str) -> str:
    """The Taker Node's per-swap directory (the record stores the swap id as bytes)."""
    reader = (
        "import glob, json, sys\n"
        "for f in glob.glob('/var/lib/lez/taker/btc/swaps/*/taker-swap.json'):\n"
        "    s = json.load(open(f))\n"
        "    if bytes(s.get('swap_id') or []).hex() == sys.argv[1]: print(f.rsplit('/', 1)[0]); break\n"
    )
    result = subprocess.run(node_command("taker", ["python3", "-c", reader, swap_id]),
                            capture_output=True, text=True, check=False)
    directory = result.stdout.strip()
    if not directory:
        raise Failure(f"the Taker Node has no directory for swap {swap_id[:12]}")
    return directory


def regenerate_runtime_config() -> None:
    """Renders the runtime configuration again (same chain, same identities), as a
    maintenance run of gen-config.sh does; the live btc-role.json is rendered from
    it on the Node's next start."""
    # A lane re-renders its own files only (gen-config.sh with LEZ_LANE set).
    result = subprocess.run(["bash", str(DEPLOY_ROOT / "scripts" / "gen-config.sh"), "runtime"],
                            capture_output=True, text=True, check=False, cwd=DEPLOY_ROOT)
    if result.returncode != 0:
        raise Failure(f"gen-config.sh failed: {result.stderr[-300:]}")
    log("  runtime configuration rendered again (chain and identities unchanged)")


def scenario_regenerated_config(stamp: str) -> dict:
    """Review follow-up on #28: a swap taken under one rendering of the live
    role configuration survives a re-render and a Taker Node restart, reloads
    against its own saved copy, and stays actionable to completion."""
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    regenerate_runtime_config()
    log("  restarting the Taker Node onto the re-rendered configuration")
    node_restart("taker")
    wait_healthy("taker")
    listed = [s for s in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"] if s["swap_id"] == swap_id]
    if len(listed) != 1 or listed[0]["state"] in TERMINAL:
        raise Failure(f"the swap did not reload after the restart: {listed}")
    log(f"  swap {swap_id[:12]} reloaded as {listed[0]['state']}")
    claim(swap_id, stamp)
    wait_completed(swap_id)
    return {"swap_id": swap_id, "reloaded_state": listed[0]["state"]}


def scenario_tampered_config(stamp: str) -> dict:
    """Review follow-up on #28: the copy of the role configuration a swap was
    taken under is integrity-checked; an altered copy is refused after a restart
    and the swap cannot be acted on."""
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    directory = taker_swap_directory(swap_id)
    node_run("taker", "sh", "-c",
           f"printf '\n' >> {directory}/taker-role-config.json")
    log("  appended one byte to the swap's copied taker-role-config.json")
    node_restart("taker")
    wait_healthy("taker")
    listed = [s for s in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"] if s["swap_id"] == swap_id]
    state = listed[0]["state"] if listed else "absent"
    lock_reply = rpc("taker", "taker_swap_lock_v1", {"schema_version": 1, "swap_id": swap_id}, timeout=120)
    if "result" in lock_reply:
        raise Failure(f"the lock was accepted on a swap whose saved configuration was altered ({state})")
    if listed and state not in {"attention_required"}:
        raise Failure(f"the altered swap still lists as {state} instead of attention_required")
    log(f"  swap {swap_id[:12]} after the tamper: {state}; lock refused ({(lock_reply['error'].get('data') or {}).get('category')})")
    return {"swap_id": swap_id, "state_after_tamper": state,
            "lock_refusal": (lock_reply["error"].get("data") or {}).get("category")}


# ---- ZEC↔LEZ ------------------------------------------------------------------------
# A ZEC swap is agreed by the two Nodes when the Taker takes the Maker's offer
# (zec_reserve_v1): the Taker's Node makes the swap secret and sends its
# digest, each Node contributes its own Zcash key and writes its own half
# into the swap's directory. The Taker Node supervises its ZEC actor itself (the
# activation, the first LEZ lock and every observation up to claim_available);
# the harness only polls the Nodes and reads the actor's phase with
# `lez-zec-taker-actor … status`. Zebra has no miner: blocks are generated here, one
# when something waits in its mempool and one when the Taker reports it is
# waiting for safe funding depth (the pre-reveal gate wants two confirmations),
# never otherwise, because the agreement's Zcash refund height is absolute.

ZEC_CORRIDOR: dict = {}


# The devnet's Zebra (the zebra service: zebrad_module) writes its JSON-RPC
# cookie there, owner-only, new at every start; the harness reads it from the
# container, keeps it in memory only, and reads it again after a 401.
ZEBRA_DEVNET_COOKIE = "/var/lib/zebra/regtest/.cookie"
_zebra_devnet_cookie: list[str] = []


def zebra_devnet_cookie(refresh: bool = False) -> str:
    if refresh or not _zebra_devnet_cookie:
        read = subprocess.run(["docker", "exec", f"{PREFIX}-zebra", "cat", ZEBRA_DEVNET_COOKIE],
                              capture_output=True, text=True, check=False)
        _zebra_devnet_cookie[:] = [read.stdout.strip() if read.returncode == 0 else ""]
    return _zebra_devnet_cookie[0]


def zebra_headers(refresh: bool = False) -> dict:
    import base64
    headers = {"content-type": "application/json"}
    if os.environ.get("LEZ_ZEBRA_API_KEY_FILE"):
        headers["x-api-key"] = configured_file("LEZ_ZEBRA_API_KEY_FILE").read_text().strip()
        return headers
    if os.environ.get("LEZ_ZEBRA_COOKIE_FILE"):
        cookie = configured_file("LEZ_ZEBRA_COOKIE_FILE").read_text().strip()
    elif ZEC_PUBLIC:
        cookie = ""
    else:
        cookie = zebra_devnet_cookie(refresh)
    if cookie:
        headers["authorization"] = "Basic " + base64.b64encode(cookie.encode()).decode()
    return headers


def zebra(method: str, params: list | None = None) -> object:
    import urllib.error
    import urllib.request
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or []}).encode()
    try:
        try:
            request = urllib.request.Request(ZEBRA_URL, data=body, headers=zebra_headers())
            with urllib.request.urlopen(request, timeout=30) as response:
                reply = json.load(response)
        except urllib.error.HTTPError as error:
            # Zebra restarted since the cookie was read: read it again, once.
            if error.code != 401:
                raise
            request = urllib.request.Request(ZEBRA_URL, data=body, headers=zebra_headers(refresh=True))
            with urllib.request.urlopen(request, timeout=30) as response:
                reply = json.load(response)
    except OSError as error:
        raise Failure(f"zebra {method} unreachable: {error}") from error
    if reply.get("error"):
        raise Failure(f"zebra {method} failed: {json.dumps(reply['error'])[:200]}")
    return reply["result"]


def zebra_mine(blocks: int, why: str) -> None:
    if ZEC_PUBLIC:
        zebra_wait_blocks(blocks, why)
        return
    zebra("generate", [blocks])
    log(f"  zebra: mined {blocks} block(s) → height {zebra('getblockcount')} ({why})")


def zebra_wait_blocks(blocks: int, why: str) -> None:
    """The public lane's zebra_mine: the chain makes its own blocks."""
    start = int(zebra("getblockcount"))
    deadline = time.time() + blocks * ZEC_BLOCK_WAIT_SECONDS
    log(f"  zebra at {start}: waiting for {blocks} Testnet block(s), never mining ({why})")
    while (height := int(zebra("getblockcount"))) < start + blocks:
        if time.time() > deadline:
            raise Failure(f"Zcash Testnet made {height - start} of {blocks} block(s) in {blocks * ZEC_BLOCK_WAIT_SECONDS}s ({why})")
        time.sleep(15)
    log(f"  zebra: Testnet reached height {height} ({why})")


def zec_timeout(seconds: int) -> int:
    """A ZEC wait's length: its devnet length, scaled on the public lane."""
    return seconds * ZEC_TIMEOUT_SCALE


ZEC_CORRIDORS: list[dict] = []


def zec_profile_refund_delay(profile: str) -> int:
    """The LEZ refund delay of a ZEC profile, seconds (zec-swap-sdk profile.rs:
    the only parameter the harness waits on)."""
    return {"deterministic-local-devnet-v1": 1800, "deterministic-local-devnet-v2": 1800,
            "deterministic-local-devnet-v3": 720, "deterministic-local-devnet-v4": 240,
            "deterministic-local-devnet-v5": 720, "deterministic-local-devnet-v6": 240,
            "deterministic-local-devnet-v7": 720, "deterministic-local-devnet-v8": 480,
            "public-testnet-v2": 7200, "public-testnet-v3": 14400}.get(profile, 60)


def zec_profile_margin(profile: str) -> int:
    """The required margin of a ZEC profile, seconds (zec-swap-sdk profile.rs):
    the revealing claim window closes this long before the LEZ refund time."""
    return {"deterministic-local-devnet-v7": 120, "deterministic-local-devnet-v8": 120,
            "public-testnet-v2": 7200, "public-testnet-v3": 7200}.get(profile, 30)


def zec_profile_reveal_margin_blocks(profile: str) -> int:
    """Blocks that must remain below the Zcash refund height when the Taker
    sends its revealing Zcash claim (zec-swap-sdk profile.rs
    zcash_reveal_margin_blocks; 0 for the profiles before Taker-reveals-first)."""
    return {"deterministic-local-devnet-v7": 3, "deterministic-local-devnet-v8": 3,
            "public-testnet-v3": 10}.get(profile, 0)


def zec_refund_profile() -> str | None:
    """The ZEC profile of the refund journeys (zec-swap-sdk profile.rs): nobody
    claims there, so the LEZ refund delay only has to outlast provisioning, the
    take and both first locks. Selling LEZ that is the Taker-reveals-first -v8,
    selling ZEC -v6; every other scenario runs under the devnet's default for
    its direction (-v7, -v5). All are NU7 profiles: the devnet's Zebra 7 runs
    NU7 from height 1. The public lane has one profile per direction for every
    scenario (the Nodes' LEZ_ZEC_PROFILE=public-testnet-v2: public-testnet-v3
    selling LEZ, public-testnet-v2 selling ZEC), refund journeys included."""
    if ZEC_PUBLIC:
        return None
    return "deterministic-local-devnet-v8" if zec_taker_sells_lez() else "deterministic-local-devnet-v6"


# The profiles whose corridors sign for NU7, the branch every Zebra the
# harness drives runs (Zebra 7 Regtest; public Testnet).
ZEC_NU7_PROFILES = {"deterministic-local-devnet-v5", "deterministic-local-devnet-v6",
                    "deterministic-local-devnet-v7", "deterministic-local-devnet-v8",
                    "public-testnet-v2", "public-testnet-v3"}


# LEZ_ZEC_CLAIM_AT_ONE_CONFIRMATION=1 (issue #130): zec-happy presses the Claim
# while the Zcash funding is one deep, below the actor's pre-reveal gate (two),
# expects the Node to report the claim queued with both counts, and only then
# mines the missing confirmation. Unset, the harness mines it before the press.
# The scenario zec-claim-at-one-confirmation does the same without the variable.
ZEC_CLAIM_AT_ONE = os.environ.get("LEZ_ZEC_CLAIM_AT_ONE_CONFIRMATION") == "1"


def zec_provision(swaps: int = 1, swap_id: str | None = None, add: bool = False, profile: str | None = None) -> dict:
    """What a Zcash scenario takes: `swaps` offers the Maker's CLI publishes on
    its running Node (zec_take_time_offers), each a corridor whose agreement
    facts are filled in after the scenario's own take (zec_taker_actor_config),
    when the two Nodes agree the swap. With `add` the offer joins the ones
    already published. `profile` names the ZEC profile the scenario needs its
    swap agreed under: the Nodes take under one profile (LEZ_ZEC_PROFILE,
    selling LEZ its twin), so a scenario that needs another one fails here and
    says how the Nodes are started for it. Returns the first corridor; every
    corridor is kept in ZEC_CORRIDORS.

    With LEZ_ZEC_REUSE_CORRIDOR=1 nothing is published: the facts of the
    taken swap `swap_id` are read from the Taker's swap directory (the desk
    journeys' host steps and the evidence export)."""
    if os.environ.get("LEZ_ZEC_REUSE_CORRIDOR") == "1":
        if not swap_id:
            raise Failure("LEZ_ZEC_REUSE_CORRIDOR=1 reads a swap the Taker already took: it needs its swap id")
        return zec_dynamic_corridor(swap_id, "")
    if profile and profile != zec_dynamic_profile():
        nodes = next((own for own, twin in ZEC_SELLING_LEZ_TWIN.items() if twin == profile), profile)
        raise Failure(f"this scenario takes under {profile}, the Nodes under {zec_dynamic_profile()}: start them with "
                      f"LEZ_ZEC_PROFILE={nodes} (up.sh; regress.sh does it for the tests that need it) and run "
                      "the harness with the same variable")
    return zec_take_time_offers(swaps, add)


def zec_taker_actor_config(receipt_output: str) -> str:
    """The take wrote an acceptance receipt naming the provisioned Taker actor config.
    A take-time corridor's receipt is known once its offer is taken: its facts
    are read then and filled into the corridor the scenario holds."""
    if receipt_output.startswith("take-time:"):
        offer_id = receipt_output.split(":", 1)[1]
        swaps = [s for s in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"]
                 if s.get("offer_id") == offer_id]
        if not swaps:
            raise Failure(f"the take-time offer {offer_id} was not taken")
        swaps.sort(key=lambda s: s["state"] in TERMINAL)
        facts = zec_dynamic_corridor(swaps[0]["swap_id"], offer_id)
        for corridor in ZEC_CORRIDORS:
            if corridor["offer_id"] == offer_id:
                corridor.update({key: value for key, value in facts.items() if key != "entry"})
        receipt_output = facts["receipt_output"]
    result = subprocess.run(node_command("taker", ["cat", receipt_output]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"no acceptance receipt at {receipt_output}: {result.stderr.strip()[:200]}")
    receipt = json.loads(result.stdout)
    log(f"  receipt: swap {receipt.get('swap_id')}, actor config {receipt.get('actor_config_file')}")
    return receipt["actor_config_file"]


# The Taker Node supervises its ZEC actor (activation, the LEZ lock, the
# observation of the Maker's legs); the harness never drives it on a happy
# path. ZEC_MANUAL_DRIVE=1 adds one hand drive per poll, for diagnosis of a
# Node whose supervisor is suspected, and the log says so.
MANUAL_DRIVE = os.environ.get("ZEC_MANUAL_DRIVE") == "1"


# The ZEC lane in words, per direction. Selling LEZ the Taker locks LEZ first,
# the Maker funds the Zcash HTLC, the Taker's Zcash claim reveals the secret
# and the Maker's follow-up LEZ claim completes the swap. Selling ZEC the Taker
# funds the Zcash HTLC first, the Maker locks LEZ, the Taker's LEZ claim
# reveals the secret and the Maker's follow-up Zcash claim completes the swap.
# Either way the Taker holds the secret, the Node offers it exactly one claim
# (the revealing one, on the Maker-funded leg), and the Zcash funding and its
# spend are what the harness checks on zebra.
def zec_taker_sells_lez() -> bool:
    return ROUTE["direction"] == "TakerSellsLez"


def zec_zcash_funder() -> str:
    return "Maker" if zec_taker_sells_lez() else "Taker"


def zec_zcash_claimant() -> str:
    return "Taker" if zec_taker_sells_lez() else "Maker"


def zec_taker_claims() -> str:
    return "Zcash" if zec_taker_sells_lez() else "LEZ"


def zec_flow() -> str:
    return ("(Taker LEZ lock → Maker Zcash funding → the Taker's revealing Zcash claim offered)" if zec_taker_sells_lez()
            else "(Taker Zcash funding → Maker LEZ lock → the Taker's revealing LEZ claim offered)")


def zec_poll_effect(config: str) -> dict | None:
    """The hand drive of one poll when ZEC_MANUAL_DRIVE=1; None otherwise."""
    return zec_drive(config) if MANUAL_DRIVE else None


def zec_actor_phase(config: str) -> str | None:
    """The Taker actor's durable phase, read without driving it."""
    status = zec_status(config)
    if not status or status.get("state") != "active":
        return None
    return status.get("phase")


def zec_take_or_resume(offer_id: str, stamp: str, suffix: str = "") -> str:
    """An offer is one take: when this offer was already taken (a rerun
    after a harness failure), the existing swap is resumed instead. `suffix`
    keeps the take request ids of one scenario's several takes apart."""
    for swap in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"]:
        if swap.get("offer_id") == offer_id and swap["state"] not in TERMINAL:
            log(f"  resuming swap {swap['swap_id'][:12]} already taken for {offer_id} ({swap['state']})")
            return swap["swap_id"]
    swap_id, _ = take(offer_id, stamp, suffix)
    return swap_id


def zec_drive(config: str) -> dict | None:
    """One `drive` of the Taker's ZEC actor; None when the actor refused (transient
    sidecar/chain reads) so the caller keeps polling."""
    result = subprocess.run(node_command("taker", ["/usr/local/bin/lez-zec-taker-actor",
                             "--config", config, "drive"]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL, timeout=300)
    text = result.stdout.strip()
    if result.returncode != 0 or not text:
        log(f"  drive: exit {result.returncode}: {(result.stderr.strip() or text)[-200:]}")
        return None
    try:
        return json.loads(text.splitlines()[-1])
    except ValueError:
        log(f"  drive: unparsable output: {text[-200:]}")
        return None


def zec_drive_exit(config: str) -> tuple[int, str]:
    """One `drive` of the Taker's ZEC actor, with its exit code and stderr: the
    balance refusal is exit 3 (`LEZ_DEPOSITOR_BALANCE_INSUFFICIENT_EXIT_CODE`)."""
    result = subprocess.run(node_command("taker", ["/usr/local/bin/lez-zec-taker-actor",
                             "--config", config, "drive"]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL, timeout=300)
    return result.returncode, result.stderr


NATIVE_TOKEN_PROGRAM = "1" * 32  # the native token program's account id, [0; 32] in Base58


def lez_native_balance_and_nonce(account: dict | None) -> tuple[int, int]:
    """The native balance and nonce of an account as LEZ v0.4.1's getAccount
    (sequencer or indexer) or getAccountAtBlock returns it: {"nonce": n,
    "data": {"actor_states": {<program>: <state>}}}, the state a byte array
    (sequencer) or base64 (indexer). The native balance is the 16-byte
    little-endian state under the native token program; none is 0, and an
    account the chain does not know (null) is (0, 0)."""
    if account is None:
        return 0, 0
    if not isinstance(account, dict) or "data" not in account or "nonce" not in account:
        raise Failure(f"not a LEZ v0.4.1 account: {json.dumps(account)[:160]}")
    state = account["data"].get("actor_states", {}).get(NATIVE_TOKEN_PROGRAM)
    if state is None:
        raw = b""
    elif isinstance(state, str):
        raw = base64.b64decode(state)
    else:
        raw = bytes(state)
    if len(raw) not in (0, 16):
        raise Failure(f"the native actor state is {len(raw)} bytes, not 16")
    return int.from_bytes(raw, "little"), int(account["nonce"])


def probe_inclusion(evidence: dict) -> str:
    """A probe's (lez-escrow-claim-probe, lez-custody-credit-probe) inclusion,
    as LEZ v0.4.1 classifies it by the receipt: `not_found`, `succeeded`, or
    `reverted` (included and charged, its action not applied)."""
    inclusion = evidence["inclusion"]
    if inclusion["outcome"] == "not_found":
        return "not included"
    return f"included in block {inclusion['block_id']}, {inclusion['outcome']}"


def require_probe_outcome(evidence: dict, moved: bool, what: str) -> None:
    """The v0.4.1 outcome of a probe's escrow effect. An effect the escrow
    must refuse is included, charged and reverted (ADR 0221, ADR 0223), and
    leaves the escrow's status and custody as they were; `not_found` only when
    the sequencer refused it at admission (its decision is not `accepted`),
    and `succeeded` is the effect taken. An effect that must move the escrow
    succeeded."""
    outcome = evidence["inclusion"]["outcome"]
    decision = evidence["submission"]["decision"]
    before, after = evidence["before"], evidence["after"]
    if moved:
        if outcome != "succeeded":
            raise Failure(f"{what} moved the escrow but its transaction reads {probe_inclusion(evidence)}")
        return
    if outcome == "succeeded":
        raise Failure(f"{what} was applied ({probe_inclusion(evidence)}): the escrow took it")
    if outcome == "not_found" and decision == "accepted":
        raise Failure(f"{what} was accepted by the sequencer and never included: LEZ v0.4.1 includes and reverts a "
                      "refused effect, so its refusal was not observed")
    if outcome not in {"reverted", "not_found"}:
        raise Failure(f"{what}: an inclusion outcome {outcome!r}")
    if (before["status"], before["custody_balance"]) != (after["status"], after["custody_balance"]):
        raise Failure(f"{what} reverted, yet the escrow went {before['status']} → {after['status']}, custody "
                      f"{before['custody_balance']} → {after['custody_balance']}")


def lez_account_balance(account_id: str) -> int:
    """The LEZ indexer's native balance of an account, over its published loopback port."""
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "getAccount", "params": [account_id]}).encode()
    request = urllib.request.Request(STACK_INDEXER_URL, data=body, headers={"content-type": "application/json"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return lez_native_balance_and_nonce(json.load(response)["result"])[0]


# What a role account pays LEZ itself for a swap, beside the lot: LEZ v0.4.1
# debits every user transaction's fee from the payer its FeeDeclaration names,
# a reverted one too (ADR 0221, ADR 0223): the receipt's fee_base + tip (the
# reserve's rest, its `refund`, goes back to the payer: lez/chain_state
# apply.rs, Phase 3). And an escrow's FundNative pays each aggregate account of
# the escrow's claim authority its fee budget (ClaimAuthority::fee_budgets:
# one for Bitcoin, the claim and the refund aggregate for Monero, none for
# Zcash; WITNESSED_FEE_BUDGET each). The settlement checks compare balances
# with exactly these added back (lez_settlement_balance), so the lot still
# moves them to the unit, and any other debit (a transfer, the fee of a
# transaction that is not the escrow's) still fails them. Each funding's
# budgets are checked against the escrow's state at its block, and each
# aggregate account must have received exactly its budget in that block.
LEZ_ESCROW_GAS_LIMIT = 100_000                 # lez_escrow::ESCROW_GAS_LIMIT
LEZ_ESCROW_TRANSACTION_BYTES_BOUND = 2_048     # lez_escrow::ESCROW_TRANSACTION_BYTES_BOUND
LEZ_FEE_PRICE_CEILING = 64                     # lez_escrow::FEE_PRICE_CEILING
LEZ_WITNESSED_FEE_BUDGET = (LEZ_ESCROW_GAS_LIMIT + LEZ_ESCROW_TRANSACTION_BYTES_BOUND) * LEZ_FEE_PRICE_CEILING
LEZ_ESCROW_FUND_NATIVE_TAG = 2                 # lez_escrow::Message::FundNative's borsh tag
LEZ_BLOCKS_PER_READ = 500
# through: the last block read; by_account: {payer: units} since the first read
# (the baseline: only differences between two readings mean anything);
# fundings: {payer: [(block, escrow, [aggregates])]} not yet checked;
# others: {payer: [(block, [other accounts], to program, fee)]}, transactions to
# anything but the escrow program, added back nowhere (lez_other_transactions)
_lez_spent: dict = {"through": None, "by_account": {}, "fundings": {}, "others": {}}
_B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


def b58encode(raw: bytes) -> str:
    number = int.from_bytes(raw, "big")
    text = ""
    while number:
        number, digit = divmod(number, 58)
        text = _B58[digit] + text
    return "1" * (len(raw) - len(raw.lstrip(b"\0"))) + text


def lez_escrow_program_base58() -> str:
    return b58encode(bytes.fromhex(escrow_program_id()))


def lez_indexer(method: str, params: list):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    request = urllib.request.Request(STACK_INDEXER_URL, data=body, headers={"content-type": "application/json"})
    with urllib.request.urlopen(request, timeout=60) as response:
        reply = json.load(response)
    if "error" in reply:
        raise Failure(f"the LEZ indexer's {method} failed: {json.dumps(reply['error'])[:200]}")
    return reply.get("result")


def lez_block_spending(block: dict, escrow_program: str, others: list | None = None) -> tuple[dict, list]:
    """What one finalized block's transactions to the escrow program took from
    their payers beside what they sent: ({payer: fee units}, [(payer, escrow,
    [aggregate accounts])] for each applied FundNative, whose budgets
    lez_check_funding checks and adds). A transaction to anything else adds
    nothing; it is appended to `others` as (payer, [the other accounts it
    declares], the program it calls, fee)."""
    body = block.get("body") or {}
    fees: dict = {}
    fundings = []
    for transaction, receipt in zip(body.get("transactions") or [], body.get("receipts") or []):
        message = ((transaction.get("Public") if isinstance(transaction, dict) else None) or {}).get("message") or {}
        payer = (message.get("fee") or {}).get("payer")
        root = message.get("root") or {}
        to = root.get("to") or {}
        if not payer:
            continue
        fee = receipt.get("fee") or {}
        debited = int(fee.get("fee_base", 0)) + int(fee.get("tip", 0))
        if to.get("program_account_id") != escrow_program:
            if others is not None:
                declared = sorted({entry["actor"]["account_id"]
                                   for entry in (message.get("public_context") or {}).get("actors") or []} - {payer})
                others.append((payer, declared, to.get("program_account_id"), debited))
            continue
        fees[payer] = fees.get(payer, 0) + debited
        data = root.get("message") or []
        if receipt.get("success") and data and data[0] == LEZ_ESCROW_FUND_NATIVE_TAG:
            aggregates = sorted({entry["actor"]["account_id"]
                                 for entry in (message.get("public_context") or {}).get("actors") or []
                                 if entry["actor"].get("program_account_id") == NATIVE_TOKEN_PROGRAM
                                 and entry["actor"]["account_id"] not in (payer, to["account_id"])})
            fundings.append((payer, to["account_id"], aggregates))
    return fees, fundings


def lez_escrow_fee_budgets(state: bytes) -> dict:
    """ClaimAuthority::fee_budgets() of a borsh EscrowState: {account (base58):
    budget}, the zero ones left out (lez/escrow/program/src/lib.rs)."""
    at = 1 + 32 + 32  # version, swap_id, terms_hash
    tag = state[at]
    at += 1
    u128 = lambda offset: int.from_bytes(state[offset:offset + 16], "little")
    if tag == 0:      # Sha256Preimage { secret_digest }
        budgets = []
    elif tag == 1:    # AggregateWitness { x_only_public_key, account_id, fee_budget }
        budgets = [(state[at + 32:at + 64], u128(at + 64))]
    elif tag == 2:    # XmrDualAdaptor { claim key, claim account, refund key, refund account, 4 x 32, punish_at, 2 budgets }
        tail = at + 8 * 32 + 8
        budgets = [(state[at + 32:at + 64], u128(tail)), (state[at + 96:at + 128], u128(tail + 16))]
    else:
        raise Failure(f"an escrow state with claim authority tag {tag}")
    return {b58encode(account): budget for account, budget in budgets if budget}


def lez_account_at(account_id: str, block_id: int) -> dict | None:
    return lez_indexer("getAccountAtBlock", [account_id, block_id])


def lez_check_funding(block_id: int, escrow: str, aggregates: list, escrow_program: str) -> int:
    """The fee budgets one applied FundNative paid: exactly the escrow state's
    ClaimAuthority::fee_budgets(), to the aggregate accounts it declares, each
    received in full in that block. Returns their sum."""
    account = lez_account_at(escrow, block_id) or {}
    state = ((account.get("data") or {}).get("actor_states") or {}).get(escrow_program)
    if state is None:
        raise Failure(f"no escrow state on {escrow} at block {block_id}")
    budgets = lez_escrow_fee_budgets(base64.b64decode(state) if isinstance(state, str) else bytes(state))
    if sorted(budgets) != aggregates:
        raise Failure(f"the funding of {escrow} at block {block_id} paid {aggregates}, "
                      f"its claim authority's budgets go to {sorted(budgets)}")
    for aggregate, budget in budgets.items():
        if budget != LEZ_WITNESSED_FEE_BUDGET:
            raise Failure(f"the escrow {escrow} carries a fee budget of {budget}, not {LEZ_WITNESSED_FEE_BUDGET}")
        received = (lez_native_balance_and_nonce(lez_account_at(aggregate, block_id))[0]
                    - lez_native_balance_and_nonce(lez_account_at(aggregate, block_id - 1))[0])
        if received != budget:
            raise Failure(f"the aggregate account {aggregate} received {received} at block {block_id}, "
                          f"its fee budget is {budget}")
    return sum(budgets.values())


def lez_spent_through(block_id: int) -> dict:
    """{account: units} the escrow transactions of blocks after the first
    reading through block_id took from each payer beside what they sent:
    their fees, and (lazily, lez_settlement_balance) checked funding budgets."""
    escrow_program = lez_escrow_program_base58()
    if _lez_spent["through"] is None or block_id < _lez_spent["through"]:
        _lez_spent.update(through=block_id, by_account={}, fundings={}, others={})  # the baseline (or a new chain)
    low = _lez_spent["through"] + 1
    while low <= block_id:
        high = min(block_id, low + LEZ_BLOCKS_PER_READ - 1)
        blocks = lez_indexer("getBlocks", [high + 1, high - low + 1]) or []
        ids = sorted(int(block["header"]["block_id"]) for block in blocks)
        if ids != list(range(low, high + 1)):
            raise Failure(f"the LEZ indexer served blocks {ids[:1]}..{ids[-1:]} for {low}..{high}")
        for block in blocks:
            others: list = []
            fees, fundings = lez_block_spending(block, escrow_program, others)
            for payer, declared, to_program, fee in others:
                _lez_spent["others"].setdefault(payer, []).append(
                    (int(block["header"]["block_id"]), declared, to_program, fee))
            for account, units in fees.items():
                _lez_spent["by_account"][account] = _lez_spent["by_account"].get(account, 0) + units
            for payer, escrow, aggregates in fundings:
                _lez_spent["fundings"].setdefault(payer, []).append(
                    (int(block["header"]["block_id"]), escrow, aggregates))
        _lez_spent["through"] = high
        low = high + 1
    return _lez_spent["by_account"]


def lez_other_transactions(account_id: str, after_block: int) -> list:
    """The account's finalized transactions after `after_block` to anything
    but the escrow program, (block, [the other accounts it declares], the
    program it calls, fee) each: what a
    scenario that sends one on purpose (a test hook's transfer) accounts for
    itself, fees included."""
    lez_spent_through(int(lez_indexer("getLastFinalizedBlockId", [])))
    return sorted(t for t in _lez_spent["others"].get(account_id, []) if t[0] > after_block)


def lez_theft_transfers(payer: str, recipient: str, after_block: int, count: int) -> int:
    """A test hook's nonce thefts (zec-maker-claim-collision, xmr-punish-replans,
    xmr-refund-after-punish-time):
    exactly `count` native transfers from `payer` to `recipient` after
    `after_block`, and no other transaction of `payer` outside the escrow.
    Returns the LEZ fees they cost `payer`."""
    thefts = lez_other_transactions(payer, after_block)
    if len(thefts) != count or any(to != [recipient] or program != NATIVE_TOKEN_PROGRAM
                                   for _, to, program, _ in thefts):
        raise Failure(f"{payer} sent {[(to, program) for _, to, program, _ in thefts]} beside its escrow "
                      f"transactions; {count} native transfers to {recipient} were expected")
    fees = sum(fee for *_, fee in thefts)
    log(f"  the {count} thefts cost {payer[:12]}… {fees} in LEZ fees")
    return fees


def lez_settlement_balance(account_id: str) -> int:
    """The account's finalized LEZ balance with exactly what it paid for its
    escrow transactions added back (lez_spent_through: fees; the fee budgets of
    its fundings, each checked by lez_check_funding). Compared between two
    readings, the difference is what it sent and received."""
    for _ in range(10):
        final = lez_indexer("getLastFinalizedBlockId", [])
        balance = lez_native_balance_and_nonce(lez_indexer("getAccount", [account_id]))[0]
        if lez_indexer("getLastFinalizedBlockId", []) == final:
            break
    else:
        raise Failure("LEZ finality moved under every read of a balance")
    spent = lez_spent_through(int(final))
    escrow_program = lez_escrow_program_base58()
    for block_id, escrow, aggregates in _lez_spent["fundings"].pop(account_id, []):
        spent[account_id] = spent.get(account_id, 0) + lez_check_funding(block_id, escrow, aggregates, escrow_program)
    return balance + spent.get(account_id, 0)


def zec_status(config: str) -> dict | None:
    """One `status` of the Taker's ZEC actor (durable phase, no chain access)."""
    result = subprocess.run(node_command("taker", ["/usr/local/bin/lez-zec-taker-actor",
                             "--config", config, "status"]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL, timeout=120)
    text = result.stdout.strip()
    if result.returncode != 0 or not text:
        return None
    try:
        return json.loads(text.splitlines()[-1])
    except ValueError:
        return None


def zec_replans(config: str) -> list[dict]:
    """The re-plans of the Taker actor's LEZ first lock (D1): one row per
    supersession with both nonces and both transaction ids, from the actor's
    status (`lez_first_lock_replans`, absent when none)."""
    status = zec_status(config) or {}
    return list(status.get("lez_first_lock_replans") or [])


def zec_log_replans(swap_id: str, config: str) -> list[dict]:
    replans = zec_replans(config)
    if not replans:
        log(f"  {swap_id[:12]}: the Taker re-planned its LEZ lock 0 times")
    for replan in replans:
        log(f"  {swap_id[:12]}: LEZ {replan.get('step')} re-plan {replan.get('replan_index')}: nonce "
            f"{replan.get('superseded_nonce')} → {replan.get('replanned_nonce')}, tx "
            f"{str(replan.get('superseded_transaction_id'))[:12]} → {str(replan.get('replanned_transaction_id'))[:12]}")
    return replans


def stamp_time(stamp_or_run_id: str) -> int:
    """The second a stamp was made in. A stamp is that second in ten digits,
    followed on lanes other than the first by the two-digit lane number that
    keeps ids apart on the shared LEZ chain; a run id ends in its stamp."""
    return int(stamp_or_run_id.rsplit("-", 1)[-1][:10])


def maker_effect_lines(swap_id: str, since: str) -> list[str]:
    """The Maker Node's effect lines for one swap, in order:
    `<command> → <outcome> <operation> (phase …, revision …, next …)`. Read
    from the Node's own log file (LEZ_NODE_LOG_FILE, compose.yaml): the
    container's output carries every module of the role's Basecamp, and
    Logos Delivery's lines split the Node's or rotate them away. A Node
    without the file (an older image) is read from the container's log since
    `since` (RFC 3339)."""
    result = subprocess.run(node_command("maker", ["cat", "/run/lez/maker/node.log"]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL, timeout=120)
    text = result.stdout
    if result.returncode != 0:
        text = node_log_since("maker", since)
    prefix = f"maker actor {swap_id}: "
    lines = []
    for line in text.splitlines():
        if prefix in line and " → " in line:
            lines.append(line.split(prefix, 1)[1].strip())
    return lines


def maker_funding_attempts(swap_id: str, since: str) -> tuple[int, int]:
    """(funding attempts, re-projections): the Maker's drives at
    taker_lock_confirmed up to and including the one that submitted the Zcash
    funding, and how many times it projected the Taker's first lock. D2 was a
    Maker that re-projected the same lock on every attempt and never funded."""
    attempts = 0
    reprojections = 0
    # The Maker's lock is the Zcash funding when the Taker sells LEZ and the
    # LEZ escrow funding (after its initialization) when the Taker sells ZEC.
    locked = "submitted zcash_fund" if zec_taker_sells_lez() else "submitted lez_fund"
    # A step resubmitted while it waits for inclusion (the same bytes, no
    # re-plan logged) is the designed idempotent recovery, not a new attempt:
    # each submitted operation counts once (2026-10-31, V3: lez_initialize and
    # lez_fund each went out twice on a lone swap).
    submitted: set[str] = set()
    for line in maker_effect_lines(swap_id, since):
        if "projected taker_first_lock" in line:
            reprojections += 1
        if line.startswith("drive → ") and "(phase taker_lock_confirmed" in line:
            operation = line.split(" (phase", 1)[0]
            if "→ submitted " in operation and "re-planned" not in line:
                if operation in submitted:
                    continue
                submitted.add(operation)
            attempts += 1
            if locked in line:
                break
    return attempts, reprojections


def zec_maker_claim_operations(swap_id: str, since: str) -> list[str]:
    """The claim operations the Maker Node's actor submitted for one swap, in
    order (lez_revealing_claim, zcash_followup_claim, lez_followup_claim)."""
    operations = []
    for line in maker_effect_lines(swap_id, since):
        for word in line.replace("(", " ").split():
            if word in {"lez_revealing_claim", "zcash_followup_claim", "lez_followup_claim", "zcash_revealing_claim"}:
                if "submitted" in line and word not in operations:
                    operations.append(word)
    return operations


def zec_describe(effect: dict | None) -> str:
    if not effect:
        return "drive refused"
    return " ".join(str(effect.get(k)) for k in ("outcome", "operation", "phase", "next_action") if effect.get(k))


def zec_spend_of(outpoint: tuple[str, int], from_height: int) -> tuple[str, int] | None:
    """The transaction in a zebra block at or above `from_height` that spends `outpoint`."""
    tip = int(zebra("getblockcount"))
    for height in range(from_height, tip + 1):
        block = zebra("getblock", [str(height), 1])
        for txid in block.get("tx") or []:
            raw = zebra("getrawtransaction", [txid, 1])
            for vin in raw.get("vin") or []:
                if vin.get("txid") == outpoint[0] and int(vin.get("vout", -1)) == outpoint[1]:
                    return txid, height
    return None


def zec_funding_confirmations(corridor: dict) -> int | None:
    """Confirmations of the Maker's Zcash funding, once it is in a block."""
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    if "funding_txid" not in corridor:
        found = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
        if found is None:
            return None
        corridor["funding_txid"] = found[0]
    raw = zebra("getrawtransaction", [corridor["funding_txid"], 1])
    return int(raw.get("confirmations") or 0)


# The ZEC waits read both Nodes every ZEC_POLL_SECONDS and mine what waits in
# zebra's mempool at once; a block for depth (zec_mining_policy) comes at most
# every ZEC_DEPTH_SECONDS, the cadence it always had: the actor's phase, which
# says whether depth is still wanted, moves on the Taker Node's own tick, and
# a faster cadence would spend blocks of the Zcash refund window on nothing.
ZEC_POLL_SECONDS = 3
ZEC_DEPTH_SECONDS = 10


def zec_mine_pending() -> None:
    if ZEC_PUBLIC:
        return  # Testnet miners include it
    pool = zebra("getrawmempool")
    if isinstance(pool, list) and pool:
        zebra_mine(1, f"mempool had {[t[:12] for t in pool]}")


def zec_mining_policy(phase: str | None, corridor: dict) -> None:
    """Mines at most one zebra block per poll, and only for a reason; `phase` is
    the Taker actor's durable phase (read, not driven). On the public lane
    depth comes from Testnet's own blocks."""
    if ZEC_PUBLIC:
        return
    height = int(zebra("getblockcount"))
    pool = zebra("getrawmempool")
    if isinstance(pool, list) and pool:
        zebra_mine(1, f"mempool had {[t[:12] for t in pool]}")
        return
    if zec_taker_sells_lez():
        # Selling LEZ the Taker reveals: its Zcash claim is sent only once the
        # Maker's funding is two deep (zcash_claim_context.rs MIN_PRE_REVEAL)
        # and only while the tip is more than the profile's reveal margin below
        # the refund height (sdk.rs ZcashRevealWindowClosed). Depth is mined
        # only for a funding that exists (before the Maker has funded there is
        # nothing to bury) and only up to those two confirmations: every block
        # spent here shortens the Taker's claim window, and past them nothing
        # waits on zebra depth (the claim's own block comes from the mempool).
        if phase in {"awaiting_maker_confirmations", "taker_lock_confirmed", "both_legs_locked"}:
            confirmations = zec_funding_confirmations(corridor)
            last_depth = corridor["zcash_refund_height"] - corridor.get("zcash_reveal_margin_blocks", 0)
            if confirmations is None:
                if not corridor.get("_logged_waiting_for_funding"):
                    log(f"  zebra at {height}: not mining, the Maker's Zcash funding is not out yet")
                    corridor["_logged_waiting_for_funding"] = True
            elif confirmations < 2 and height + 1 < last_depth:
                zebra_mine(1, f"Maker's funding has {confirmations} confirmation(s); the Taker's pre-reveal gate wants 2 "
                              f"(actor at {phase})")
            elif confirmations < 2 and not corridor.get("_logged_reveal_window"):
                log(f"  zebra at {height}: not mining, the Taker's reveal window ends below height {last_depth}")
                corridor["_logged_reveal_window"] = True
        return
    # With both legs locked the Taker reveals the secret only once its Zcash
    # funding is two deep (zcash_claim_context.rs MIN_PRE_REVEAL); the actor's
    # phase says nothing about that, so the depth is read from zebra itself.
    if phase == "both_legs_locked":
        confirmations = zec_funding_confirmations(corridor)
        if confirmations is not None and confirmations < 2 and height + 1 < corridor["zcash_refund_height"]:
            zebra_mine(1, f"Taker's funding has {confirmations} confirmation(s); the pre-reveal gate wants 2")
            return
    # Selling ZEC the funding is the Taker's own, in a block from the
    # start; past the two pre-reveal confirmations nothing waits on zebra
    # depth (the Maker locks LEZ, the Taker claims LEZ), and every block
    # mined here shortens the window the Maker's follow-up Zcash claim
    # needs (two swaps of one corridor share it).
    if phase in {"taker_lock_confirmed", "both_legs_locked"}:
        confirmations = zec_funding_confirmations(corridor)
        if confirmations is not None and confirmations < 2 and height + 1 < corridor["zcash_refund_height"]:
            zebra_mine(1, f"Taker's funding has {confirmations} confirmation(s); the pre-reveal gate wants 2")


def zec_wait_until(swap_id: str, config: str, states: set[str], timeout: int, corridor: dict,
                   describe: str = "", mine_pending_only: bool = False) -> dict:
    """Polls both Nodes until the Taker's state is in `states`; the Taker Node's
    supervisor drives the actor meanwhile, the harness only mines zebra for a
    reason. With `mine_pending_only` a zebra block is generated only to include
    what waits in the mempool, never for depth: the Maker's funding then stays
    at one confirmation, below the pre-reveal gate, which is the refund
    journeys' setup."""
    timeout = zec_timeout(timeout)
    wait = Wait(f"the Taker's {swap_id[:12]} to reach {'/'.join(sorted(states))} {describe}".rstrip(), timeout)
    next_depth = 0.0
    while wait.running():
        effect = zec_poll_effect(config)
        phase = (effect or {}).get("phase") or zec_actor_phase(config)
        view = taker_view(swap_id)
        state = view["state"]
        reason = view.get("attention_reason") or view.get("last_failure_class")
        described = zec_describe(effect) if effect else f"actor at {phase or '-'}"
        wait.note((state, described, reason),
                  lambda: f"taker {state} (gen {view.get('progress_generation')}{', ' + reason if reason else ''}) "
                          f"| {described} | maker {maker_phase(swap_id)} | zebra {zebra('getblockcount')}")
        if state in states:
            # The Node offers the Taker's revealing claim once both legs are
            # locked, which can be while the Zcash funding (the Taker's own
            # selling ZEC, the Maker's selling LEZ) is one deep, before the
            # actor's pre-reveal gate (two confirmations) lets it run. A caller
            # that mines nothing afterwards (zec-survivor stops the Taker right
            # after its claim) would leave that claim refused and never retried.
            # Selling LEZ the block must also leave the Taker's reveal window
            # open (the profile's reveal margin below the refund height).
            if state == "claim_available" and not ZEC_PUBLIC and not mine_pending_only:
                confirmations = zec_funding_confirmations(corridor)
                last_depth = corridor["zcash_refund_height"] - corridor.get("zcash_reveal_margin_blocks", 0)
                if (confirmations is not None and confirmations < 2
                        and int(zebra("getblockcount")) + 1 < last_depth):
                    zebra_mine(1, f"{zec_zcash_funder()}'s funding has {confirmations} confirmation(s); "
                                  "the pre-reveal gate wants 2")
            return view
        if state in TERMINAL:
            raise Failure(f"swap {swap_id[:12]} ended in {state}{' (' + reason + ')' if reason else ''} "
                          f"while waiting for {sorted(states)} {describe}")
        if mine_pending_only or time.time() < next_depth:
            zec_mine_pending()
        else:
            zec_mining_policy(phase, corridor)
            next_depth = time.time() + ZEC_DEPTH_SECONDS
        time.sleep(ZEC_POLL_SECONDS)
    raise wait.failure()


def scenario_zec_happy(stamp: str) -> dict:
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    return zec_happy_after_take(stamp, since, swap_id, corridor)


def zec_happy_after_take(stamp: str, since: str, swap_id: str, corridor: dict,
                         claim_at_one: bool = ZEC_CLAIM_AT_ONE) -> dict:
    """The happy ZEC swap from a take on: both locks, the one claim, completion
    on both Nodes and the Maker's restart after it. With `claim_at_one` the
    Claim is pressed while the Zcash funding is one deep (issue #130)."""
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    # The Taker's first lock and the Maker's lock, driven and observed by the
    # Taker Node's supervisor; the Node then offers the Taker its one claim,
    # the revealing one on the Maker-funded leg (Zcash selling LEZ).
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                           describe=zec_flow(), mine_pending_only=claim_at_one)
    funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
    if funding is None:
        raise Failure("claim_available, but no zebra block spends the provisioned coinbase outpoint")
    log(f"  {zec_zcash_funder()}'s Zcash funding {funding[0]} is in zebra block {funding[1]}")
    result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                   "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                  timeout=300)
    log(f"  Taker claimed {zec_taker_claims()} (replay={result.get('was_replay')})")
    if claim_at_one:
        zec_claim_queued_at_one_confirmation(swap_id, corridor)
    # The Zcash claim (the Taker's revealing one selling LEZ, or the Maker's
    # follow-up after the Taker's revealing LEZ claim) sits in zebra's mempool
    # until a block is generated; the actors observe it on their next drive.
    # Selling LEZ the Maker's actor then claims LEZ with the preimage it read
    # from that claim, and the swap completes on both Nodes.
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
    claim_tx = zec_spend_of((funding[0], 0), funding[1])
    if claim_tx is None:
        raise Failure("the Taker reports completed, but no zebra block spends the funding output")
    log(f"  {zec_zcash_claimant()}'s Zcash claim {claim_tx[0]} is in zebra block {claim_tx[1]}")
    maker_claims = zec_maker_claim_operations(swap_id, since)
    log(f"  the Maker's actor submitted {maker_claims or 'no claim operation it logged'}")
    if zec_taker_sells_lez() and "lez_revealing_claim" in maker_claims:
        raise Failure(f"selling LEZ the Maker submitted a revealing LEZ claim ({maker_claims}): the Taker must reveal first")
    wait_completed(swap_id, timeout=600)
    # The Maker's ZEC recovery store re-validates every stored claim journal
    # with the daemon's claim key on each start, so a Maker that completed a
    # ZEC swap must come back on the same key and still report it completed.
    log("  restarting the Maker Node after the completed swap (claim-journal revalidation)")
    node_restart("maker")
    wait_healthy("maker")
    view = maker_view(swap_id)
    if view.get("schedule_state") != "terminal" or maker_phase(swap_id) != "completed":
        raise Failure(f"after a restart the Maker reports {swap_id[:12]} as {maker_phase(swap_id)} "
                      f"({view.get('schedule_state')}), not completed/terminal")
    log("  Maker restarted and still reports the swap completed")
    # D1 acceptance on a lone swap: the Maker locked in one or two attempts
    # (the second only when its first drive saw the lock before its depth;
    # selling ZEC its LEZ lock is two submissions, initialization and funding,
    # so one more) and the Taker never re-planned its LEZ lock (no other swap
    # took its nonce; selling ZEC it has none).
    maker_attempts, reprojections = maker_funding_attempts(swap_id, since)
    replans = zec_log_replans(swap_id, config)
    most = 2 if zec_taker_sells_lez() else 3
    log(f"  Maker lock attempt count {maker_attempts} (projected the Taker's lock {reprojections} time(s); "
        f"{view.get('attempt_count')} supervisor attempts over the swap); Taker LEZ re-plan count {len(replans)}")
    if maker_attempts < 1 or maker_attempts > most or reprojections != 1:
        raise Failure(f"the Maker needed {maker_attempts} lock attempts and projected the Taker's lock "
                      f"{reprojections} time(s) for a lone swap; 1–{most} and 1 expected")
    if replans:
        raise Failure(f"the Taker re-planned its LEZ lock {len(replans)} times on a lone swap; 0 expected")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"], "offer_id": corridor["offer_id"],
            "maker_restart_after_completion": "completed",
            "maker_funding_attempt_count": maker_attempts, "maker_taker_lock_projections": reprojections,
            "taker_lez_replans": replans,
            "zcash_funding": {"transaction_id": funding[0], "height": funding[1]},
            "zcash_claim": {"transaction_id": claim_tx[0], "height": claim_tx[1]},
            "maker_claim_operations": maker_claims,
            "zcash_refund_height": corridor["zcash_refund_height"]}


# zec-slow-funding: the Maker's Zcash funding held unmined in zebra's mempool.
ZEC_SLOW_FUNDING_HOLD_SECONDS = int(os.environ.get("LEZ_ZEC_SLOW_FUNDING_HOLD_SECONDS", "75"))
# The second-lock lookup once covered predecessor revisions 1 to 16 only, so
# the hold must carry the Maker's journal well past revision 17.
ZEC_SLOW_FUNDING_MIN_REVISION = 24
# The journal grows with the Maker's drives, whose pace depends on the host
# (24 revisions in 75 s on one host, 21 on another): past the hold the funding
# stays unmined until the journal is past the minimum, at most this long in
# all. Nothing is mined meanwhile, so the Zcash refund height does not come
# nearer; the LEZ refund time is minutes further.
ZEC_SLOW_FUNDING_MAX_HOLD_SECONDS = 240


def zec_mempool_spend_of(outpoint: tuple[str, int]) -> str | None:
    """The transaction in zebra's mempool that spends `outpoint`, if any."""
    for txid in zebra("getrawmempool") or []:
        raw = zebra("getrawtransaction", [txid, 1])
        if any(vin.get("txid") == outpoint[0] and int(vin.get("vout", -1)) == outpoint[1]
               for vin in raw.get("vin") or []):
            return txid
    return None


def zec_maker_active_revision(swap_id: str) -> int | None:
    """The active revision of the Maker's ZEC recovery journal for `swap_id`
    (zec_sdk_agreements in the Maker actor's store,
    /var/lib/lez/zec/actors/<actor>/maker/state/actor.sqlite3, read only; the
    Node's own maker.sqlite3 keeps the agreement at revision 0); None before
    the Maker has accepted the agreement."""
    reader = ("import glob,sqlite3,sys\n"
              "ids=sorted({sys.argv[1], sys.argv[1].removeprefix('zec-'), 'zec-'+sys.argv[1].removeprefix('zec-')})\n"
              "rows=[]\n"
              "for p in ['/var/lib/lez/maker/maker.sqlite3']+glob.glob('/var/lib/lez/zec/actors/*/maker/state/actor.sqlite3'):\n"
              "    c=sqlite3.connect('file:'+p+'?mode=ro',uri=True)\n"
              "    if c.execute(\"SELECT count(*) FROM sqlite_master WHERE name='zec_sdk_agreements'\").fetchone()[0]:\n"
              "        rows+=[r[0] for r in c.execute(\"SELECT active_revision FROM zec_sdk_agreements WHERE local_role='maker'\""
              "\" AND swap_id IN (%s)\" % ','.join('?'*len(ids)), ids)]\n"
              "print(max(rows) if rows else '')\n")
    read = subprocess.run(["docker", "exec", NODES["maker"][0], "python3", "-c", reader, swap_id],
                          capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if read.returncode != 0:
        raise Failure(f"cannot read the Maker's ZEC journal: {read.stderr.strip()[-200:]}")
    value = read.stdout.strip()
    return int(value) if value else None


def scenario_zec_slow_funding(stamp: str) -> dict:
    """Selling LEZ, the Maker's Zcash funding confirms slowly: it is held in
    zebra's mempool, nothing mined, for ZEC_SLOW_FUNDING_HOLD_SECONDS and on
    until the Maker's journal is past ZEC_SLOW_FUNDING_MIN_REVISION (at most
    ZEC_SLOW_FUNDING_MAX_HOLD_SECONDS in all), while the Maker drives at its
    requeue and re-observes the Taker's LEZ lock one block deeper on each
    drive, committing a revision each time. The hold must carry the Maker's
    journal past ZEC_SLOW_FUNDING_MIN_REVISION. Then the
    funding is mined, and the Maker's LEZ claim must still find its second
    lock: the Taker claims the Zcash, the Maker claims the LEZ with the
    revealed preimage, and both Nodes complete."""
    if not zec_taker_sells_lez():
        raise Failure("zec-slow-funding is a selling-LEZ scenario: the Maker funds Zcash second")
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    # Nothing is mined until the Maker's funding, the spend of the provisioned
    # outpoint, waits in the mempool (a mempool may also hold an earlier
    # swap's transaction, which a reset leaves there).
    wait = Wait(f"the Maker's Zcash funding of {swap_id[:12]} in zebra's mempool (nothing mined)", zec_timeout(900))
    funding_txid = None
    while wait.running():
        funding_txid = zec_mempool_spend_of(outpoint)
        if funding_txid:
            break
        view = taker_view(swap_id)
        if view["state"] in TERMINAL:
            raise Failure(f"{swap_id[:12]} ended {view['state']} before the Maker funded")
        wait.note(view["state"], lambda: f"taker {view['state']} | maker {maker_phase(swap_id)} | "
                                         f"Maker journal revision {zec_maker_active_revision(swap_id)}")
        time.sleep(2)
    else:
        raise wait.failure()
    start_revision = zec_maker_active_revision(swap_id)
    log(f"  the Maker's Zcash funding {funding_txid[:12]} waits in the mempool at zebra {zebra('getblockcount')}; "
        f"Maker journal revision {start_revision}; holding it unmined for {ZEC_SLOW_FUNDING_HOLD_SECONDS} s")
    held = time.time()
    samples = []
    while time.time() - held < ZEC_SLOW_FUNDING_HOLD_SECONDS or (
            time.time() - held < ZEC_SLOW_FUNDING_MAX_HOLD_SECONDS
            and (samples[-1] if samples else start_revision or 0) < ZEC_SLOW_FUNDING_MIN_REVISION):
        time.sleep(10)
        if funding_txid not in (zebra("getrawmempool") or []):
            raise Failure(f"the funding {funding_txid[:12]} left the mempool during the hold although nothing was mined")
        samples.append(zec_maker_active_revision(swap_id))
        log(f"  [{time.time() - held:.0f} s held] Maker journal revision {samples[-1]}, taker "
            f"{taker_view(swap_id)['state']}, maker {maker_phase(swap_id)}")
    held_for = round(time.time() - held)
    revision = zec_maker_active_revision(swap_id)
    if revision is None or revision < ZEC_SLOW_FUNDING_MIN_REVISION:
        raise Failure(f"after {held_for} s with the funding unmined the Maker's journal is at "
                      f"revision {revision}, not past {ZEC_SLOW_FUNDING_MIN_REVISION - 1}: the hold did not reproduce "
                      "the slow funding")
    log(f"  the {held_for} s hold carried the Maker's journal from revision {start_revision} to {revision}; mining the funding")
    zebra_mine(1, f"the Maker's funding {funding_txid[:12]}, after the hold")
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=1200, corridor=corridor,
                          describe="(the funding mined after the hold)")
    funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
    if funding is None or funding[0] != funding_txid:
        raise Failure(f"claim_available, but the block spending the provisioned outpoint is {funding}, "
                      f"not the held funding {funding_txid[:12]}")
    result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                   "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                  timeout=300)
    log(f"  Taker claimed {zec_taker_claims()} (replay={result.get('was_replay')})")
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
    wait_completed(swap_id, timeout=600)
    maker_claims = zec_maker_claim_operations(swap_id, since)
    if "lez_followup_claim" not in maker_claims:
        raise Failure(f"both Nodes completed, but the Maker's actor logged {maker_claims or 'no claim'}, "
                      "not its LEZ follow-up claim")
    final_revision = zec_maker_active_revision(swap_id)
    log(f"  the Maker claimed the LEZ after its journal passed revision {revision} "
        f"(now {final_revision}): {maker_claims}; both Nodes completed")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "offer_id": corridor["offer_id"], "hold_seconds": held_for,
            "maker_revision_before_hold": start_revision, "maker_revision_at_mining": revision,
            "maker_revision_samples": samples, "maker_revision_final": final_revision,
            "zcash_funding": {"transaction_id": funding[0], "height": funding[1]},
            "maker_claim_operations": maker_claims}


def scenario_zec_claim_at_one_confirmation(stamp: str) -> dict:
    """Issue #130: zec-happy with the Claim pressed while the Zcash funding is
    one deep. The harness mines only what waits in zebra's mempool until the
    Node offers the claim, presses it, requires the Node's `queued` answer with
    the required and actual confirmations, then mines the second confirmation
    and requires completion as zec-happy does."""
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    return {**zec_happy_after_take(stamp, since, swap_id, corridor, claim_at_one=True),
            "claim_pressed_at_one_confirmation": True}


def zec_claim_queued_at_one_confirmation(swap_id: str, corridor: dict) -> None:
    """Issue #130: a Claim pressed with the Zcash funding one deep is admitted
    and held by the actor's pre-reveal gate; the Node says it is queued, with
    the required and actual confirmations, and nothing is sent until a block
    makes the funding two deep (the caller then waits for completion)."""
    confirmations = zec_funding_confirmations(corridor)
    if confirmations != 1:
        raise Failure(f"the claim was pressed with the funding {confirmations} deep, not one")
    view = taker_view(swap_id)
    outcome = view.get("last_outcome") or {}
    expected = {"kind": "zcash_funding_confirmations", "chain": "zcash",
                "confirmations": 1, "required_confirmations": 2}
    if view["state"] != "claim_in_progress" or outcome.get("outcome") != "queued" \
            or outcome.get("waiting_for") != expected:
        raise Failure(f"a claim pressed at one confirmation reads {view['state']} with last outcome {outcome}, "
                      f"not claim_in_progress, queued, waiting for {expected}")
    log(f"  the Node reports the claim queued: {outcome['waiting_for']} (last failure class "
        f"{view.get('last_failure_class')}); mining the second confirmation")
    zebra_mine(1, "the funding's second confirmation, which the pre-reveal gate waits for")


# ---- the take-time Zcash agreement (zec_reserve_v1, docs/sdk-lez-zec.md) ------------
# No corridor: the Maker publishes a Zcash offer with its CLI on its running
# Node, the Taker takes it with its CLI, and the two Nodes compose the agreement
# over Chat. Only the funder's Zcash output is the harness's to provide.

# The profile the Nodes take under: node-entrypoint.sh's zec-role.json, from
# LEZ_ZEC_PROFILE (compose.yaml; regress.sh's zec-v6 group switches it).
# On the public lane the Nodes run with public-testnet-v2 (selling LEZ its
# twin public-testnet-v3).
ZEC_DYNAMIC_PROFILE = os.environ.get("LEZ_ZEC_PROFILE", "public-testnet-v2" if ZEC_PUBLIC else "deterministic-local-devnet-v5")
ZEC_PROFILE_REFUND_BLOCKS = {"deterministic-local-devnet-v5": 8, "deterministic-local-devnet-v6": 8,
                             "deterministic-local-devnet-v7": 16, "deterministic-local-devnet-v8": 16,
                             "public-testnet-v2": 3_700, "public-testnet-v3": 95}
# Each ZEC profile admits one direction (ADR 0216): selling LEZ the Nodes take
# under the Taker-reveals-first twin of the profile they run with
# (local_poc.rs LocalPocProfile::for_direction).
ZEC_SELLING_LEZ_TWIN = {"deterministic-local-devnet-v5": "deterministic-local-devnet-v7",
                        "deterministic-local-devnet-v6": "deterministic-local-devnet-v8",
                        "public-testnet-v2": "public-testnet-v3"}


def zec_dynamic_profile() -> str:
    """The profile a take-time swap in this run's direction is agreed under."""
    if zec_taker_sells_lez():
        return ZEC_SELLING_LEZ_TWIN.get(ZEC_DYNAMIC_PROFILE, ZEC_DYNAMIC_PROFILE)
    return ZEC_DYNAMIC_PROFILE


def zec_dynamic_profile_facts() -> dict:
    """The profile facts a take-time corridor carries, as zec_provision's do."""
    profile = zec_dynamic_profile()
    return {"profile": profile, "lez_refund_delay_seconds": zec_profile_refund_delay(profile),
            "required_margin_seconds": zec_profile_margin(profile),
            "zcash_reveal_margin_blocks": zec_profile_reveal_margin_blocks(profile)}


# What the Zcash funder's output must cover beside the lot: the funding fee
# and the smallest change (local_poc.rs FUNDING_FEE_ZATOSHIS, MINIMUM_CHANGE_ZATOSHIS).
ZEC_FUNDING_OVERHEAD_ZATOSHIS = 11_000


def zec_public_taker_funds() -> dict:
    """The public lane moves no coins between the parties' keys: selling ZEC
    the Taker funds from its own Zcash key, which its owner paid. The Node
    says what that key can fund from (taker_wallet_balances_v1 {zcash: true});
    without a mature output that covers the lot the lane stops here and names
    the address to pay."""
    view = call("taker", "taker_wallet_balances_v1", {"schema_version": 1, "zcash": True}).get("zcash") or {}
    need = ZEC_FOREIGN_UNITS + ZEC_FUNDING_OVERHEAD_ZATOSHIS
    usable = [o for o in view.get("outputs") or []
              if o.get("mature") and not o.get("committed") and int(o.get("value_zatoshis", 0)) >= need]
    if not usable:
        raise Failure(f"the Taker's own Zcash key ({view.get('address') or 'its address is unread'}, funder search "
                      f"{view.get('state', 'unanswered')}) holds no mature, uncommitted output of at least {need} "
                      "zatoshis: its owner pays that address first; the public lane pays no key from another")
    log(f"  the Taker's own Zcash key {view.get('address')} holds {len(usable)} output(s) that can fund the "
        f"{ZEC_FOREIGN_UNITS}-zatoshi lot")
    return view


def zec_dynamic_fund_taker() -> None:
    """Selling ZEC the Taker funds from its own key. Zebra mines to the Maker's,
    so the Maker's key pays the Taker's once (zec-local-poc-transfer in the
    Taker's container, the Maker key there only for the payment), and 100
    blocks make the payment a funder output (local_poc.rs: every Regtest
    candidate waits out coinbase maturity). On the public lane nothing is
    paid: the Taker's key must already hold the lot (zec_public_taker_funds)."""
    if ZEC_PUBLIC:
        zec_public_taker_funds()
        return
    container = NODES["taker"][0]
    # The test payer (feature test-payer) is in every Taker image, a release
    # one too: an image without it is older than that, or built by hand.
    if subprocess.run(["docker", "exec", container, "sh", "-c", "command -v zec-local-poc-transfer"],
                      capture_output=True, check=False, stdin=subprocess.DEVNULL).returncode != 0:
        raise Failure(f"{container} has no zec-local-poc-transfer, the test payer every Taker image carries "
                      "(from-scratch.sh, release-images.yml): selling ZEC the harness cannot pay the Taker's "
                      "Zcash key; rebuild or pull the Taker image")
    key = (LANE_RUNTIME / "lez" / "maker" / "zcash.key").read_bytes()
    subprocess.run(["docker", "exec", "-i", container, "sh", "-c", "umask 077; cat >/tmp/zec-payer.key"],
                   input=key, capture_output=True, check=True)
    try:
        # The container's LEZ_ZEBRA_COOKIE_FILE (compose.yaml): the zebra
        # service's cookie, which the payer sends like the Taker's actors.
        paid = subprocess.run(["docker", "exec", container, "sh", "-c",
                               'exec zec-local-poc-transfer ${LEZ_ZEBRA_COOKIE_FILE:+--zebra-cookie-file '
                               '"$LEZ_ZEBRA_COOKIE_FILE"} "$@"', "zec-local-poc-transfer",
                               "--zebra-endpoint", "http://127.0.0.1:18232",
                               "--from-zcash-key-file", "/tmp/zec-payer.key",
                               "--to-zcash-key-file", "/var/lib/lez/zec/zcash.key",
                               "--value-zatoshis", str(ZEC_FOREIGN_UNITS + 20_000)],
                              capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    finally:
        subprocess.run(["docker", "exec", container, "rm", "-f", "/tmp/zec-payer.key"], check=False)
    if paid.returncode != 0:
        raise Failure(f"paying the Taker's Zcash key failed: {paid.stderr.strip()[-300:]}")
    log(f"  the Maker's key paid the Taker's: {json.loads(paid.stdout)['transaction_id'][:16]}…")
    zebra_mine(1, "the payment to the Taker's key")
    zebra_mine(100, "the Taker's payment matures into a funder output")


def zec_dynamic_corridor(swap_id: str, offer_id: str) -> dict:
    """The facts zec_happy_after_take reads from a corridor, here from the Taker's
    take-time swap directory: its receipt path, the funder's committed outpoint
    and the Zcash anchor the Maker fixed. The run id ends in the LEZ anchor,
    where the agreement's LEZ refund delay starts."""
    reader = ("import glob,json,sys\n"
              "for p in glob.glob('/var/lib/lez/taker/btc/swaps/*/zec-taker-prepared.json'):\n"
              "    e=json.load(open(p))\n"
              "    if e['swap_id']!=sys.argv[1]: continue\n"
              "    r=json.load(open(p.replace('zec-taker-prepared.json','zec-taker-reserve.json')))\n"
              "    print(json.dumps({'receipt_output':e['receipt_output'],'response':r['response'],"
              "'taker_funding':r['request']['taker_funding'],'offer_id':r['request']['offer_id']}))\n")
    read = subprocess.run(node_command("taker", ["python3", "-c", reader, swap_id]),
                          capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    # A desk journey may have the Taker's Node stopped (zec-survivor): the
    # facts read once are kept on the host and reused.
    cached = runtime_child(LANE_RUNTIME / "zec" / "take-time", f"{swap_id}.json")
    if read.returncode == 0 and read.stdout.strip():
        cached.parent.mkdir(parents=True, exist_ok=True)
        cached.write_text(read.stdout)
    elif cached.is_file():
        read = subprocess.CompletedProcess(read.args, 0, cached.read_text(), "")
    else:
        raise Failure(f"the Taker has no take-time swap {swap_id[:12]}: {read.stderr.strip()[:200]}")
    facts = json.loads(read.stdout)
    response = facts["response"]
    funding = response["maker_funding"] or facts["taker_funding"]
    anchor = int(response["zcash_anchor_height"])
    corridor = {"run_id": f"take-time-{response['lez_anchor_unix_seconds']}", "entry": 0,
                "offer_id": offer_id or facts["offer_id"], "swap_id": swap_id,
                **zec_dynamic_profile_facts(),
                "receipt_output": facts["receipt_output"],
                "zebra_tip_at_provisioning": anchor - 1,
                "zcash_refund_height": anchor + ZEC_PROFILE_REFUND_BLOCKS[zec_dynamic_profile()],
                "funding_outpoints": [{"transaction_id": bytes(funding["transaction_id"]).hex(),
                                       "output_index": int(funding["output_index"])}]}
    log(f"  take-time agreement: {zec_zcash_funder()} funds {corridor['funding_outpoints'][0]['transaction_id'][:16]}…"
        f":{funding['output_index']}, Zcash anchor {anchor}, refund height {corridor['zcash_refund_height']}")
    ZEC_CORRIDOR.clear()
    ZEC_CORRIDOR.update(corridor)
    return corridor


def zec_dynamic_publish(stamp: str, offers: list[tuple[str, str]], offer_ttl_seconds: int = 3600) -> None:
    """The Maker's CLI enables this direction's Zcash route at the lot's price
    and publishes each (request id, offer id) on its running Node, each offer
    valid for `offer_ttl_seconds`."""
    route = ["--pair", "zcash", "--direction", "taker-sells-lez" if zec_taker_sells_lez() else "taker-sells-foreign"]
    revision = lambda records: next((["--expected-revision", str(r["revision"])] for r in records
                                     if r["value"]["route"] == ROUTE), [])
    # A price needs its route configured and an enabled route needs its price:
    # on a Maker that has never priced this route, it is saved disabled first.
    for enabled in ("false", "true"):
        maker_cli("configure-pair", "--request-id", f"e2e-zecdyn-pair-{stamp}-{enabled}", *revision(maker_cli("pairs")),
                  *route, "--enabled", enabled, "--price-source", "local", "--minimum-foreign-units",
                  str(ZEC_FOREIGN_UNITS), "--maximum-foreign-units", str(ZEC_FOREIGN_UNITS),
                  "--offer-ttl-seconds", str(offer_ttl_seconds))
        if enabled == "false":
            maker_cli("set-local-price", "--request-id", f"e2e-zecdyn-price-{stamp}", *revision(maker_cli("prices")),
                      *route, "--lez-units-per-lot", "1", "--foreign-units-per-lot",
                      str(ZEC_FOREIGN_UNITS // ZEC_LEZ_UNITS))
    for request_id, offer_id in offers:
        maker_cli("publish-offer", "--request-id", request_id, "--offer-id", offer_id, *route)
        log(f"  Maker CLI published {offer_id} on its running Node")


# Regtest coinbases halve every 816 blocks (2.08, 1.04, 0.52 ZEC …) and a lane's
# Zebra outlives the LEZ chains: past this height the Maker's key is no longer
# mined outputs a 1 ZEC lot can be funded from, nor the payment to the Taker's
# key. Such a chain is reset: the same genesis, a new chain.
ZEBRA_WORN_HEIGHT = 1500


def zec_renew_worn_zebra() -> None:
    """Between tests (never beside a live swap): a lane's worn Zcash chain reset
    by its Zcash Node desk (Reset chain: zebrad_module stopped, its chain
    deleted, started again) and mined past coinbase maturity."""
    if ZEC_PUBLIC:
        return
    height = int(zebra("getblockcount"))
    if height < ZEBRA_WORN_HEIGHT:
        # a renewed chain mined past maturity
        if height < 110:
            zebra_mine(110 - height, "coinbase maturity on a new chain")
        return
    container = f"{PREFIX}-zebra"
    log(f"  zebra at {height} is worn (coinbases halve every 816 blocks): resetting {container}'s chain")
    subprocess.run(["docker", "exec", container, "node", "/opt/lez-zcash-reset-chain.mjs"],
                   check=True, capture_output=True, stdin=subprocess.DEVNULL)
    deadline = time.time() + 120
    while True:
        try:
            if int(zebra("getblockcount")) < ZEBRA_WORN_HEIGHT:
                break
        except Failure:
            pass
        if time.time() > deadline:
            raise Failure(f"{container}'s chain was not reset within 120 s")
        time.sleep(2)
    zebra_mine(110, "coinbase maturity on the renewed chain")


def zec_fund() -> None:
    """What a take-time Zcash swap needs before its offer: a Zebra whose
    coinbases still fund the lot and, selling ZEC, one payment to the Taker's key."""
    zec_renew_worn_zebra()
    if not zec_taker_sells_lez():
        zec_dynamic_fund_taker()


def zec_take_time_offers(swaps: int, add: bool) -> dict:
    """zec_provision's offers: the funder made able to fund (selling ZEC, one
    payment to the Taker's key per offer) and `swaps` offers published, each a
    corridor whose agreement facts zec_taker_actor_config fills in after the
    scenario's own take. The first publication's request id is
    zec-devnet-publish-<run stamp>, which zec-replay and zec-wrong-inputs reuse.
    With `add` the offer joins the live corridors."""
    stamp = str(int(time.time())) + (f"{int(os.environ['LEZ_LANE']):02d}" if os.environ.get("LEZ_LANE", "1") != "1" else "")
    if not add:
        zec_renew_worn_zebra()
    for _ in range(swaps if not zec_taker_sells_lez() else 0):
        zec_dynamic_fund_taker()
    offers = [(f"zec-devnet-publish-{stamp}{'-' + str(index) if index else ''}",
               f"offer-e2e-zectt-{stamp}{'-' + str(index) if index else ''}") for index in range(swaps)]
    zec_dynamic_publish(stamp, offers)
    corridors = [{"run_id": f"take-time-{stamp}", "entry": index, "offer_id": offer_id, "swap_id": None,
                  **zec_dynamic_profile_facts(),
                  "receipt_output": f"take-time:{offer_id}", "funding_outpoints": []}
                 for index, (_, offer_id) in enumerate(offers)]
    if not add:
        ZEC_CORRIDORS.clear()
    ZEC_CORRIDORS.extend(corridors)
    return ZEC_CORRIDORS[0]


def scenario_zec_dynamic_happy(stamp: str) -> dict:
    """F9/U5: a Zcash swap driven through both CLIs, no Node recreated. The Maker's
    CLI configures the Zcash route, sets its price and publishes an offer on
    the running Node; the Taker's CLI lists and takes it; the Nodes compose
    the agreement at take time over Chat (zec_reserve_v1), each with its own
    keys; then the happy swap runs as zec-happy's does."""
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    zec_fund()
    offer_id = f"offer-e2e-zecdyn-{stamp}"
    zec_dynamic_publish(stamp, [(f"e2e-zecdyn-publish-{stamp}", offer_id)])
    swap_id = zec_take_or_resume(offer_id, stamp)
    corridor = zec_dynamic_corridor(swap_id, offer_id)
    custody = zec_take_time_secret_custody(swap_id)
    return {**zec_happy_after_take(stamp, since, swap_id, corridor), "take_time_agreement": True,
            "secret_custody": custody}


# Runs in the Taker's container: what its reservation request (the one message
# of the take that carries secret material, zec-taker-reserve.json) holds,
# against the preimage in the Taker's own half. The preimage never leaves the
# container; the reply carries digests and booleans only.
ZEC_RESERVE_REQUEST_READER = r'''
import hashlib, json, sys
swap = sys.argv[1]
record = json.load(open(swap + "/zec-taker-reserve.json"))
request = record["request"]
preimage = open(swap + "/zec/claim-preimage.key", "rb").read()
def byte_fields(value):
    if isinstance(value, list) and value and all(isinstance(item, int) for item in value):
        yield bytes(item & 255 for item in value)
    elif isinstance(value, list):
        for item in value:
            yield from byte_fields(item)
    elif isinstance(value, dict):
        for item in value.values():
            yield from byte_fields(item)
text = json.dumps(record)
carried = any(preimage in field for field in byte_fields(record)) or any(
    spelling in text for spelling in (preimage.hex(), preimage.hex().upper()))
digest = request.get("taker_secret_digest")
print(json.dumps({"request_fields": sorted(request), "preimage_bytes": len(preimage),
                  "preimage_sha256": hashlib.sha256(preimage).hexdigest(),
                  "request_digest": bytes(digest).hex() if isinstance(digest, list) else None,
                  "record_carries_preimage": carried}))
'''


def zec_take_time_secret_custody(swap_id: str) -> dict:
    """After a take-time take (ADR 0216): the Taker's Node made the swap secret
    and its reservation request carried the digest alone; the Maker's swap
    directory holds its half of the agreement and no claim preimage (the file
    names are those crates/maker-node/tests/zec_reserve_process.rs checks)."""
    taker_swap, maker_swap = (zec_swap_directory(role, swap_id) for role in ("taker", "maker"))
    read = subprocess.run(node_command("taker", ["python3", "-c", ZEC_RESERVE_REQUEST_READER, taker_swap]),
                          capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if read.returncode != 0 or not read.stdout.strip():
        raise Failure(f"the Taker's reservation record of swap {swap_id[:12]} is unreadable: {read.stderr.strip()[-300:]}")
    taker = json.loads(read.stdout.strip().splitlines()[-1])
    if taker["preimage_bytes"] != 32 or taker["request_digest"] != taker["preimage_sha256"]:
        raise Failure(f"the Taker's reservation request does not carry the SHA-256 of its own preimage: {taker}")
    if taker["record_carries_preimage"]:
        raise Failure("the Taker's reservation record carries the preimage itself, not only its digest")
    lister = ("import json, os, sys; root = sys.argv[1] + '/zec'; "
              "print(json.dumps(sorted(os.listdir(root)) if os.path.isdir(root) else None))")
    listed = subprocess.run(node_command("maker", ["python3", "-c", lister, maker_swap]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if listed.returncode != 0 or not listed.stdout.strip():
        raise Failure(f"the Maker's swap directory {maker_swap} is unreadable: {listed.stderr.strip()[-300:]}")
    maker_files = json.loads(listed.stdout.strip().splitlines()[-1])
    if maker_files is None or "actor-config.json" not in maker_files:
        raise Failure(f"the Maker's half of swap {swap_id[:12]} is not at {maker_swap}/zec ({maker_files}): "
                      "the Maker's layout has moved and the check proves nothing")
    if "claim-preimage.key" in maker_files:
        raise Failure(f"the Maker's swap directory {maker_swap}/zec holds a claim-preimage.key (ADR 0216)")
    log(f"  secret custody: the Taker's reservation request carried the digest {taker['request_digest'][:16]}… "
        f"(SHA-256 of the preimage in its own {taker_swap}/zec) and no preimage; the Maker's {maker_swap}/zec "
        f"holds {maker_files} and no claim-preimage.key")
    return {"taker_request_fields": taker["request_fields"], "secret_digest": taker["request_digest"],
            "taker_record_carries_preimage": False, "maker_swap_files": maker_files, "maker_holds_preimage": False}


def zec_wait_all_until(swaps: list[tuple[str, str, dict]], states: set[str], timeout: int, describe: str = "") -> dict[str, dict]:
    """Polls several swaps in turn until every swap's Node state is in `states`;
    the Taker Node's supervisor drives both actors, the mining policy is
    applied per corridor."""
    timeout = zec_timeout(timeout)
    wait = Wait(f"{len(swaps)} swaps to reach {'/'.join(sorted(states))} {describe}".rstrip(), timeout)
    done: dict[str, dict] = {}
    last: dict[str, tuple] = {}
    while wait.running():
        for swap_id, config, corridor in swaps:
            if swap_id in done:
                continue
            effect = zec_poll_effect(config)
            phase = (effect or {}).get("phase") or zec_actor_phase(config)
            view = taker_view(swap_id)
            state = view["state"]
            reason = view.get("attention_reason") or view.get("last_failure_class")
            described = zec_describe(effect) if effect else f"actor at {phase or '-'}"
            if last.get(swap_id) != (state, described, reason):
                log(f"  taker {swap_id}: {state} (gen {view.get('progress_generation')}{', ' + reason if reason else ''}) "
                    f"| {described} | maker: {maker_phase(swap_id)} | zebra {zebra('getblockcount')}")
                last[swap_id] = (state, described, reason)
            if state in states:
                done[swap_id] = view
            elif state in TERMINAL:
                raise Failure(f"swap {swap_id[:12]} ended in {state}{' (' + reason + ')' if reason else ''} "
                              f"while waiting for {sorted(states)} {describe}")
            else:
                zec_mining_policy(phase, corridor)
        if len(done) == len(swaps):
            return done
        wait.note(tuple(sorted(last.items())), lambda: "; ".join(f"{s[:12]} {v[0]} ({v[1]})" for s, v in last.items()))
        time.sleep(10)
    raise wait.failure()


def scenario_zec_concurrent(stamp: str, kill: bool = False) -> dict:
    """ZEC analogue of `concurrent`, in the BTC shape: two offers of one run,
    both taken together, each agreed at its own take, both Taker actors
    driven by the Taker Node with their LEZ steps interleaving on the same role accounts,
    two Maker fundings from distinct coinbase outputs, two Taker claims (selling
    LEZ the revealing Zcash claims, each followed by the Maker's LEZ claim), both
    completed on both Nodes. The staggered variant (A final before B starts)
    is `zec-concurrent-staggered`, a fixture, not the evidence. With `kill`
    (zec-concurrent-kill-maker, R5) the Maker's container is killed with
    SIGKILL once both swaps offer the Taker its claim (both legs locked)."""
    zec_provision(swaps=2)
    corridors = list(ZEC_CORRIDORS)
    if len(corridors) != 2:
        raise Failure(f"expected two offers, the run has {len(corridors)}")
    swaps = []
    for index, corridor in enumerate(corridors):
        swap_id = zec_take_or_resume(corridor["offer_id"], stamp, "-ab"[index:index + 1].join(["-", ""]))
        config = zec_taker_actor_config(corridor["receipt_output"])
        swaps.append((swap_id, config, corridor))
    log(f"  both taken: {swaps[0][0]} and {swaps[1][0]}; driving both Taker actors in turn")
    views = zec_wait_all_until(swaps, {"claim_available"}, timeout=3000,
                                describe="(two swaps: " + zec_flow() + ")")
    killed = None
    if kill:
        killed = kill_node("maker")
        views = zec_wait_all_until(swaps, {"claim_available"}, timeout=600, describe="(after the Maker's kill)")
    fundings = {}
    for swap_id, _, corridor in swaps:
        outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
        funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
        if funding is None:
            raise Failure(f"{swap_id[:12]} is claim_available, but no zebra block spends its provisioned coinbase outpoint")
        fundings[swap_id] = funding
        log(f"  {zec_zcash_funder()}'s Zcash funding for {swap_id[:12]}: {funding[0]} in zebra block {funding[1]}")
    if len({fundings[s[0]][0] for s in swaps}) != 2:
        raise Failure(f"the two {zec_zcash_funder()} fundings are one transaction: the corridors shared a funder output")
    for index, (swap_id, _, _) in enumerate(swaps):
        result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}-{index}",
                                                       "swap_id": swap_id, "expected_generation": views[swap_id]["progress_generation"]},
                      timeout=300)
        log(f"  Taker claimed {zec_taker_claims()} on {swap_id[:12]} (replay={result.get('was_replay')})")
    zec_wait_all_until(swaps, {"completed"}, timeout=1200, describe="(two claim inclusions)")
    claims = {}
    for swap_id, _, _ in swaps:
        funding = fundings[swap_id]
        claim_tx = zec_spend_of((funding[0], 0), funding[1])
        if claim_tx is None:
            raise Failure(f"{swap_id[:12]} reports completed, but no zebra block spends its funding output")
        claims[swap_id] = claim_tx
        log(f"  {zec_zcash_claimant()}'s Zcash claim for {swap_id[:12]}: {claim_tx[0]} in zebra block {claim_tx[1]}")
        wait_completed(swap_id, timeout=600)
    # D1: two Taker locks of one signer interleave; whichever lost its nonce
    # re-planned in the same drive attempt. The lineage (both nonces, both
    # transaction ids per re-plan) is the evidence, zero re-plans is a pass too.
    replans = {swap_id: zec_log_replans(swap_id, config) for swap_id, config, _ in swaps}
    for swap_id, rows in replans.items():
        for row in rows:
            if int(row.get("replanned_nonce", 0)) <= int(row.get("superseded_nonce", 0)):
                raise Failure(f"{swap_id[:12]}: a re-plan did not advance the nonce: {row}")
    return {"swaps": [{"swap_id": swap_id, "offer_id": corridor["offer_id"], "entry": corridor["entry"],
                       "zcash_funding": {"transaction_id": fundings[swap_id][0], "height": fundings[swap_id][1]},
                       "zcash_claim": {"transaction_id": claims[swap_id][0], "height": claims[swap_id][1]},
                       "taker_lez_replans": replans[swap_id]}
                      for swap_id, _, corridor in swaps],
            "corridor": corridors[0]["run_id"], "profile": corridors[0]["profile"], "killed": killed}


# Bytes that are not SQLite, as crates/maker-node/tests/zec_chat_process.rs writes
# over a Taker's Zcash role state to test that the Node fails closed on it.
CORRUPT_STATE_BYTES = b"m6-corrupt-role-state-not-sqlite"


def taker_file_facts(path: str) -> str:
    """The inode and SHA-256 of a file in the Taker's container."""
    facts = subprocess.run(["docker", "exec", NODES["taker"][0], "sh", "-c", f"stat -c %i {path}; sha256sum {path}"],
                           capture_output=True, text=True, check=True).stdout.split()
    return " ".join(facts[:2])


def scenario_zec_corrupt_state(stamp: str) -> dict:
    """R4 corruption: two take-time Zcash swaps both offering the Taker its
    claim; with the Taker Node stopped one swap's Zcash role state (the
    actor's role_state_db) is replaced by bytes that are not SQLite, owned by
    the Node's user, and the Node started again. What the Node must then do is
    what crates/maker-node/tests/zec_chat_process.rs pins for that file: the
    swap's monitor answers -32010 taker_monitor_unavailable and never a
    plausible state, and the file is left as it was (same inode, same bytes),
    on every read until the end. The other swap must still be monitored,
    claimed and completed on both Nodes, and the Taker's swap list must show
    it, with the corrupt swap as attention_required for
    `taker_monitor_unavailable` (with one swap alone the list still answers the
    error, as that test pins)."""
    zec_provision(swaps=2)
    corridors = list(ZEC_CORRIDORS)
    taken = [(zec_take_or_resume(corridor["offer_id"], stamp, f"-{tag}"), corridor)
             for tag, corridor in zip("ab", corridors)]
    swaps = [(swap_id, zec_taker_actor_config(corridor["receipt_output"]), corridor) for swap_id, corridor in taken]
    zec_wait_all_until(swaps, {"claim_available"}, timeout=3000, describe="(two swaps: " + zec_flow() + ")")
    (bad, bad_config, _), (good, good_config, good_corridor) = swaps
    reader = "import json,sys; print(json.load(open(sys.argv[1]))['role_state_db'])"
    state_dbs = [subprocess.run(["docker", "exec", NODES["taker"][0], "python3", "-c", reader, config],
                                capture_output=True, text=True, check=True).stdout.strip()
                 for config in (bad_config, good_config)]
    if state_dbs[0] == state_dbs[1]:
        raise Failure(f"both swaps keep their Zcash role state in one file {state_dbs[0]}")
    state_db = state_dbs[0]
    stop_taker()
    try:
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode="w") as tar:
            entry = tarfile.TarInfo(os.path.basename(state_db))
            entry.size, entry.mode, entry.uid, entry.gid = len(CORRUPT_STATE_BYTES), 0o600, 4713, 4713
            tar.addfile(entry, io.BytesIO(CORRUPT_STATE_BYTES))
        subprocess.run(["docker", "cp", "-a", "-", f"{NODES['taker'][0]}:{os.path.dirname(state_db)}"],
                       input=archive.getvalue(), capture_output=True, check=True)
        log(f"  {bad[:12]}'s Zcash role state {state_db} replaced by {len(CORRUPT_STATE_BYTES)} bytes that are not SQLite")
    finally:
        start_taker()
    corrupt = taker_file_facts(state_db)
    expected = hashlib.sha256(CORRUPT_STATE_BYTES).hexdigest()
    if expected not in corrupt:
        raise Failure(f"the corrupt bytes are not what the Taker Node found at {state_db}: {corrupt}")

    def assert_fails_closed(when: str) -> dict:
        reply = rpc("taker", "taker_swap_monitor_v1", {"schema_version": 1, "swap_id": bad})
        error = reply.get("error") or {}
        category = (error.get("data") or {}).get("category") if isinstance(error.get("data"), dict) else None
        if "result" in reply or error.get("code") != -32010 or category != "taker_monitor_unavailable":
            raise Failure(f"{when}, the corrupt swap's monitor did not fail closed: {json.dumps(reply)[:300]}")
        if taker_file_facts(state_db) != corrupt:
            raise Failure(f"{when}, the Taker Node rewrote the corrupt role state {state_db}")
        return {"when": when, "code": error.get("code"), "category": category}

    closed = [assert_fails_closed("after the restart")]
    rows = {swap["swap_id"]: swap for swap in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"]}
    if (rows.get(bad) or {}).get("state") != "attention_required" \
            or rows[bad].get("attention_reason") != "taker_monitor_unavailable" \
            or (rows.get(good) or {}).get("state") in (None, "attention_required"):
        raise Failure(f"the swap list does not show {good[:12]} and {bad[:12]} as attention_required for "
                      f"taker_monitor_unavailable: { {k[:12]: (v['state'], v.get('attention_reason')) for k, v in rows.items()} }")
    log(f"  {bad[:12]}: monitor -32010 taker_monitor_unavailable, the file untouched; the swap list shows it "
        f"attention_required (taker_monitor_unavailable) and {good[:12]} {rows[good]['state']}")
    zec_finish(good, good_config, good_corridor, stamp, "-b")
    closed.append(assert_fails_closed("once the other swap completed"))
    log(f"  the other swap {good[:12]} completed on both Nodes; {bad[:12]} still fails closed")
    return {"corrupt_swap": bad, "role_state_db": state_db, "fails_closed": closed, "other_swap": good,
            "swap_list_after_restart": {swap_id: rows[swap_id]["state"] for swap_id in (bad, good)}}


def zec_wait_refused(swap_id: str, timeout: int) -> dict:
    """Polls until the Taker row reads attention_required with the balance reason."""
    wait = Wait(f"the Taker's balance refusal on {swap_id[:12]}", timeout)
    while wait.running():
        view = taker_view(swap_id)
        key = (view["state"], view.get("attention_reason"), view.get("last_failure_class"))
        wait.note(key, lambda: f"taker {key[0]} (reason {key[1]}, class {key[2]}) | maker {maker_phase(swap_id)}")
        if view["state"] == "attention_required" and view.get("attention_reason") == "lez_depositor_balance_insufficient":
            if view.get("available_action"):
                raise Failure(f"the refused swap offers {view['available_action']}; it must offer nothing")
            return view
        if view["state"] not in {"not_activated", "initiating", "awaiting_first_lock", "attention_required"}:
            raise Failure(f"the Taker lists {swap_id[:12]} as {view['state']} before any refusal: the account was not short")
        time.sleep(5)
    raise wait.failure()


def zec_wait_recovered(swap_id: str, timeout: int) -> dict:
    """Polls until the row has left attention_required with no reason left on it."""
    wait = Wait(f"the Taker's {swap_id[:12]} to leave attention_required once funded", timeout)
    while wait.running():
        view = taker_view(swap_id)
        key = (view["state"], view.get("attention_reason"), view.get("last_failure_class"))
        wait.note(key, lambda: f"taker {key[0]} (reason {key[1]}, class {key[2]}) | maker {maker_phase(swap_id)}")
        if view["state"] != "attention_required":
            if view.get("attention_reason"):
                raise Failure(f"funded, the row reads {view['state']} but still carries attention_reason={view['attention_reason']}")
            return view
        time.sleep(5)
    raise wait.failure()


def lez_deferred_funding(wallet: str) -> dict:
    """The record bootstrap-market.sh wrote when funder-01 paid <wallet>, the
    wallet a chain created with LEZ_BOOTSTRAP_DEFER_FUNDING left out of its
    genesis: the transfer must have reported a successful receipt and be final
    at the indexer, and it must be this chain's (its zone)."""
    market_root = pathlib.Path(next(line.split("=", 1)[1] for line in (RUNTIME / "runtime.env").read_text().splitlines()
                                    if line.startswith("LEZ_MARKET_ROOT=")))
    path = market_root / "bootstrap" / f"{wallet}-funding.json"
    if not path.is_file():
        raise Failure(f"no funding record for {wallet} ({path}): bootstrap-market.sh did not fund it")
    funding = json.loads(path.read_text())
    manifest = dict(line.split("=", 1) for line in (RUNTIME / "market-bootstrap.env").read_text().splitlines() if "=" in line)
    if not (funding.get("receipt", {}).get("success") is True and funding.get("finalized") is True):
        raise Failure(f"the funding of {wallet} did not report a successful, final transfer: {funding}")
    if funding.get("zone_id") != manifest.get("M3_POC_LEZ_ZONE_ID"):
        raise Failure(f"the funding of {wallet} was made in zone {funding.get('zone_id')}, not this chain's")
    return funding


def scenario_zec_balance_refusal_foreign(stamp: str) -> dict:
    """TakerSellsForeign: the Maker is the LEZ depositor and cannot fund the
    lot. The Maker Node's signer is the market wallet maker-munich-01; a chain
    created with LEZ_BOOTSTRAP_DEFER_FUNDING=maker-munich-01 gives its account
    nothing in the genesis. The Taker funds the Zcash HTLC as usual; the
    Maker's LEZ lock is refused by name (the supervisor names
    lez_depositor_balance_insufficient on the Maker's row and backs off,
    nothing locked); after the account is funded (bootstrap-market.sh has
    funder-01 pay it its allocation) the supervisor's next attempt locks LEZ with no owner action and
    the swap completes."""
    identity = json.loads((LANE_RUNTIME / "lez" / "maker" / "identity.json").read_text())
    account = identity["account_id"]
    before = lez_account_balance(account)
    if before >= ZEC_LEZ_UNITS:
        raise Failure(f"the Maker's LEZ account holds {before}, not less than the {ZEC_LEZ_UNITS} lot: recreate the "
                      "chain with LEZ_BOOTSTRAP_DEFER_FUNDING=maker-munich-01 (up.sh --fresh-lez) so the genesis "
                      "gives its account nothing")
    log(f"  Maker LEZ account holds {before}, below the {ZEC_LEZ_UNITS} lot")
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    wait = Wait("the Maker's balance refusal", 900)
    refused = None
    while wait.running():
        view = maker_view(swap_id)
        key = (view.get("schedule_state"), view.get("attention_reason"), view.get("last_failure_class"), maker_phase(swap_id))
        wait.note(key, f"maker {swap_id[:12]}: schedule {key[0]}, reason {key[1]}, class {key[2]}, phase {key[3]}")
        if view.get("attention_reason") == "lez_depositor_balance_insufficient":
            refused = view
            break
        if view.get("schedule_state") in {"failed", "terminal"}:
            raise Failure(f"the Maker's row ended {view.get('schedule_state')} before any balance refusal")
        # the Taker's Zcash funding needs blocks before the Maker tries to lock
        zec_mining_policy(zec_actor_phase(config), corridor)
        time.sleep(10)
    if refused is None:
        raise wait.failure()
    time.sleep(45)
    again = maker_view(swap_id)
    if again.get("attention_reason") != "lez_depositor_balance_insufficient" or again.get("schedule_state") == "failed":
        raise Failure(f"45 s later the Maker's row reads {again.get('schedule_state')} ({again.get('attention_reason')}), "
                      "not the standing refusal")
    log("  45 s later the Maker's row still names the refusal (the supervisor backs off, nothing locked)")
    log("  funding the Maker's account: scripts/bootstrap-market.sh has funder-01 pay it its allocation")
    result = subprocess.run(["bash", str(DEPLOY_ROOT / "scripts" / "bootstrap-market.sh")],
                            capture_output=True, text=True, check=False, cwd=DEPLOY_ROOT, timeout=1200)
    if result.returncode != 0:
        raise Failure(f"bootstrap-market.sh failed: {(result.stderr or result.stdout)[-300:]}")
    after = lez_account_balance(account)
    if after < ZEC_LEZ_UNITS:
        raise Failure(f"after the funding the Maker's LEZ account holds {after}, still below the lot")
    funding = lez_deferred_funding(MAKER_WALLET)
    log(f"  Maker LEZ account holds {after} (funded by {funding['transaction_id'][:16]}…, final, receipt success)")
    zec_finish(swap_id, config, corridor, stamp)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"], "offer_id": corridor["offer_id"],
            "lez_lot": ZEC_LEZ_UNITS, "maker_lez_balance_before": before, "maker_lez_balance_after_funding": after,
            "refusal": {"role": "maker", "attention_reason": "lez_depositor_balance_insufficient",
                        "schedule_state": refused.get("schedule_state")},
            "funding": {"transaction_id": funding["transaction_id"], "amount": funding["amount"],
                        "sender": funding["sender"], "receipt_success": funding["receipt"]["success"]},
            "recovery": "the Maker Node's supervisor locked LEZ on its retry after funding; the swap completed"}


def scenario_zec_balance_refusal(stamp: str) -> dict:
    """The LEZ depositor cannot fund the lot. The Taker Node's signer is the
    market wallet taker-zurich-01; a chain created with
    LEZ_BOOTSTRAP_DEFER_FUNDING=taker-zurich-01 gives its account nothing in
    the genesis, so the account holds nothing. The first drive is refused by name
    (actor exit 3), the Node lists the swap as attention_required with
    lez_depositor_balance_insufficient and offers no action, the Node's own
    re-driver leaves it so, and after the account is funded (bootstrap-market.sh
    run again has funder-01 pay it its allocation) the next drive submits the lock with no other
    owner action and the swap completes. The Taker Node does not drive the ZEC
    first lock itself (the desk journeys drive it between steps, as this
    harness does), so the recovery is the next drive, not a self-re-drive."""
    if not zec_taker_sells_lez():
        return scenario_zec_balance_refusal_foreign(stamp)
    identity = json.loads((LANE_RUNTIME / "lez" / "taker" / "identity.json").read_text())
    account = identity["account_id"]
    before = lez_account_balance(account)
    if before >= ZEC_LEZ_UNITS:
        raise Failure(f"the Taker's LEZ account holds {before}, not less than the {ZEC_LEZ_UNITS} lot: recreate the "
                      "chain with LEZ_BOOTSTRAP_DEFER_FUNDING=taker-zurich-01 (up.sh --fresh-lez) so the genesis "
                      "gives its account nothing")
    log(f"  Taker LEZ account holds {before}, below the {ZEC_LEZ_UNITS} lot")
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    # The Taker Node's supervisor attempts the first lock within a tick; the
    # bridge refuses it by name and the row says why, with no owner action.
    refused = zec_wait_refused(swap_id, timeout=120)
    log(f"  taker {swap_id}: {refused['state']} ({refused['attention_reason']}, class {refused.get('last_failure_class')}), "
        f"no action offered | maker: {maker_phase(swap_id)}")
    if MANUAL_DRIVE:
        # Diagnosis only (ZEC_MANUAL_DRIVE=1): a hand drive meets the same refusal, exit 3.
        code, stderr = zec_drive_exit(config)
        last = (stderr.strip().splitlines() or [""])[-1]
        if code != 3:
            raise Failure(f"a hand drive exited {code}, not 3 (the balance refusal): {last[-200:]}")
        log(f"  a hand drive is refused the same way: exit {code}: {last[:160]}")
    # The supervisor keeps backing off (30 s) while the account is short.
    time.sleep(45)
    again = taker_view(swap_id)
    if again["state"] != "attention_required" or again.get("attention_reason") != "lez_depositor_balance_insufficient":
        raise Failure(f"45 s later the row reads {again['state']} ({again.get('attention_reason')}), not the standing refusal")
    log("  45 s later the row still reads the refusal (the supervisor backs off, nothing locked)")
    log("  funding the account: scripts/bootstrap-market.sh has funder-01 pay it its allocation")
    result = subprocess.run(["bash", str(DEPLOY_ROOT / "scripts" / "bootstrap-market.sh")],
                            capture_output=True, text=True, check=False, cwd=DEPLOY_ROOT, timeout=1200)
    if result.returncode != 0:
        raise Failure(f"bootstrap-market.sh failed: {(result.stderr or result.stdout)[-300:]}")
    after = lez_account_balance(account)
    if after < ZEC_LEZ_UNITS:
        raise Failure(f"after the funding the Taker's LEZ account holds {after}, still below the lot")
    funding = lez_deferred_funding(TAKER_WALLET)
    log(f"  Taker LEZ account holds {after} (funded by {funding['transaction_id'][:16]}…, final, receipt success)")
    # Recovery with no owner action: the supervisor's next attempt (its 30 s
    # backoff) prepares the lock, the marker goes, the row leaves
    # attention_required, and the swap runs to completed as usual.
    funded_at = time.time()
    view = zec_wait_recovered(swap_id, timeout=300)
    log(f"  taker {swap_id}: {view['state']} {int(time.time() - funded_at)} s after funding, no attention_reason "
        f"(the supervisor's retry; no hand drive)")
    zec_finish(swap_id, config, corridor, stamp)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"], "offer_id": corridor["offer_id"],
            "lez_lot": ZEC_LEZ_UNITS, "taker_lez_balance_before": before, "taker_lez_balance_after_funding": after,
            "refusal": {"state": "attention_required", "attention_reason": "lez_depositor_balance_insufficient",
                        "manual_drive_checked": MANUAL_DRIVE},
            "funding": {"transaction_id": funding["transaction_id"], "amount": funding["amount"],
                        "sender": funding["sender"], "receipt_success": funding["receipt"]["success"]},
            "recovery": "the Taker Node's supervisor locked LEZ on its retry after funding; the swap completed"}


def taker_node_log_since(since: str) -> str:
    """The Taker Node's log since `since` (RFC 3339), stdout and stderr."""
    return node_log_since("taker", since)


def taker_node_log_follow_until(marker: str, since: str, timeout: float) -> bool:
    """Follows the Taker Node's log from `since` (RFC 3339) and returns True the
    moment a line carries `marker`, False after `timeout` seconds."""
    if NATIVE_RUN_ROOT:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if marker in node_log_since("taker", since):
                return True
            time.sleep(0.2)
        return False
    follow = subprocess.Popen(["docker", "logs", "-f", "--since", since, NODES["taker"][0]],
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, text=True,
                              errors="replace")
    found = threading.Event()

    def read() -> None:
        for line in follow.stdout:
            if marker in line:
                found.set()
                return

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    try:
        return found.wait(timeout)
    finally:
        follow.kill()
        follow.wait()


def scenario_zec_claim_collision(stamp: str) -> dict:
    """FINDINGS 24, live: a revealing LEZ claim whose nonce another transaction
    of the same account takes is Superseded, re-planned at the live nonce and
    lands (REVIEW 19:38Z). The one-claim gate keeps two claims apart, but not a
    claim and the account's other LEZ transactions, so the collision is made
    from a swap of the other direction on the same Taker Node.

    Swap A sells ZEC (run with --direction TakerSellsForeign) and is brought to
    claim_available; corridor C, selling LEZ, is added beside it (no zebra
    blocks are mined for it, so A keeps its Zcash window) and taken. The Taker
    Node submits C's LEZ first lock on its own; the moment its log says so the
    harness presses A's claim, which is planned from the account's live nonce
    while C's lock is not yet in a block (one about every 2 s): both carry one
    nonce, C's arrived first. A must then show its claim superseded and
    re-planned (both nonces, both ids, the margin to its LEZ refund time) and
    complete. When C's lock was already in a block by then, or the race went
    the other way (C's lock lost the nonce and was re-planned), the claim was
    never superseded: the scenario says so by name (NO-COLLISION) and exits
    NOT_EXERCISED_EXIT, and regress.sh runs it again. C is left to the Nodes;
    the scenario does not wait for it."""
    if zec_taker_sells_lez():
        raise Failure("zec-claim-collision runs with --direction TakerSellsForeign (swap A sells ZEC)")
    first = zec_provision()
    swap_a = zec_take_or_resume(first["offer_id"], stamp, "-a")
    config_a = zec_taker_actor_config(first["receipt_output"])
    zec_wait_until(swap_a, config_a, {"claim_available"}, timeout=2400, corridor=first,
                   describe=f"({swap_a}: {zec_flow()[1:-1]})")
    ROUTE["direction"] = "TakerSellsLez"
    try:
        zec_provision(add=True)
        corridors = list(ZEC_CORRIDORS)
        if len(corridors) != 2 or corridors[0]["swap_id"] != swap_a:
            raise Failure(f"expected the taken offer of {swap_a} plus one added, the run lists "
                          f"{[c['swap_id'] for c in corridors]}")
        view_a = taker_view(swap_a)
        if view_a["state"] != "claim_available":
            raise Failure(f"after the Nodes were recreated with corridor C, {swap_a[:12]} reads {view_a['state']}")
        since = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
        swap_c = zec_take_or_resume(corridors[1]["offer_id"], stamp, "-c")
    finally:
        ROUTE["direction"] = "TakerSellsForeign"
    marker = f"taker actor {swap_c}: drive → submitted lez_"
    # The claim must be planned while C's transaction is still in the mempool,
    # and a LEZ block comes every second: the Node's log is followed as it is
    # written (a `docker logs` poll took longer than a block, the claim was
    # then planned one nonce later and raced C's next transaction instead).
    if not taker_node_log_follow_until(marker, since, timeout=600):
        raise Failure(f"the Taker Node did not submit {swap_c[:12]}'s LEZ first lock within 600 s")
    pressed = time.time()
    result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}-a",
                                                   "swap_id": swap_a, "expected_generation": view_a["progress_generation"]},
                  timeout=300)
    press_delay = round(time.time() - pressed, 1)
    log(f"  {swap_c[:12]}'s LEZ first lock submitted; A's claim admitted {press_delay} s later "
        f"(replay={result.get('was_replay')})")
    zec_wait_until(swap_a, config_a, {"completed"}, timeout=1200, corridor=corridors[0],
                   describe=f"({swap_a}: the revealing LEZ claim, the Maker's follow-up Zcash claim)")
    wait_completed(swap_a, timeout=600)
    node_log = taker_node_log_since(since)
    superseded = [line.strip() for line in node_log.splitlines() if "revealing LEZ claim superseded" in line]
    first_lock_replans = [line.strip() for line in node_log.splitlines()
                          if swap_c in line and "re-plan" in line]
    for line in superseded + first_lock_replans:
        log(f"  node: {line[:260]}")
    if not superseded:
        raise NotExercised("NO-COLLISION: A completed without a superseded claim (C's lock was in a block before "
                      "A's claim was planned, or C's lock lost the nonce instead"
                      f"{': ' + first_lock_replans[0][:120] if first_lock_replans else ''}); try again")
    return {"swap_a": swap_a, "swap_c": swap_c, "corridor": corridors[0]["run_id"],
            "claim_supersessions": superseded, "c_first_lock_replans": first_lock_replans,
            "claim_press_delay_seconds": press_delay}


def scenario_zec_concurrent_staggered(stamp: str) -> dict:
    """Two offers, taken one after the other and settled side by side: two
    agreements, two Maker fundings from distinct coinbase outputs,
    two Taker claims; both Nodes list both swaps completed.

    The two swaps are staggered, for two reasons found on the devnet
    (2026-10-29). Each role signs its LEZ transactions with one account: a first
    lock (or a Maker claim) prepared while the other swap's is still unfinalised
    goes out with a stale nonce, is rejected by the sequencer at execution
    ("Nonce mismatch") and is never re-planned by the actor. And two swaps
    agreed at one Zcash anchor share one refund window, which two fundings,
    their depth and two claims may not fit. So swap A's offer is published,
    taken and brought to claim_available by the Nodes; then offer B is
    published beside it, taken (its agreement has its own anchor) and brought
    there likewise.

    A's claim waits at claim_available while B is set up, then both are
    claimed. Selling LEZ the two Taker Zcash claims reveal close together, so
    the Maker holds two LEZ claims at once and serialises them on its one LEZ
    account, the earlier LEZ refund time first; A's claim is still inside its
    own claim window (B takes about a minute to add and take, the window is
    600 s under -v7)."""
    first = zec_provision()
    swap_a = zec_take_or_resume(first["offer_id"], stamp, "-a")
    config_a = zec_taker_actor_config(first["receipt_output"])
    views = {swap_a: zec_wait_until(swap_a, config_a, {"claim_available"}, timeout=2400, corridor=first,
                                     describe=f"({swap_a}: {zec_flow()[1:-1]})")}
    zec_provision(add=True)
    corridors = list(ZEC_CORRIDORS)
    if len(corridors) != 2 or corridors[0]["swap_id"] != swap_a:
        raise Failure(f"expected the taken offer of {swap_a} plus one added, the run lists "
                      f"{[c['swap_id'] for c in corridors]}")
    second = corridors[1]
    swap_b = zec_take_or_resume(second["offer_id"], stamp, "-b")
    config_b = zec_taker_actor_config(second["receipt_output"])
    log(f"  {swap_a} is claim_available and {swap_b} is taken beside it "
        "(Nodes recreated with both corridors)")
    views[swap_b] = zec_wait_until(swap_b, config_b, {"claim_available"}, timeout=2400, corridor=second,
                                    describe=f"({swap_b}: {zec_flow()[1:-1]})")
    swaps = [(swap_a, config_a, corridors[0]), (swap_b, config_b, second)]
    fundings = {}
    for swap_id, _, corridor in swaps:
        outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
        funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
        if funding is None:
            raise Failure(f"{swap_id[:12]} is claim_available, but no zebra block spends its provisioned coinbase outpoint")
        fundings[swap_id] = funding
        log(f"  {zec_zcash_funder()}'s Zcash funding for {swap_id[:12]}: {funding[0]} in zebra block {funding[1]}")
    if len({fundings[s[0]][0] for s in swaps}) != 2:
        raise Failure(f"the two {zec_zcash_funder()} fundings are one transaction: the corridors shared a funder output")
    for index, (swap_id, _, _) in enumerate(swaps):
        result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}-{index}",
                                                       "swap_id": swap_id, "expected_generation": views[swap_id]["progress_generation"]},
                      timeout=300)
        log(f"  Taker claimed {zec_taker_claims()} on {swap_id[:12]} (replay={result.get('was_replay')})")
    zec_wait_all_until(swaps, {"completed"}, timeout=1200, describe="(two claim inclusions)")
    claims = {}
    for swap_id, _, _ in swaps:
        funding = fundings[swap_id]
        claim_tx = zec_spend_of((funding[0], 0), funding[1])
        if claim_tx is None:
            raise Failure(f"{swap_id[:12]} reports completed, but no zebra block spends its funding output")
        claims[swap_id] = claim_tx
        log(f"  {zec_zcash_claimant()}'s Zcash claim for {swap_id[:12]}: {claim_tx[0]} in zebra block {claim_tx[1]}")
        wait_completed(swap_id, timeout=600)
    return {"swaps": [{"swap_id": swap_id, "offer_id": corridor["offer_id"], "entry": corridor["entry"],
                       "zcash_funding": {"transaction_id": fundings[swap_id][0], "height": fundings[swap_id][1]},
                       "zcash_claim": {"transaction_id": claims[swap_id][0], "height": claims[swap_id][1]}}
                      for swap_id, _, corridor in swaps],
            "corridor": corridors[0]["run_id"], "profile": corridors[0]["profile"]}


def zec_finish(swap_id: str, config: str, corridor: dict, stamp: str, suffix: str = "") -> dict:
    """Drives a taken ZEC swap from wherever it is to completed on both Nodes:
    the actor to claim_available, the Taker's Zcash claim through the Node, the
    actor to completed. Returns the claim reply."""
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                           describe=zec_flow())
    result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}{suffix}",
                                                   "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                  timeout=300)
    log(f"  Taker claimed {zec_taker_claims()} on {swap_id[:12]} (replay={result.get('was_replay')})")
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
    wait_completed(swap_id, timeout=600)
    return result


def scenario_zec_replay(stamp: str) -> dict:
    """ZEC analogue of `replay`: the corridor's offer publication replayed with
    the provisioner's own request id, the take replayed with its request id
    (same swap), the Zcash claim replayed. Skipped: the BTC lock replay —
    a ZEC swap's first LEZ lock is the actor's durable intent, driven by the
    Taker Node's supervisor, not a Node request; its idempotence is every
    attempt's."""
    corridor = zec_provision()
    run_stamp = corridor["run_id"].rsplit("-", 1)[1]
    again = call("maker", "maker_offer_publish", {"request_id": f"zec-devnet-publish-{run_stamp}",
                                                  "offer_id": corridor["offer_id"], "route": ROUTE})
    if again.get("was_replay") is not True:
        raise Failure(f"offer publication replay was not idempotent: {again}")
    log("  offer publication replayed")
    entry = discover(corridor["offer_id"])
    request = take_request(corridor["offer_id"], entry, f"e2e-take-{stamp}")
    first = initiate(request)
    second = initiate(request)
    if second.get("was_replay") is not True or second["swap"]["swap_id"] != first["swap"]["swap_id"]:
        raise Failure(f"take replay was not idempotent: {second}")
    swap_id = first["swap"]["swap_id"]
    log(f"  take replayed for {swap_id[:12]}")
    config = zec_taker_actor_config(corridor["receipt_output"])
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                           describe=zec_flow())
    params = {"schema_version": 1, "request_id": f"e2e-claim-{stamp}", "swap_id": swap_id,
              "expected_generation": view["progress_generation"]}
    call("taker", "taker_swap_claim_v1", params, timeout=300)
    replay = call("taker", "taker_swap_claim_v1", params, timeout=300)
    if replay.get("was_replay") is not True:
        raise Failure(f"claim replay was not idempotent: {replay}")
    log("  claim replayed")
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
    wait_completed(swap_id, timeout=600)
    listed = [s for s in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"] if s["swap_id"] == swap_id]
    if len(listed) != 1 or listed[0]["state"] != "completed":
        raise Failure(f"swap list disagrees after replays: {listed}")
    return {"swap_id": swap_id, "corridor": corridor["run_id"]}


def scenario_zec_wrong_inputs(stamp: str) -> dict:
    """ZEC analogue of `wrong-inputs`: a publish request id reused for another
    offer, a stale withdraw revision, a take with a mismatched envelope hash,
    an off-preset amount and a wrong LEZ quote, claim and refund on an unknown
    swap, a claim before the Maker funded, the consumed lot leaving Delivery
    and refusing a second take. Skipped: `taker_swap_lock_v1` on an unknown
    swap — a ZEC swap has no Node lock request (the LEZ lock is the actor's)."""
    corridor = zec_provision()
    offer_id = corridor["offer_id"]
    run_stamp = corridor["run_id"].rsplit("-", 1)[1]
    record = next(r for r in call("maker", "maker_offer_list", {}) if r["offer"]["id"] == offer_id)
    expect_error("reusing a publish request id for another offer", "maker", "maker_offer_publish",
                 {"request_id": f"zec-devnet-publish-{run_stamp}", "offer_id": offer_id + "-other", "route": ROUTE})
    expect_error("withdrawing with a stale revision", "maker", "maker_offer_withdraw",
                 {"request_id": f"e2e-stale-{stamp}", "offer_id": offer_id, "expected_revision": record["revision"] + 5})
    entry = discover(offer_id)
    bad_hash = take_request(offer_id, entry, f"e2e-badhash-{stamp}")
    bad_hash["signed_envelope_sha256"] = [(b + 1) % 256 for b in entry["signed_envelope_sha256"]]
    expect_error("taking with a mismatched envelope hash", "taker", "taker_swap_initiate_v1", bad_hash)
    off_preset = take_request(offer_id, entry, f"e2e-offpreset-{stamp}")
    off_preset["foreign_units"] = FOREIGN_UNITS - 1
    expect_error("taking an off-preset amount", "taker", "taker_swap_initiate_v1", off_preset)
    wrong_quote = take_request(offer_id, entry, f"e2e-wrongquote-{stamp}")
    wrong_quote["expected_lez_units"] = LEZ_UNITS + 1
    expect_error("taking with a wrong LEZ quote", "taker", "taker_swap_initiate_v1", wrong_quote)
    expect_error("claiming an unknown swap", "taker", "taker_swap_claim_v1",
                 {"schema_version": 1, "request_id": f"e2e-noswap-{stamp}", "swap_id": "00" * 32, "expected_generation": 0})
    expect_error("refunding an unknown swap", "taker", "taker_swap_refund_v1",
                 {"schema_version": 1, "request_id": f"e2e-noswap-refund-{stamp}", "swap_id": "00" * 32, "expected_generation": 0})
    swap_id = zec_take_or_resume(offer_id, stamp)
    expect_error("claiming before the Maker funded", "taker", "taker_swap_claim_v1",
                 {"schema_version": 1, "request_id": f"e2e-early-{stamp}", "swap_id": swap_id, "expected_generation": 0})
    deadline = time.time() + 30
    while time.time() < deadline and offer_id in {e["offer"]["id"] for e in call("taker", "taker_offer_list_v1", {"schema_version": 1})["offers"]}:
        time.sleep(2)
    if offer_id in {e["offer"]["id"] for e in call("taker", "taker_offer_list_v1", {"schema_version": 1})["offers"]}:
        raise Failure("the consumed lot is still discoverable")
    expect_error("taking the consumed lot again", "taker", "taker_swap_initiate_v1",
                 take_request(offer_id, entry, f"e2e-again-{stamp}"))
    log("  consumed lot left Delivery and cannot be taken again")
    config = zec_taker_actor_config(corridor["receipt_output"])
    zec_finish(swap_id, config, corridor, stamp)
    return {"swap_id": swap_id, "corridor": corridor["run_id"]}


def scenario_zec_restart(stamp: str, role: str) -> dict:
    """ZEC analogue of `restart-<role>`: the role's Node restarted at one of its
    recovery points, the swap carried to completed afterwards by the Nodes
    alone (each Node's supervisor resumes its actor from its store; a Taker
    row left leased by the restart is requeued as `coordinator_restarted`,
    which the Taker's view reports as last_failure_class until its next
    attempt).

    Selling ZEC the restart comes once the Taker's first lock is final on both
    Nodes. Selling LEZ it comes at the points the Taker-reveals-first order
    adds: the Taker right after its revealing Zcash claim was broadcast (in
    zebra's mempool, unmined); the Maker twice, first restarted between the
    first lock and the reveal (both legs locked), then down across the
    Taker's reveal (it is stopped at both_legs_locked, the Taker claims, the
    Maker starts again and must read the preimage from the broadcast claim
    and claim LEZ). The
    Maker commits a reveal on first sight, mempool included, and claims LEZ
    within seconds, so a restart between its reading the reveal and its LEZ
    claim is not a point a harness can hold; the SDK covers it
    (maker_restart_after_reading_the_zcash_reveal_claims_lez_with_the_stored_preimage)."""
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    restart_point = "taker_first_lock_final"
    if zec_taker_sells_lez() and not ZEC_PUBLIC:
        view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                              describe=zec_flow())
        if role == "maker":
            wait_maker_phase(swap_id, {"both_legs_locked"}, timeout=600,
                             describe="(the Maker at both legs locked before the Taker's reveal)")
            # First restart point: between the first lock and the reveal, with
            # both legs locked and the Maker waiting for the Taker's claim.
            log("  restarting the Maker Node between the first lock and the reveal")
            node_restart("maker")
            wait_healthy("maker")
            wait_maker_phase(swap_id, {"both_legs_locked"}, timeout=600,
                             describe="(the Maker back at both legs locked after its restart)")
            # Second point: the Maker down across the Taker's reveal.
            log("  stopping the Maker Node before the Taker reveals")
            node_stop("maker")
        call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                              "swap_id": swap_id, "expected_generation": view["progress_generation"]},
             timeout=300)
        log("  Taker claimed Zcash")
        # The claim goes out once the funding is two deep; zec_wait_until mined
        # that depth block when it returned claim_available.
        zec_poll_until("the Taker's Zcash claim in zebra's mempool", 300, lambda: bool(zec_mempool()))
        log(f"  the Taker's Zcash claim {zec_mempool()[0][:12]} is broadcast, unmined")
        restart_point = "taker_zcash_claim_broadcast"
        if role == "maker":
            restart_point = "maker_down_across_the_takers_reveal"
    else:
        # The first lock final reads awaiting_second_lock until the Maker
        # locks, which can be within one poll: claim_available is then the
        # same point, before the Taker's claim.
        zec_wait_until(swap_id, config, {"awaiting_second_lock", "claim_available"}, timeout=1200, corridor=corridor,
                        describe="(Taker first lock final)")
    container, _ = NODES[role]
    restarted_at = time.time()
    if restart_point == "maker_down_across_the_takers_reveal":
        log(f"  starting {container} again: the Taker's claim is broadcast while it was down")
        node_start(role)
    else:
        log(f"  restarting {container}")
        node_restart(role)
    wait_healthy(role)
    classes = set()
    if role == "taker":
        # What the supervisor says about the restart: a row it held during the
        # restart comes back as coordinator_restarted; one between attempts
        # comes back as it was. Both are fine; the log records which.
        for _ in range(4):
            view = taker_view(swap_id)
            if view.get("last_failure_class"):
                classes.add(view["last_failure_class"])
            time.sleep(5)
        restart_lines = (subprocess.run(["docker", "logs", "--since", f"{int(time.time() - restarted_at) + 5}s", container],
                                        capture_output=True, text=True, check=False).stderr if not NATIVE_RUN_ROOT
                         else node_log_since(role, f"{int(time.time() - restarted_at) + 5}s"))
        if "coordinator_restarted" in restart_lines:
            classes.add("coordinator_restarted")
        log(f"  after the restart the Taker's schedule reports {sorted(classes) or 'no failure class'}; the supervisor resumes")
    if restart_point == "taker_first_lock_final":
        zec_finish(swap_id, config, corridor, stamp)
    else:
        zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor,
                       describe=f"(after the {role} restart)")
        wait_completed(swap_id, timeout=600)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "restarted": container,
            "restart_point": restart_point, "taker_schedule_after_restart": sorted(classes)}


# The Zcash Taker's points between the take and a terminal state: the Taker Node
# sends its first lock itself, so the take and the lock in flight are one point;
# the first lock final reads awaiting_second_lock (the restart scenario's point;
# refund_available only once the claim window closed). The refund path has no
# take-time point here (zec-taker-refund runs under the refund profile group).
ZEC_KILL_POINTS = (
    ("taken", {"not_activated", "awaiting_first_lock"}),
    ("first lock final", {"awaiting_second_lock", "refund_available"}),
    ("both legs locked", {"claim_available"}),
    ("claim sent", {"claim_in_progress"}),
)


def lez_balances() -> dict:
    return {role: lez_settlement_balance(lez_owner_account(role)) for role in ("maker", "taker")}


def assert_lez_settled(before: dict, taker_state: str, maker_phase_end: str, surplus: dict | None = None) -> dict:
    """A Zcash swap's LEZ leg to the unit: the lot moved when both Nodes say
    completed, nothing moved when they say refunded. `surplus` ({role: units})
    is what a stranger's credit to the custody adds to the ending's recipient;
    unset, it is the running custody credit's (custody_credit_surplus), {} without one."""
    if taker_state not in {"completed", "refunded"} or (maker_phase_end == "completed") != (taker_state == "completed"):
        raise Failure(f"the Nodes disagree: Taker {taker_state}, Maker {maker_phase_end}")
    # The balances are the indexer's, which serves finalized state only, while
    # the Nodes conclude on sequencer inclusion (lez_claim_observation.rs): a
    # claim included just before the read can still be unfinalized. Wait until
    # LEZ is final through the sequencer's tip as of now.
    tip = lez_rpc_number(STACK_SEQUENCER_URL, "getLastBlockId")
    if isinstance(tip, int):
        started = time.time()
        wait_lez_final_through(tip, timing_profile(), "the swap's last LEZ transaction")
        log(f"  LEZ is final through block {tip} after {time.time() - started:.0f}s")
    else:
        log("  the sequencer's tip is unreadable; reading the balances without waiting")
    deltas = {role: balance - before[role] for role, balance in lez_balances().items()}
    want = {role: amounts["lez_units"] for role, amounts in
            expected_settlement(taker_state, REVERSE, FOREIGN_UNITS, LEZ_UNITS).items()}
    for role, units in (custody_credit_surplus(taker_state) if surplus is None else surplus).items():
        want[role] += units
    if deltas != want:
        raise Failure(f"the LEZ balances moved {deltas}, a {taker_state} swap moves {want}")
    log(f"  settled {taker_state}: LEZ moved {deltas} as both Nodes say")
    return {"lez_before": before, "lez_deltas": deltas, "outcome": taker_state}


def scenario_zec_kill_walk(stamp: str, role: str) -> dict:
    """R4 for Zcash: the role's container killed with SIGKILL at each of
    ZEC_KILL_POINTS, one fresh take-time swap per point; each swap completes on
    both Nodes and its LEZ leg moves the lot (assert_lez_settled)."""
    walked = []
    for index, (point, states) in enumerate(ZEC_KILL_POINTS):
        suffix = f"-k{index}"
        before = lez_balances()
        corridor = zec_provision()
        swap_id = zec_take_or_resume(corridor["offer_id"], stamp, suffix)
        config = zec_taker_actor_config(corridor["receipt_output"])
        if point == "claim sent":
            view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                                  describe=zec_flow())
            call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}{suffix}",
                                                  "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                 timeout=300)
            killed = kill_at(role, swap_id, point, states)
            zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
            wait_completed(swap_id, timeout=600)
        else:
            if point != "taken":
                zec_wait_until(swap_id, config, states | {"claim_available"}, timeout=2400, corridor=corridor,
                               describe=f"(kill point {point})")
            killed = kill_at(role, swap_id, point, states)
            zec_finish(swap_id, config, corridor, stamp, suffix)
        walked.append({"swap_id": swap_id, "kill": killed,
                       **assert_lez_settled(before, taker_view(swap_id)["state"], maker_phase(swap_id))})
    return {"role": role, "points": walked}


ZEC_SURVIVOR_CLAIM_BLOCKS = 3


def scenario_zec_survivor(stamp: str) -> dict:
    """ZEC analogue of `survivor`: the Taker Node stopped right after its Zcash
    claim was broadcast; the Maker completes alone (from the claim's preimage,
    in the mempool or once zebra includes it — zebra is mined from here); the
    Taker Node restarted and its supervisor carrying the actor to completed.

    Selling LEZ the claim is the Taker's revealing Zcash transaction, and
    nothing but this harness mines zebra, so a claim in zebra's mempool at the
    stop confirms while the Taker is down: #103 item 14's case (a) for the ZEC
    pair. The Maker can complete alone only from that broadcast claim (it
    carries the preimage the Maker's LEZ claim needs), so the Taker is stopped
    only once the claim is in the mempool, and its confirmation is asserted
    before the Taker comes back (`claim_confirmed_while_stopped`)."""
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                           describe=zec_flow())
    call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                          "swap_id": swap_id, "expected_generation": view["progress_generation"]},
         timeout=300)
    held = []
    if zec_taker_sells_lez() and not ZEC_PUBLIC:
        zec_poll_until("the Taker's Zcash claim in zebra's mempool", 300, lambda: bool(zec_mempool()))
        held = list(zec_mempool())
        log(f"  the Taker's Zcash claim {held[0][:12]} waits in zebra's mempool, unconfirmed")
    log(f"  stopping the Taker Node right after its {zec_taker_claims()} claim")
    node_stop("taker")
    confirmed_while_stopped = False
    try:
        wait = Wait("the Maker to complete without the Taker", 1800)
        while wait.running():
            phase = maker_phase(swap_id)
            pool = zebra("getrawmempool")
            if phase == "completed":
                break
            wait.note(phase, f"maker {phase} | zebra mempool {len(pool) if isinstance(pool, list) else '?'}")
            if isinstance(pool, list) and pool:
                zebra_mine(1, f"mempool had {[t[:12] for t in pool]}")
            time.sleep(20)
        else:
            raise wait.failure()
        if held:
            # The Maker claims LEZ from the preimage in the mempool claim, so it
            # can complete before the loop above has mined at all (on LEZ v0.4.1
            # it does within seconds). The claim is mined here, the Taker still
            # down; a claim that ZEC_SURVIVOR_CLAIM_BLOCKS blocks leave out fails.
            confirmations = 0
            for mined in range(ZEC_SURVIVOR_CLAIM_BLOCKS + 1):
                confirmations = int((zebra("getrawtransaction", [held[0], 1]) or {}).get("confirmations") or 0)
                if confirmations >= 1 or mined == ZEC_SURVIVOR_CLAIM_BLOCKS:
                    break
                zebra_mine(1, f"the Maker completed; the Taker's claim {held[0][:12]} waits in the mempool")
            if confirmations < 1:
                raise Failure(f"the Maker completed but the Taker's claim {held[0][:12]} is still unconfirmed "
                              f"after {ZEC_SURVIVOR_CLAIM_BLOCKS} more block(s)")
            confirmed_while_stopped = True
            log(f"  the Taker's claim {held[0][:12]} confirmed ({confirmations}) while the Taker Node was down")
    finally:
        node_start("taker")
        wait_healthy("taker")
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(Taker back)")
    wait_completed(swap_id, timeout=600)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "claim_confirmed_while_stopped": confirmed_while_stopped}


def scenario_zec_regenerated_config(stamp: str) -> dict:
    """ZEC analogue of `regenerated-config`: a swap agreed at take time under one
    rendering of the Node's configuration survives a re-render (gen-config.sh)
    and a Taker Node restart: the Node reloads it from the swap's own directory
    (zec-taker-prepared.json, its receipt and its copy of the actor
    configuration) and it stays actionable to completion."""
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    zec_wait_until(swap_id, config, {"awaiting_second_lock", "claim_available"}, timeout=1200, corridor=corridor,
                    describe="(Taker first lock final)")
    regenerate_runtime_config()
    log("  restarting the Taker Node onto the re-rendered configuration")
    node_restart("taker")
    wait_healthy("taker")
    listed = [s for s in call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"] if s["swap_id"] == swap_id]
    if len(listed) != 1 or listed[0]["state"] in TERMINAL:
        raise Failure(f"the swap did not reload after the restart: {listed}")
    log(f"  swap {swap_id[:12]} reloaded as {listed[0]['state']}")
    zec_finish(swap_id, config, corridor, stamp)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "reloaded_state": listed[0]["state"]}


def scenario_zec_tampered_config(stamp: str) -> dict:
    """ZEC analogue of `tampered-config`: two swaps are agreed at take time; the
    actor configuration the first one runs under (the swap's own copy, pinned
    by its receipt) is altered by one byte. After a Taker Node restart that
    swap is not actionable and a claim on it is refused, while the Node
    starts, reports healthy and carries the second swap, whose files nobody
    touched, to completion: one swap's altered file fails that swap closed and
    nothing else."""
    zec_provision(swaps=2)
    corridors = list(ZEC_CORRIDORS)
    if len(corridors) != 2:
        raise Failure(f"expected two offers, the run has {len(corridors)}")
    swaps = []
    for index, corridor in enumerate(corridors):
        swap_id = zec_take_or_resume(corridor["offer_id"], stamp, "-ab"[index:index + 1].join(["-", ""]))
        swaps.append((swap_id, zec_taker_actor_config(corridor["receipt_output"]), corridor))
    (swap_id, config, corridor), (other_id, other_config, other_corridor) = swaps
    node_run("taker", "sh", "-c", f"printf '\n' >> {config}")
    log(f"  appended one byte to the actor configuration of swap {swap_id[:12]} ({config}); "
        f"swap {other_id[:12]} is left as it was taken")
    node_restart("taker")
    wait_healthy("taker")
    listing = call("taker", "taker_swap_list_v1", {"schema_version": 1})["swaps"]
    listed = [s for s in listing if s["swap_id"] == swap_id]
    state = listed[0]["state"] if listed else "absent"
    reply = rpc("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-tampered-{stamp}",
                                                 "swap_id": swap_id, "expected_generation": 0}, timeout=120)
    if "result" in reply:
        raise Failure(f"a claim was accepted on a swap whose saved actor configuration was altered ({state})")
    if listed and state not in {"attention_required"}:
        raise Failure(f"the altered swap still lists as {state} instead of attention_required")
    category = (reply["error"].get("data") or {}).get("category") if isinstance(reply["error"].get("data"), dict) else None
    log(f"  swap {swap_id[:12]} after the tamper: {state}; claim refused ({category or reply['error'].get('message')})")
    other = [s for s in listing if s["swap_id"] == other_id]
    if len(other) != 1 or other[0]["state"] in TERMINAL:
        raise Failure(f"the untouched swap {other_id[:12]} did not reload beside the altered one: {other}")
    log(f"  the untouched swap {other_id[:12]} reloaded as {other[0]['state']}; carrying it to completion")
    zec_finish(other_id, other_config, other_corridor, stamp, "-b")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "state_after_tamper": state, "claim_refusal": category,
            "untouched_swap_id": other_id, "untouched_reloaded_state": other[0]["state"], "untouched_completed": True}


def zec_export_tool(swap_id: str) -> bool:
    """`node-e2e.py --pair Zcash zec-export --swap-id …`: the ZEC counterpart of
    export-node-evidence.py for the desk journeys. A ZEC swap has no Bitcoin
    swap store to read; its evidence is the corridor (id, profile), the Taker
    actor's durable status, both Nodes' swap views, and the zebra transactions
    that spend the provisioned coinbase output (the Maker's funding) and the
    funding output itself (the Taker's claim or the Maker's refund), with their
    heights. Written to runtime/evidence/zec/<swap_id>.json."""
    # An export reads the corridor the Nodes already run with; provisioning a
    # fresh one here would recreate both Nodes and discard the swap it is
    # meant to document (it did, once, 2026-10-29 18:24Z).
    if os.environ.get("LEZ_ZEC_REUSE_CORRIDOR") != "1":
        raise Failure("zec-export reads the live corridor: run it with LEZ_ZEC_REUSE_CORRIDOR=1 "
                      "(and the runtime env), it never provisions")
    corridor = zec_provision(swap_id=swap_id)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
    spend = zec_spend_of((funding[0], 0), funding[1]) if funding else None
    maker = rpc("maker", "maker_actor_monitor_v1", {"id": swap_id}, timeout=30)
    evidence = {
        "schema_version": 1, "swap_id": swap_id, "pair": "Zcash", "direction": ROUTE["direction"],
        "corridor": corridor["run_id"], "profile": corridor["profile"], "offer_id": corridor["offer_id"],
        "zcash_refund_height": corridor["zcash_refund_height"],
        "taker": {"node_view": taker_view(swap_id), "actor_status": zec_status(config)},
        "maker": {"node_view": maker.get("result"), "error": maker.get("error")},
        "zebra": {
            "tip_height": int(zebra("getblockcount")),
            "provisioned_outpoint": {"transaction_id": outpoint[0], "output_index": outpoint[1]},
            "maker_funding": {"transaction_id": funding[0], "height": funding[1]} if funding else None,
            "funding_output_spend": {"transaction_id": spend[0], "height": spend[1]} if spend else None,
        },
        "exported_at_unix_seconds": int(time.time()),
    }
    out = LANE_RUNTIME / "evidence" / "zec"; out.mkdir(parents=True, exist_ok=True)
    path = out / f"{swap_id}.json"
    path.write_text(json.dumps(evidence, indent=2, sort_keys=True) + "\n")
    log(f"  ZEC evidence written to {path} (taker {evidence['taker']['node_view'].get('state')}, "
        f"maker {((maker.get('result') or {}).get('progress') or {}).get('observation', {}).get('phase', '?')}, "
        f"funding {funding and funding[1]}, spend {spend and spend[1]})")
    return True


def zec_refund_tail_tool(swap_id: str) -> bool:
    """`node-e2e.py --pair Zcash zec-refund-tail --swap-id …`: the host side of a
    desk refund journey after the Taker desk admitted its LEZ refund. Mines
    zebra to the agreement's refund height, queues the Maker's refund (the
    operator action the Maker desk has no button for), and waits for the
    Maker's Zcash refund in a block; the Taker's own observation of that refund
    is its Node's re-drive of the admitted refund (or the desk's "Resubmit
    refund" once the row looks stuck), so it is left to the Taker."""
    os.environ["LEZ_ZEC_REUSE_CORRIDOR"] = "1"
    corridor = zec_provision(swap_id=swap_id)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
    if funding is None:
        log("FAILED: no zebra block spends the provisioned outpoint (the Maker never funded)")
        return False
    stamp = corridor["run_id"].rsplit("-", 1)[1]
    try:
        result = zec_maker_refund_tail(swap_id, stamp, config, corridor, funding, taker_observes=False)
    except Failure as failure:
        log(f"FAILED: {failure}")
        return False
    log(f"  Maker refunded Zcash in block {result['zcash_refund']['height']} ({result['zcash_refund']['transaction_id'][:12]}…); Maker {result['maker_terminal_phase']}")
    return True


def zec_drive_many_tool(swap_ids: list[str], until: str, timeout: int) -> bool:
    """`zec-wait --swap-id a --swap-id b --until <state>`: the desk's concurrent
    journey waits for both swaps on the corridor the Nodes run with."""
    os.environ["LEZ_ZEC_REUSE_CORRIDOR"] = "1"
    swaps = []
    try:
        for swap_id in swap_ids:
            corridor = dict(zec_provision(swap_id=swap_id))
            config = zec_taker_actor_config(corridor["receipt_output"])
            swaps.append((swap_id, config, corridor))
        views = zec_wait_all_until(swaps, set(until.split("|")), timeout, describe=f"(zec-drive to {until})")
    except Failure as failure:
        log(f"FAILED: {failure}")
        return False
    for swap_id, view in views.items():
        log(f"  taker {swap_id[:12]} is {view.get('state')}")
    return True


def zec_drive_tool(swap_id: str, until: str, timeout: int, mine_pending_only: bool = False,
                   until_phase: str | None = None) -> bool:
    """`node-e2e.py --pair Zcash zec-wait --swap-id … --until <state>`: the desk
    journeys' wait between their steps (ui-e2e.sh): the Taker Node drives its
    actor, this polls both Nodes and mines zebra for a reason, on the corridor
    the Nodes currently run with. No preflight, no summary file. `zec-drive` is
    the same with a hand drive per poll (diagnosis)."""
    os.environ["LEZ_ZEC_REUSE_CORRIDOR"] = "1"
    corridor = zec_provision(swap_id=swap_id)
    config = zec_taker_actor_config(corridor["receipt_output"])
    try:
        if until_phase:
            # A refund journey stops at the actor's phase, once the Maker's
            # Zcash funding is in (both legs locked): the Node's state there
            # is claim_available, which the journey must not act on.
            view = zec_wait_until_phase(swap_id, config, set(until_phase.split("|")), timeout, corridor,
                                         mine_pending_only=mine_pending_only, describe=f"(zec-drive to phase {until_phase})")
        else:
            view = zec_wait_until(swap_id, config, set(until.split("|")), timeout, corridor, describe=f"(zec-drive to {until})",
                                   mine_pending_only=mine_pending_only)
    except Failure as failure:
        log(f"FAILED: {failure}")
        return False
    # A state drive returns the Taker's view, a phase drive the actor's last effect.
    log(f"  taker {swap_id[:12]} is {view.get('state') or view.get('phase')}")
    return True


def zec_wait_until_phase(swap_id: str, config: str, phases: set[str], timeout: int, corridor: dict,
                         mine_pending_only: bool, describe: str = "") -> dict:
    """Polls until the Taker actor's own durable phase is in `phases` (the Node
    reads awaiting_second_lock from the Taker's confirmed lock until the
    Maker's lock or the close of the claim window, so a journey that has to
    stop at both legs locked waits for the phase instead). With
    `mine_pending_only` a zebra
    block is generated only to include what waits in the mempool, never for
    depth: that keeps the Maker's funding at one confirmation, below the
    pre-reveal gate."""
    timeout = zec_timeout(timeout)
    wait = Wait(f"the Taker actor of {swap_id[:12]} to reach phase {'/'.join(sorted(phases))} {describe}".rstrip(),
                timeout)
    next_depth = 0.0
    while wait.running():
        effect = zec_poll_effect(config)
        phase = (effect or {}).get("phase") or zec_actor_phase(config)
        view = taker_view(swap_id)
        state = view["state"]
        reason = view.get("attention_reason") or view.get("last_failure_class")
        described = zec_describe(effect) if effect else f"actor at {phase or '-'}"
        wait.note((state, described, reason),
                  lambda: f"taker {state}{' (' + reason + ')' if reason else ''} | {described} "
                          f"| maker {maker_phase(swap_id)} | zebra {zebra('getblockcount')}")
        if phase in phases:
            return {"phase": phase, "state": state}
        if state in TERMINAL:
            raise Failure(f"swap {swap_id[:12]} ended in {state} while waiting for phase {sorted(phases)} {describe}")
        if mine_pending_only or time.time() < next_depth:
            zec_mine_pending()
        else:
            zec_mining_policy(phase, corridor)
            next_depth = time.time() + ZEC_DEPTH_SECONDS
        time.sleep(ZEC_POLL_SECONDS)
    raise wait.failure()


# (swap id, request id) -> the generation the Taker admitted that refund request at.
ZEC_REFUND_REQUESTS: dict[tuple[str, str], int] = {}
# zec-kill-<role>-refund (R4): the refund path's two kill points, on one
# zec-maker-refund swap (scenario_zec_maker_refund's kill_role), as kill-<role>
# has them for Bitcoin. They are tests of their own because the refund journeys
# are agreed under the refund profiles (zec_refund_profile; regress.sh's zec-v6
# group), not the ones zec-kill-<role> walks under. At the first point both legs
# are locked and nothing is claimed or refunded: the Taker's Node reads
# claim_available, or, selling LEZ with the Maker's funding kept one deep,
# still awaiting_second_lock or refund_available.
ZEC_REFUND_KILL_POINTS = ("both legs locked, refund times running", "refund admitted")
ZEC_REFUND_LOCKED_STATES = {"awaiting_second_lock", "refund_available", "claim_available"}
ZEC_REFUND_ADMITTED_STATES = {"refund_available", "refund_in_progress"}


def zec_refund_until_terminal(swap_id: str, stamp: str, timeout: int,
                              until: frozenset[str] = frozenset({"refunded"}), mine_pending: bool = False,
                              kill_role: str | None = None, killed: list | None = None) -> dict:
    """The Taker's LEZ refund as an operator action, repeated with one request id:
    the Node answers taker_action_execution_unavailable until the actor's recovery
    checks pass (lock confirmed, maker lock proven absent or the deadline gone),
    admits it once they do, and a replay re-drives the admitted recovery, which
    is also how the Taker observes its refund finalising (the Node never drives a
    ZEC actor on its own). Returns the Taker's view once its state is in `until`;
    attention_required and completed fail. With both legs locked the Node reads
    `refund_in_progress` from the admission until the Taker has observed the
    Maker's Zcash refund, then `refunded`; a caller that has to act in between
    (mine to the refund height, queue the Maker's refund) asks for either and
    comes back for `refunded`. With `mine_pending` zebra is generated for
    whatever waits in its mempool (the Taker's own Zcash refund when it sold
    ZEC): a LEZ refund needs no block from here. With `kill_role` that role's
    container is killed once the refund is admitted (kill_at, appended to
    `killed`); the same request is then replayed as before."""
    wait = Wait(f"the Taker's refund of {swap_id[:12]} to reach {'/'.join(sorted(until))}", timeout)
    attempt = 0
    request_id = f"e2e-refund-{stamp}"
    while wait.running():
        view = taker_view(swap_id)
        wait.note(view["state"], lambda: f"taker {view['state']} (generation {view.get('progress_generation')}) "
                                         f"| maker {maker_phase(swap_id)}")
        if view["state"] in until:
            return view
        if view["state"] in {"attention_required", "completed"}:
            raise Failure(f"swap {swap_id[:12]} ended in {view['state']} instead of {'/'.join(sorted(until))}")
        attempt += 1
        # A replay carries the generation the request was admitted at (as the
        # desk does): the Node matches the durable record on it, and admits a
        # refund replay through the leg-refunded phases even after the actor's
        # revision moved on. A fresh generation would be a different request.
        generation = ZEC_REFUND_REQUESTS.get((swap_id, request_id), view["progress_generation"])
        reply = rpc("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": request_id,
                                                     "swap_id": swap_id, "expected_generation": generation},
                    timeout=300)
        if "result" in reply:
            ZEC_REFUND_REQUESTS.setdefault((swap_id, request_id), generation)
            if not reply["result"].get("was_replay") or attempt % 4 == 1:
                log(f"  refund request {'replayed' if reply['result'].get('was_replay') else 'admitted'} "
                    f"(attempt {attempt}, taker {view['state']} | maker: {maker_phase(swap_id)})")
            if kill_role and not reply["result"].get("was_replay"):
                killed.append(kill_at(kill_role, swap_id, ZEC_REFUND_KILL_POINTS[1], ZEC_REFUND_ADMITTED_STATES))
        else:
            category = (reply["error"].get("data") or {}).get("category")
            if category not in {"taker_action_execution_unavailable", "taker_action_conflict", "taker_action_unavailable"}:
                raise Failure(f"taker_swap_refund_v1 failed: {json.dumps(reply['error'])[:300]}")
            if attempt % 4 == 1:
                log(f"  refund not yet accepted (attempt {attempt}: {category}); taker {view['state']} | maker: {maker_phase(swap_id)}")
        if mine_pending:
            zec_mine_pending()
        time.sleep(5)
    raise wait.failure()


def wait_maker_terminal(swap_id: str, timeout: int, describe: str) -> str:
    wait = Wait(f"the Maker's {swap_id[:12]} to reach a terminal state {describe}".rstrip(), timeout)
    while wait.running():
        view = maker_view(swap_id)
        phase = maker_phase(swap_id)
        wait.note(phase, f"maker {phase} (schedule {view.get('schedule_state')})")
        if view.get("schedule_state") == "terminal":
            return phase
        time.sleep(3)
    raise wait.failure()


def zec_outpoint_unspent(outpoint: tuple[str, int]) -> bool:
    return zebra("gettxout", [outpoint[0], outpoint[1]]) is not None


def zec_cut_maker_zebra_route() -> None:
    """The Maker Node reaches zebra through the socat forwarder its entrypoint
    starts (127.0.0.1:18232 -> zebra). Killing it leaves the Maker able to
    observe the Taker's LEZ lock through its sidecar but unable to plan or
    submit its Zcash funding (connection refused); the next container start
    brings the forwarder back."""
    node_run("maker", "pkill", "-f", "TCP:[^ ]*:18232")


def zec_cut_maker_lez_submit_route() -> None:
    """The Maker Node reaches the LEZ sequencer through the socat forwarder its
    entrypoint starts (127.0.0.1:3040 -> sequencer); the indexer forwarder
    (8779) is another process. Killing the sequencer one leaves the Maker able
    to observe the Taker's Zcash funding through its sidecar but unable to
    submit its LEZ lock; the next container start brings the forwarder back."""
    node_run("maker", "pkill", "-f", "TCP:[^ ]*:3040")


def wait_maker_phase(swap_id: str, phases: set[str], timeout: int, describe: str) -> str:
    wait = Wait(f"the Maker's {swap_id[:12]} to reach {'/'.join(sorted(phases))} {describe}".rstrip(), timeout)
    while wait.running():
        view = maker_view(swap_id)
        phase = maker_phase(swap_id)
        wait.note(phase, f"maker {phase} (schedule {view.get('schedule_state')})")
        if phase in phases:
            return phase
        time.sleep(3)
    raise wait.failure()


def scenario_zec_taker_refund(stamp: str, cut: bool = False) -> dict:
    """The Taker locks LEZ, the Maker never funds Zcash, the Taker refunds at
    the agreement's LEZ refund time (4 min after provisioning on the refund
    journeys' profile) and the Maker reconciles the refunded leg once it is back.

    The Maker has to observe the Taker's lock before it goes down: the SDK's
    agreement-ordered recovery starts from an observed first leg
    (`next_refund_step` has no Offered arm, the actor's recovery gate agrees),
    so a Maker that only ever saw the offer has nothing to reconcile and stays
    at `offered`. Its zebra route is therefore cut instead of stopping it at
    once: it observes the LEZ lock through the sidecar, cannot plan the Zcash
    funding, and is stopped at `taker_lock_confirmed`. With `cut`
    (zec-taker-refund-offline, R2) Chat and Delivery are cut before the Maker
    is stopped and stay cut through the Taker's refund (as taker-refund's)."""
    if not zec_taker_sells_lez():
        return scenario_zec_taker_refund_foreign(stamp, cut)
    corridor = zec_provision(profile=zec_refund_profile())
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    log("  cutting the Maker Node's zebra route: it will observe the Taker's lock but cannot fund Zcash")
    zec_cut_maker_zebra_route()
    try:
        zec_wait_until_phase(swap_id, config, {"taker_lock_confirmed", "awaiting_maker_confirmations", "both_legs_locked"},
                              timeout=1500, corridor=corridor, mine_pending_only=True,
                              describe="(Taker LEZ lock confirmed, Maker without zebra)")
        wait_maker_phase(swap_id, {"taker_lock_confirmed", "awaiting_maker_confirmations", "both_legs_locked"},
                         timeout=900, describe="(Maker observing the Taker's LEZ lock without zebra)")
        if zec_outpoint_unspent(outpoint) is not True:
            raise Failure("the provisioned coinbase outpoint was spent although the Maker's zebra route was cut")
        log("  the Maker observed the Taker's LEZ lock; stopping the Maker Node so it never funds Zcash")
        if cut:
            cut_delivery_and_chat().stop()
        node_stop("maker")
        # The LEZ escrow refunds only once the chain clock passes the agreement's
        # refund time: provisioning time + the profile's delay (4 min on the
        # refund journeys' profile). The provisioning summary does not carry it, so it is
        # taken from the corridor's run id stamp, which the script sets to the
        # provisioning second.
        opens = stamp_time(corridor["run_id"]) + corridor["lez_refund_delay_seconds"]
        wait_until(opens + 15, "for the agreement's LEZ refund time (the profile's delay after provisioning)")
        log("  the Taker's LEZ lock is confirmed, the Maker is down and the LEZ refund time has passed")
        zec_refund_until_terminal(swap_id, stamp, timeout=1800)
        log("  Taker refunded its LEZ escrow")
        held = assert_taker_side_cut(maker_stopped=True) if cut else None
    finally:
        start_maker_after_cut(cut)
    if cut:
        assert_restored()
    # Back up, the Maker's own drive re-observes the Taker's lock and finds the
    # escrow refunded, which its funding path refuses (no Zcash is ever sent).
    # The operator's refund action runs the agreement-ordered recovery: the
    # non-owner observes the Taker's LEZ refund and ends Refunded, as the
    # SDK's one-leg recovery test does for both roles.
    if maker_view(swap_id).get("schedule_state") != "terminal":
        result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-taker-refund-{stamp}")
        log(f"  Maker refund queued: {json.dumps(result)[:160]}")
    phase = wait_maker_terminal(swap_id, timeout=1200, describe="(reconciling the refunded LEZ leg)")
    if zec_outpoint_unspent(outpoint) is not True:
        raise Failure("the provisioned coinbase outpoint was spent: the Maker funded Zcash after all")
    log(f"  zebra: the provisioned coinbase outpoint {outpoint[0][:12]}:{outpoint[1]} is still unspent; Maker ended {phase}")
    if phase not in {"refunded", "taker_leg_refunded"}:
        raise Failure(f"the Maker ended in {phase}, not a refunded phase")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "maker_terminal_phase": phase, "zcash_funding_outpoint_unspent": True, "cut": cut,
            "taker_probe_at_refund": held}


def scenario_zec_taker_refund_foreign(stamp: str, cut: bool = False) -> dict:
    """TakerSellsForeign: the Taker funds the Zcash HTLC, the Maker never locks
    LEZ, the Taker refunds its Zcash at the agreement's refund height and the
    Maker reconciles the refunded leg once it is back. As in the other
    direction the Maker must have observed the Taker's first lock before it
    goes down, so its sequencer route is cut instead of stopping it at once:
    it observes the Zcash funding through its sidecar, cannot submit the LEZ
    lock, and is stopped at `taker_lock_confirmed`."""
    corridor = zec_provision(profile=zec_refund_profile())
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    log("  cutting the Maker Node's sequencer route: it will observe the Taker's Zcash funding but cannot lock LEZ")
    zec_cut_maker_lez_submit_route()
    try:
        zec_wait_until_phase(swap_id, config, {"taker_lock_confirmed", "awaiting_maker_confirmations", "both_legs_locked"},
                              timeout=1500, corridor=corridor, mine_pending_only=False,
                              describe="(Taker Zcash funding confirmed, Maker without a sequencer route)")
        wait_maker_phase(swap_id, {"taker_lock_confirmed", "awaiting_maker_confirmations", "both_legs_locked"},
                         timeout=900, describe="(Maker observing the Taker's Zcash funding without a sequencer route)")
        funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
        if funding is None:
            raise Failure("the Taker's actor confirmed its lock, but no zebra block spends the provisioned outpoint")
        if zec_actor_phase(config) != "taker_lock_confirmed":
            raise Failure(f"the Maker locked LEZ although its sequencer route was cut (Taker actor at {zec_actor_phase(config)})")
        log(f"  Taker's Zcash funding {funding[0]} is in zebra block {funding[1]}; the Maker observed it; "
            "stopping the Maker Node so it never locks LEZ")
        if cut:
            cut_delivery_and_chat().stop()
        node_stop("maker")
        height = int(zebra("getblockcount"))
        if height < corridor["zcash_refund_height"]:
            zebra_mine(corridor["zcash_refund_height"] - height, "the agreement's Zcash refund height")
        log("  the Taker's Zcash funding is confirmed, the Maker is down and the refund height is reached")
        zec_refund_until_terminal(swap_id, stamp, timeout=1800, mine_pending=True)
        log("  Taker refunded its Zcash HTLC")
        held = assert_taker_side_cut(maker_stopped=True) if cut else None
    finally:
        start_maker_after_cut(cut)
    if cut:
        assert_restored()
    # Back up, the Maker re-observes the Taker's funding and finds it refunded;
    # the operator's refund action runs the agreement-ordered recovery and the
    # non-owner ends Refunded.
    if maker_view(swap_id).get("schedule_state") != "terminal":
        result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-taker-refund-{stamp}")
        log(f"  Maker refund queued: {json.dumps(result)[:160]}")
    phase = wait_maker_terminal(swap_id, timeout=1200, describe="(reconciling the refunded Zcash leg)")
    refund_tx = zec_spend_of((funding[0], 0), funding[1])
    if refund_tx is None:
        raise Failure("no zebra block spends the Taker's funding output: the Taker did not refund Zcash")
    log(f"  Taker's Zcash refund {refund_tx[0]} is in zebra block {refund_tx[1]}; Maker ended {phase}")
    if phase not in {"refunded", "taker_leg_refunded"}:
        raise Failure(f"the Maker ended in {phase}, not a refunded phase")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "maker_terminal_phase": phase,
            "zcash_funding": {"transaction_id": funding[0], "height": funding[1]},
            "zcash_refund": {"transaction_id": refund_tx[0], "height": refund_tx[1]},
            "zcash_refund_height": corridor["zcash_refund_height"], "cut": cut, "taker_probe_at_refund": held}


def zec_maker_zcash_refund_first(swap_id: str, stamp: str, corridor: dict, funding: tuple[str, int],
                                 timeout: int, queue_refund: bool = True) -> tuple[str, int]:
    """Selling LEZ with the Taker's claim never sent: the Maker-funded Zcash leg
    refunds first, between the Zcash refund height H_z and the Taker's claim
    window close (T_lez minus the profile's margin), as ADR 0216 states. Mines
    zebra to H_z at once (one RPC, so the Taker's reveal gate, tip + R < H_z,
    is closed when it next looks), queues the Maker's refund (the operator
    action the Maker desk has no button for) unless `queue_refund` is false,
    and waits for its Zcash refund in a block and the Maker at
    maker_leg_refunded. With `queue_refund` false nothing is queued: the Maker
    Node refunds on its own (its drive records the Zcash tip, its actor reports
    refund_zcash from H_z, and the supervisor alternates observing the
    Taker's claim and recovering). Fails unless the refund is in a block before
    the window closes. Returns the refund transaction and height."""
    opens = stamp_time(corridor["run_id"]) + corridor["lez_refund_delay_seconds"]
    closes = opens - corridor["required_margin_seconds"]
    log("  mining zebra to the agreement's refund height now: the Maker's Zcash refund is the earlier one")
    height = int(zebra("getblockcount"))
    if height < corridor["zcash_refund_height"]:
        zebra_mine(corridor["zcash_refund_height"] - height, "Zcash refund height")
    if time.time() >= closes:
        raise Failure("the Zcash refund height was reached only after the Taker's claim window closed: "
                      "the scenario cannot show the Maker refunding inside the window")
    if queue_refund and maker_view(swap_id).get("schedule_state") != "terminal":
        try:
            result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-maker-refund-{stamp}")
            log(f"  Maker refund queued: {json.dumps(result)[:160]}")
        except Failure as error:
            if "conflicts with durable state" not in str(error):
                raise
            log("  Maker refund request already recorded for this run; continuing")
    wait = Wait(f"the Maker's Zcash refund of {swap_id[:12]} in a block", timeout)
    while wait.running():
        zec_mine_pending()
        refund_tx = zec_spend_of((funding[0], 0), funding[1])
        phase = maker_phase(swap_id)
        if refund_tx and phase in {"maker_leg_refunded", "refunded"}:
            log(f"  Maker's Zcash refund {refund_tx[0]} is in zebra block {refund_tx[1]} ({phase}), "
                f"{int(closes - time.time())} s before the claim window closes")
            return refund_tx
        if time.time() >= closes:
            raise Failure(f"the Maker's Zcash refund was not in a block when the Taker's claim window closed "
                          f"(maker {phase}, refund {'in a block' if refund_tx else 'not in a block'})")
        wait.note((phase, bool(refund_tx)), lambda: f"maker {phase}, refund {'in a block' if refund_tx else 'not in a block'} "
                                                    f"| zebra {zebra('getblockcount')}")
        time.sleep(5)
    raise wait.failure()


def scenario_zec_maker_refund(stamp: str, kill_role: str | None = None) -> dict:
    """Selling LEZ, both legs locked and the Taker never claims: the Maker's
    Zcash funding is kept at one confirmation (below the Taker's pre-reveal
    gate), so no secret is revealed. The Maker-funded leg refunds first: once
    the Taker's claim window has closed (the agreement's LEZ refund time minus
    the profile's margin) zebra is mined to the agreement's refund height and
    the Maker Node refunds its Zcash on its own, with no operator action; at
    the LEZ refund time the Taker refunds its LEZ, and both Nodes end
    `refunded`. With `kill_role` (zec-kill-<role>-refund, R4) that role's
    container is killed with SIGKILL at each of ZEC_REFUND_KILL_POINTS: while
    both legs wait for the refund times, and again once the Taker's refund is
    admitted; both legs must still refund and no LEZ may have moved
    (assert_lez_settled)."""
    if not zec_taker_sells_lez():
        return scenario_zec_maker_refund_foreign(stamp, kill_role)
    before = lez_balances() if kill_role else None
    corridor = zec_provision(profile=zec_refund_profile())
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    # Both legs locked, the Maker's funding at one confirmation: below the
    # Taker's pre-reveal gate (two), so the Taker cannot claim Zcash.
    zec_wait_until_phase(swap_id, config, {"both_legs_locked", "awaiting_maker_confirmations"}, timeout=2400,
                          corridor=corridor, mine_pending_only=True, describe="(Taker LEZ lock → Maker Zcash funding)")
    funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
    if funding is None:
        raise Failure("the Taker observed the Maker's lock, but no zebra block spends the provisioned outpoint")
    log(f"  Maker's Zcash funding {funding[0]} is in zebra block {funding[1]}; the Taker never claims")
    killed = [kill_at(kill_role, swap_id, ZEC_REFUND_KILL_POINTS[0], ZEC_REFUND_LOCKED_STATES)] if kill_role else []
    opens = stamp_time(corridor["run_id"]) + corridor["lez_refund_delay_seconds"]
    # No operator action: the Maker Node's own supervisor refunds its earlier
    # Zcash leg (ObserveThenRecover); the desk journey queues it by hand.
    refund_tx = zec_maker_zcash_refund_first(swap_id, stamp, corridor, funding, timeout=1500,
                                             queue_refund=False)
    refunded_at = int(time.time())
    log(f"  the Maker's Zcash refund landed {'before' if refunded_at < opens else 'after'} the LEZ refund time")
    if refunded_at >= opens:
        raise Failure("the Maker's Zcash refund landed after the agreement's LEZ refund time")
    wait_until(opens + 15, "for the agreement's LEZ refund time (the profile's delay after provisioning)")
    taker = zec_refund_until_terminal(swap_id, stamp, timeout=1800, kill_role=kill_role, killed=killed)
    log(f"  the Taker refunded its LEZ escrow; Taker ended {taker['state']}")
    maker_terminal = wait_maker_terminal(swap_id, timeout=900, describe="(observing the Taker's LEZ refund)")
    if maker_terminal not in {"refunded", "maker_leg_refunded", "taker_leg_refunded"}:
        raise Failure(f"the Maker ended in {maker_terminal}, not a refunded phase")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "zcash_funding": {"transaction_id": funding[0], "height": funding[1]},
            "zcash_refund": {"transaction_id": refund_tx[0], "height": refund_tx[1]},
            "zcash_refund_height": corridor["zcash_refund_height"],
            "zcash_refund_before_lez_refund_time": refunded_at < opens,
            "maker_terminal_phase": maker_terminal, "taker_terminal_state": taker["state"],
            **zec_refund_kills_settled(kill_role, killed, before, taker["state"], maker_terminal)}


def zec_refund_kills_settled(kill_role: str | None, killed: list, before: dict | None, taker_state: str,
                             maker_terminal: str) -> dict:
    """zec-kill-<role>-refund's end: the role was killed at both refund points
    and the swap's LEZ leg is back where it was (assert_lez_settled, refunded);
    {} without `kill_role`."""
    if not kill_role:
        return {}
    if [kill["point"] for kill in killed] != list(ZEC_REFUND_KILL_POINTS):
        raise Failure(f"the refund swap was killed at {[kill['point'] for kill in killed]}, not at both refund points")
    return {"role": kill_role, "kill": killed, **assert_lez_settled(before, taker_state, maker_terminal)}


def scenario_zec_maker_refund_foreign(stamp: str, kill_role: str | None = None, request_early: bool = False) -> dict:
    """TakerSellsForeign: the Taker funds the Zcash HTLC, the Maker locks LEZ,
    the Taker's LEZ claim is offered and never pressed; at the agreement's LEZ
    refund time the Maker refunds its LEZ escrow (the queued recovery, as the
    desk's Refund would), then zebra is mined to the Zcash refund height and
    the Taker refunds its HTLC; both Nodes end `refunded`. The LEZ refund
    comes first and the Zcash refund outlives it (F4). `kill_role` as in
    scenario_zec_maker_refund."""
    before = lez_balances() if kill_role else None
    corridor = zec_provision(profile=zec_refund_profile())
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                   describe="(Taker Zcash funding → Maker LEZ lock; the claim is offered and left alone)")
    funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
    if funding is None:
        raise Failure("the Taker's claim is offered, but no zebra block spends the provisioned outpoint")
    log(f"  Taker's Zcash funding {funding[0]} is in zebra block {funding[1]}; the Taker never claims")
    killed = [kill_at(kill_role, swap_id, ZEC_REFUND_KILL_POINTS[0], {"claim_available"})] if kill_role else []
    opens = stamp_time(corridor["run_id"]) + corridor["lez_refund_delay_seconds"]
    if request_early:
        # zec-maker-cli-refund: the Maker's supervisor recovers its LEZ on its
        # own once the actor's next action is refund_lez, and one Zcash attempt
        # can stay leased for minutes; asked before the LEZ refund time, the
        # request is carried by every attempt from then on and is the one that
        # refunds (as maker-cli-refund, MAKER_CLI_REFUND_LEAD_SECONDS)
        wait_until(opens - MAKER_CLI_REFUND_LEAD_SECONDS,
                   f"until {MAKER_CLI_REFUND_LEAD_SECONDS}s before the agreement's LEZ refund time")
    else:
        wait_until(opens + 15, "for the agreement's LEZ refund time (the profile's delay after provisioning)")
    if maker_view(swap_id).get("schedule_state") != "terminal":
        try:
            result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-maker-refund-{stamp}")
            log(f"  Maker refund queued: {json.dumps(result)[:160]}")
        except Failure as error:
            if "conflicts with durable state" not in str(error):
                raise
            log("  Maker refund request already recorded for this run; continuing")
    phase = wait_maker_phase(swap_id, {"maker_leg_refunded", "refunded"}, timeout=1500,
                             describe="(the Maker refunding its LEZ escrow)")
    log(f"  the Maker's LEZ leg is back ({phase}); mining zebra to the agreement's refund height")
    height = int(zebra("getblockcount"))
    if height < corridor["zcash_refund_height"]:
        zebra_mine(corridor["zcash_refund_height"] - height, "Zcash refund height")
    taker = zec_refund_until_terminal(swap_id, stamp, timeout=1800, mine_pending=True, kill_role=kill_role,
                                      killed=killed)
    refund_tx = zec_spend_of((funding[0], 0), funding[1])
    if refund_tx is None:
        raise Failure("no zebra block spends the Taker's funding output: the Taker did not refund Zcash")
    maker_terminal = wait_maker_terminal(swap_id, timeout=900, describe="(observing the Taker's Zcash refund)")
    log(f"  Taker's Zcash refund {refund_tx[0]} is in zebra block {refund_tx[1]}; Taker ended {taker['state']}, Maker {maker_terminal}")
    if maker_terminal not in {"refunded", "maker_leg_refunded", "taker_leg_refunded"}:
        raise Failure(f"the Maker ended in {maker_terminal}, not a refunded phase")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "zcash_funding": {"transaction_id": funding[0], "height": funding[1]},
            "zcash_refund": {"transaction_id": refund_tx[0], "height": refund_tx[1]},
            "zcash_refund_height": corridor["zcash_refund_height"], "maker_terminal_phase": maker_terminal,
            "taker_terminal_state": taker["state"],
            **zec_refund_kills_settled(kill_role, killed, before, taker["state"], maker_terminal)}


# ---- BTC/ZEC parity (REVIEW 21:08Z): early-lock, offline-after-lock, refund-then-maker-lock ----

# A Node's loopback forwarders (node-entrypoint.sh): the ZEC sidecars read LEZ
# through both the indexer and the sequencer one, and zebra through its own.
# indexer and sequencer are the shared LEZ network's; zebra is the lane's own.
ZEC_ROUTES = {"indexer": (8779, "indexer"), "sequencer": (3040, "sequencer"),
              "zebra": (18232, os.environ.get("LEZ_ZEBRA_HOST", "zebra"))}
# The Taker actor's phases once its own first lock is confirmed (and no further).
ZEC_FIRST_LOCK_CONFIRMED = {"taker_lock_confirmed"}
ZEC_PAST_FIRST_LOCK = {"taker_lock_confirmed", "awaiting_maker_confirmations", "both_legs_locked"}
# Phases that prove a party saw the first lock confirmed (maker_phase() falls
# back to scheduler words before an observation, so this disqualifies rather
# than allows).
ZEC_SAW_FIRST_LOCK = ZEC_PAST_FIRST_LOCK | {"claim_evidence_available", "completed"}


def zec_cut_routes(role: str, *names: str) -> None:
    for name in names:
        port, _ = ZEC_ROUTES[name]
        subprocess.run(["docker", "exec", "-u", "root", NODES[role][0], "pkill", "-f", f"TCP:[^ ]*:{port}"],
                       check=False, capture_output=True)


def zec_restore_routes(role: str, *names: str) -> None:
    """Idempotent (runs from a `finally`): clears, then starts each forwarder."""
    for name in names:
        port, host = ZEC_ROUTES[name]
        subprocess.run(["docker", "exec", "-u", "root", NODES[role][0], "pkill", "-f", f"TCP:[^ ]*:{port}"],
                       check=False, capture_output=True)
        subprocess.run(["docker", "exec", "-d", "-u", "root", NODES[role][0], "socat",
                        f"TCP-LISTEN:{port},bind=127.0.0.1,fork,reuseaddr", f"TCP:{host}:{port}"],
                       check=False, capture_output=True)


def zec_mempool() -> list:
    pool = zebra("getrawmempool")
    return pool if isinstance(pool, list) else []


def zec_poll_until(what: str, timeout: int, check) -> None:
    """Polls `check()` every 3 s without mining zebra."""
    wait = Wait(what, timeout)
    while wait.running():
        if check():
            return
        wait.note("not yet", lambda: f"not yet | zebra {zebra('getblockcount')}, mempool {len(zec_mempool())}")
        time.sleep(3)
    raise wait.failure()


def taker_lez_lock_effect(swap_id: str) -> str | None:
    """The Taker's own LEZ lock as its view records it, when it lists one."""
    for effect in taker_view(swap_id).get("effects") or []:
        if effect.get("kind") == "taker_lock" and str(effect.get("chain", "")).lower() == "lez":
            return effect.get("transaction_id")
    return None


def scenario_zec_early_lock(stamp: str) -> dict:
    """R1 for Zcash: the party that locks second must not lock on a first leg it
    has not seen confirmed. Selling LEZ the first leg is the Taker's LEZ lock and
    the second the Maker's Zcash funding: as in the BTC twin
    (scenario_early_lock_reverse), the Maker's indexer forwarder, its only
    source of LEZ finality, is cut right after the take while its sequencer
    forwarder keeps running; the Taker's lock is confirmed (its actor at
    taker_lock_confirmed) and, where the Taker's view lists the lock, read back
    included over the Maker's own sequencer route. For the Maker's attention
    span the Maker must not fund: its outpoint unspent, zebra's mempool empty,
    its phase before both legs. Selling ZEC the first leg is the Taker's Zcash
    funding: it is held unmined in zebra's mempool, below the pre-reveal depth,
    and the Maker must not lock LEZ: its phase stays before
    taker_lock_confirmed, and on the chain its LEZ account's finalized balance
    is unchanged once finality has passed everything the sequencer held at the
    end of the hold. The view is restored or the funding mined, and the swap
    completes."""
    profile = timing_profile()
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    held = maker_attention_seconds(profile)
    seen_in_block = None
    if zec_taker_sells_lez():
        log("  cutting the Maker's indexer forwarder, its only source of LEZ finality; its sequencer forwarder stays")
        zec_cut_routes("maker", "indexer")
        try:
            wait_lez_view("maker", restored=False)
            zec_wait_until_phase(swap_id, config, ZEC_PAST_FIRST_LOCK, timeout=1500, corridor=corridor,
                                 mine_pending_only=True, describe="(the Taker's LEZ lock, the Maker without finality)")
            if zec_actor_phase(config) not in ZEC_FIRST_LOCK_CONFIRMED:
                raise Failure(f"the Taker actor is at {zec_actor_phase(config)}: the Maker funded without LEZ finality")
            lez_lock = taker_lez_lock_effect(swap_id)
            if lez_lock:
                seen_in_block = lez_transaction_block("maker", lez_lock)
                if seen_in_block is None:
                    raise Failure(f"the Taker's confirmed LEZ lock {lez_lock[:12]} is not on the Maker's sequencer route")
                log(f"  the Taker's LEZ lock {lez_lock[:12]} is in block {seen_in_block} on the Maker's sequencer route")
            else:
                log("  the Taker's view lists no LEZ lock effect; its actor at taker_lock_confirmed is what says it is in")
            log(f"  the Maker cannot read LEZ finality; watching it for {held}s")
            deadline = time.time() + held
            while time.time() < deadline:
                if zec_outpoint_unspent(outpoint) is not True or zec_mempool():
                    raise Failure("the Maker funded Zcash on a first leg it could not see finalized (R1)")
                if maker_phase(swap_id) in {"awaiting_maker_confirmations", "both_legs_locked"}:
                    raise Failure(f"the Maker reached {maker_phase(swap_id)} without LEZ finality for the Taker's lock")
                time.sleep(5)
            log(f"  the Maker stayed at {maker_phase(swap_id)} for {held}s and funded nothing: outpoint "
                f"{outpoint[0][:12]}:{outpoint[1]} unspent, zebra's mempool empty")
        finally:
            zec_restore_routes("maker", "indexer")
        wait_lez_view("maker", restored=True)
        log("  the Maker can read LEZ finality again; it may now fund Zcash")
    else:
        account = lez_owner_account("maker")
        balance = lez_account_balance(account)
        log("  the Taker Node funds the Zcash HTLC; the harness mines nothing, so it stays unconfirmed")
        zec_poll_until("the Taker's Zcash funding in zebra's mempool", 900, lambda: bool(zec_mempool()))
        log(f"  the Taker's funding {zec_mempool()[0][:12]} waits in the mempool; watching the Maker for {held}s")
        deadline = time.time() + held
        while time.time() < deadline:
            phase = maker_phase(swap_id)
            if phase in ZEC_SAW_FIRST_LOCK:
                raise Failure(f"the Maker reached {phase} on an unconfirmed Zcash funding (R1)")
            if zec_actor_phase(config) in ZEC_SAW_FIRST_LOCK:
                raise Failure(f"the Taker actor reached {zec_actor_phase(config)} on an unconfirmed funding")
            time.sleep(5)
        tip = lez_chain_reading().get("tip")
        if isinstance(tip, int):
            wait_lez_final_through(tip, profile, "everything submitted during the hold")
        if lez_account_balance(account) != balance:
            raise Failure(f"the Maker's LEZ account {account[:12]} went from {balance} to "
                          f"{lez_account_balance(account)} on an unconfirmed Zcash funding (R1)")
        log(f"  the Maker stayed at {maker_phase(swap_id)} for {held}s and its LEZ account still holds {balance}; "
            "mining the funding now")
    zec_finish(swap_id, config, corridor, stamp)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "held_seconds": held, "second_leg_withheld": True, "seen_in_block": seen_in_block}


# How long the Taker's row is watched for a Refund it must not offer, and for
# the refusal of a refund asked for anyway (issue #182).
ZEC_EARLY_REFUND_WATCH_SECONDS = int(os.environ.get("LEZ_ZEC_EARLY_REFUND_WATCH_SECONDS", "45"))
# What the Node may answer for a moment instead of the refusal itself: its
# supervisor holds the actor (a drive in flight) or moved the row meanwhile.
ZEC_EARLY_REFUND_NOT_YET = {"taker_action_execution_unavailable", "progress_generation_conflict",
                            "taker_monitor_unavailable"}


# The Maker's forwarders whose loss keeps it from locking its leg while it is
# still in time to: selling LEZ the indexer, its only source of LEZ finality
# (it never sees the Taker's LEZ lock final, so it does not fund Zcash);
# selling ZEC the indexer and the sequencer (it sees the Taker's Zcash funding
# in zebra and cannot lock LEZ). Restoring both is right in either direction.
ZEC_MAKER_LEZ_ROUTES = ("indexer", "sequencer")


def zec_withhold_maker_lock(swap_id: str, config: str, corridor: dict, timeout: int) -> None:
    """Cuts the Maker's view of LEZ and waits for the Taker's own first lock
    to be confirmed with no Maker lock: the Taker actor at
    taker_lock_confirmed. The caller restores the routes
    (`zec_restore_routes("maker", *ZEC_MAKER_LEZ_ROUTES)`)."""
    sells_lez = zec_taker_sells_lez()
    routes = ZEC_MAKER_LEZ_ROUTES[:1] if sells_lez else ZEC_MAKER_LEZ_ROUTES
    log(f"  cutting the Maker's {' and '.join(routes)} forwarder{'s' if len(routes) > 1 else ''}: "
        "it cannot lock its leg, and its time to do so has not run out")
    zec_cut_routes("maker", *routes)
    wait_lez_view("maker", restored=False)
    zec_wait_until_phase(swap_id, config, ZEC_PAST_FIRST_LOCK, timeout=timeout, corridor=corridor,
                         mine_pending_only=sells_lez,
                         describe="(the Taker's first lock confirmed, the Maker's lock withheld)")
    if zec_actor_phase(config) not in ZEC_FIRST_LOCK_CONFIRMED:
        raise Failure(f"the Taker actor is at {zec_actor_phase(config)}: the Maker locked without its LEZ view")


def zec_row_before_maker_lock(swap_id: str) -> dict | None:
    """The Taker's row between its lock and the Maker's: the view once it
    reads awaiting_second_lock with no action, None while it still shows the
    supervisor's last snapshot from before the lock was confirmed. A row that
    offers an action there, or reads as a refund, fails at once (issue #182)."""
    view = taker_view(swap_id)
    if view.get("available_action") is not None or view["state"] in {"refund_available", "refund_in_progress"}:
        raise Failure(f"between the Taker's lock and the Maker's the Taker's row reads {view['state']} offering "
                      f"{view.get('available_action')}, not awaiting_second_lock with no action (#182)")
    return view if view["state"] == "awaiting_second_lock" else None


def zec_refund_refused_before_maker_lock(swap_id: str, stamp: str, config: str) -> dict:
    """With the Taker's lock confirmed, no Maker lock and the Maker still in
    time to fund, the Taker's row offers no action and a refund asked for
    anyway is refused as `taker_action_unavailable`, by its first request and
    by a replay of it; nothing is admitted and the actor stays where it was
    (issue #182: the row used to read refund_available with Refund, and the
    request was admitted and waited for its time)."""
    request_id = f"e2e-early-refund-{stamp}"
    refusals = []
    deadline = time.time() + ZEC_EARLY_REFUND_WATCH_SECONDS
    wait = Wait(f"the Taker to refuse a refund of {swap_id[:12]} before the Maker's lock",
                ZEC_EARLY_REFUND_WATCH_SECONDS + 120)
    while wait.running():
        phase = zec_actor_phase(config)
        if phase not in ZEC_FIRST_LOCK_CONFIRMED:
            raise Failure(f"the Taker actor left taker_lock_confirmed ({phase}) while the Maker's lock was withheld")
        view = zec_row_before_maker_lock(swap_id)
        if view is None:
            wait.note("snapshot", "the Taker's row has not caught up with its confirmed lock yet")
            time.sleep(3)
            continue
        reply = rpc("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": request_id,
                                                     "swap_id": swap_id,
                                                     "expected_generation": view["progress_generation"]}, timeout=300)
        if "result" in reply:
            raise Failure(f"the Taker admitted a refund while the Maker was still in time to fund (#182): "
                          f"{json.dumps(reply['result'])[:200]}")
        error = reply["error"]
        category = (error.get("data") or {}).get("category")
        if category == "taker_action_unavailable":
            refusals.append({"generation": view["progress_generation"], "code": error.get("code"), "category": category})
            if len(refusals) == 1:
                log(f"  refund refused at generation {view['progress_generation']} ({error.get('code')} {category}); "
                    f"the row reads {view['state']} with no action")
            # The first refusal and one replay of the same request, then the
            # row watched to the end of the window.
            if len(refusals) >= 2 and time.time() >= deadline:
                break
        elif category not in ZEC_EARLY_REFUND_NOT_YET:
            raise Failure(f"the early refund was not refused as taker_action_unavailable: {json.dumps(error)[:300]}")
        wait.note(category, f"refund answered {category}; taker {view['state']}")
        time.sleep(5)
    else:
        raise wait.failure()
    after = taker_view(swap_id)
    if after.get("available_action") is not None or after["state"] != "awaiting_second_lock":
        raise Failure(f"after the refused refund the Taker's row reads {after['state']} offering "
                      f"{after.get('available_action')}, not awaiting_second_lock with no action (#182)")
    log(f"  the refund was refused {len(refusals)} times over {ZEC_EARLY_REFUND_WATCH_SECONDS}s and admitted never; "
        f"the row still reads {after['state']} with no action")
    return {"refusals": len(refusals), "first_refusal": refusals[0], "state": after["state"],
            "generation": after["progress_generation"]}


def scenario_zec_early_refund(stamp: str) -> dict:
    """Issue #182: a refund asked for between the Taker's lock and the Maker's,
    with the Maker still in time to fund, is refused and has no effect, and
    the swap then completes. The Maker's lock is withheld as in zec-early-lock,
    by cutting the Maker's view of LEZ: selling LEZ its indexer forwarder (it
    cannot see the Taker's LEZ lock final, so it does not fund Zcash), selling
    ZEC its indexer and sequencer forwarders (it sees the Taker's Zcash
    funding in zebra and cannot lock LEZ). The Taker's lock is confirmed (its
    actor at taker_lock_confirmed); its row must read awaiting_second_lock
    with no action, and taker_swap_refund_v1 must answer
    taker_action_unavailable. The Maker's view is restored, the Maker locks,
    the Taker claims and both Nodes end completed."""
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    try:
        zec_withhold_maker_lock(swap_id, config, corridor, timeout=1500)
        refusal = zec_refund_refused_before_maker_lock(swap_id, stamp, config)
    finally:
        zec_restore_routes("maker", *ZEC_MAKER_LEZ_ROUTES)
    wait_lez_view("maker", restored=True)
    log("  the Maker can read LEZ again; it locks its leg and the swap goes on")
    zec_finish(swap_id, config, corridor, stamp)
    final = taker_view(swap_id)
    if final["state"] != "completed":
        raise Failure(f"after the refused refund the swap ended {final['state']}, not completed")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "early_refund": refusal, "taker_terminal_state": final["state"]}


def scenario_zec_offline_after_lock(stamp: str, at: str = "first lock") -> dict:
    """R2 for Zcash: once the first lock is confirmed the swap proceeds on chain
    state alone. Logos Chat and Delivery are cut at `at` as in the BTC twin
    (cut_delivery_and_chat, proven from both sides) and stay cut until the swap
    is complete, at the first lock, both legs locked or the Taker's claim sent;
    at the later two the counterparty is killed under the cut (see the BTC twin)."""
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    if at == "first lock":
        zec_wait_until_phase(swap_id, config, ZEC_PAST_FIRST_LOCK, timeout=1500, corridor=corridor,
                             mine_pending_only=False, describe="(the first lock confirmed)")
    else:
        view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                              describe=zec_flow())
    if at == "claim sent":
        call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                              "swap_id": swap_id, "expected_generation": view["progress_generation"]},
             timeout=300)
    log(f"  cutting Logos Chat and Delivery at '{at}'")
    watch = None
    killed = None
    try:
        watch = cut_delivery_and_chat()
        if at != "first lock":
            killed = kill_under_cut(OFFLINE_COUNTERPARTY[at])
        if at == "claim sent":
            zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
            wait_completed(swap_id, timeout=600)
        else:
            zec_finish(swap_id, config, corridor, stamp)
        held = assert_cut_held(watch)
        log("  the swap completed with both off-chain dependencies cut")
    finally:
        if watch is not None:
            watch.stop()
        restore_delivery_and_chat()
    assert_restored()
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"], "at": at,
            "cut": held, "killed": killed}


def scenario_zec_outage_before_take(stamp: str) -> dict:
    """R8 for Zcash: the corridor's offer taken under the outage of
    take_after_outage, refused and left untaken, then taken with the same
    request once Chat and Delivery are back; the swap completes."""
    corridor = zec_provision()
    swap_id, outage = take_after_outage(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    zec_finish(swap_id, config, corridor, stamp)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "outage": outage}


def scenario_zec_refund_then_maker_lock(stamp: str) -> dict:
    """A refund admitted while the second lock is unobserved, then the second
    lock appears; the Nodes finish the recovery (the Maker's refund is queued as
    the operator's action, as in every ZEC Maker refund). Selling LEZ: the
    Maker's Zcash funding is held unmined in zebra's mempool through the LEZ
    refund time, the Taker's refund is admitted, then the funding is mined; the
    Taker refunds LEZ and the Maker its Zcash at the height. Selling ZEC: the
    Taker's LEZ view is cut before the Maker locks LEZ; at the refund time the
    refund is asked for blind and must be admitted (admit_refund_unobserved: the
    Taker's view holds no maker lock and is before the second lock when it asks
    and right after; a Node that will not admit it without LEZ fails the
    scenario, where it used to pass with blind_admission false; every recorded
    run admitted it), the view comes back, the Maker refunds LEZ and the Taker
    its Zcash; both parties' LEZ accounts end where they started, to the unit."""
    corridor = zec_provision(profile=zec_refund_profile())
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    opens = stamp_time(corridor["run_id"]) + corridor["lez_refund_delay_seconds"]
    if zec_taker_sells_lez():
        log("  the Taker Node locks LEZ; the Maker's Zcash funding will be held in zebra's mempool")
        zec_poll_until("the Taker's LEZ lock confirmed and the Maker's funding in the mempool", 1500,
                       lambda: zec_actor_phase(config) in ZEC_PAST_FIRST_LOCK and bool(zec_mempool()))
        # gettxout counts a mempool spend as spent; what matters is a block.
        if zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1) is not None:
            raise Failure("the Maker's funding is already in a block; the harness mined nothing")
        log(f"  the Maker's funding {zec_mempool()[0][:12]} is broadcast, unconfirmed; waiting for the LEZ refund time")
        wait_until(opens + 15, "for the agreement's LEZ refund time with the Maker's funding unconfirmed")
        view = zec_refund_until_terminal(swap_id, stamp, timeout=900,
                                         until=frozenset({"refund_in_progress", "refunded"}))
        log(f"  refund admitted ({view['state']}, generation {view.get('progress_generation')}), "
            "the Maker's funding still unconfirmed")
        zebra_mine(1, "the Maker's Zcash funding, now after the refund admission")
        funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
        if funding is None:
            raise Failure("the mined block did not include the Maker's funding")
        log(f"  the Maker's funding {funding[0][:12]} is in zebra block {funding[1]}; the Nodes take it from here")
        result = zec_maker_refund_tail(swap_id, stamp, config, corridor, funding)
        return {**result, "refund_admitted_before_maker_lock": True}
    log("  the Taker Node funds Zcash; the Taker's view of LEZ is cut before the Maker locks")
    lez_accounts = {role: lez_owner_account(role) for role in ("maker", "taker")}
    lez_before = {role: lez_settlement_balance(account) for role, account in lez_accounts.items()}
    zec_poll_until("the Taker's Zcash funding in zebra's mempool", 900, lambda: bool(zec_mempool()))
    zec_cut_routes("taker", "indexer", "sequencer")
    admission = None
    try:
        wait_lez_view("taker", restored=False)
        zebra_mine(2, "the Taker's funding to the pre-reveal depth")
        funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
        if funding is None:
            raise Failure("no zebra block spends the provisioned outpoint after mining the Taker's funding")
        maker = wait_maker_phase(swap_id, {"both_legs_locked", "awaiting_maker_confirmations"}, timeout=1200,
                                 describe="(the Maker locking LEZ, the Taker blind to it)")
        log(f"  the Maker locked LEZ ({maker}); the Taker actor is at {zec_actor_phase(config)}, blind to it")
        if zec_actor_phase(config) not in ZEC_FIRST_LOCK_CONFIRMED:
            raise Failure(f"the Taker actor reached {zec_actor_phase(config)} although its LEZ view was cut")
        wait_until(opens + 15, "for the agreement's LEZ refund time with the Taker blind to the Maker's lock",
                   lambda: f"taker actor {zec_actor_phase(config)} | maker {maker_phase(swap_id)}")
        if zec_actor_phase(config) not in ZEC_FIRST_LOCK_CONFIRMED:
            raise Failure(f"the Taker actor reached {zec_actor_phase(config)} although its LEZ view was cut")
        admission = admit_refund_unobserved(swap_id, stamp, required_confirmations=None)
        # Its replays carry the generation it was admitted at (zec_refund_until_terminal).
        ZEC_REFUND_REQUESTS[(swap_id, f"e2e-refund-{stamp}")] = admission["generation"]
    finally:
        zec_restore_routes("taker", "indexer", "sequencer")
    wait_lez_view("taker", restored=True)
    log("  the Taker sees LEZ again; the Maker refunds LEZ, then the Taker its Zcash")
    if maker_view(swap_id).get("schedule_state") != "terminal":
        try:
            result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-maker-refund-{stamp}")
            log(f"  Maker refund queued: {json.dumps(result)[:160]}")
        except Failure as error:
            if "conflicts with durable state" not in str(error):
                raise
    wait_maker_phase(swap_id, {"maker_leg_refunded", "refunded"}, timeout=1500,
                     describe="(the Maker refunding its LEZ escrow)")
    height = int(zebra("getblockcount"))
    if height < corridor["zcash_refund_height"]:
        zebra_mine(corridor["zcash_refund_height"] - height, "Zcash refund height")
    taker = zec_refund_until_terminal(swap_id, stamp, timeout=1800, mine_pending=True)
    refund_tx = zec_spend_of((funding[0], 0), funding[1])
    if refund_tx is None:
        raise Failure("no zebra block spends the Taker's funding output: the Taker did not refund Zcash")
    maker_terminal = wait_maker_terminal(swap_id, timeout=900, describe="(observing the Taker's Zcash refund)")
    log(f"  Taker's Zcash refund {refund_tx[0][:12]} in zebra block {refund_tx[1]}; Taker {taker['state']}, Maker {maker_terminal}")
    if maker_terminal not in {"refunded", "maker_leg_refunded", "taker_leg_refunded"}:
        raise Failure(f"the Maker ended in {maker_terminal}, not a refunded phase")
    lez_after = {role: lez_settlement_balance(account) for role, account in lez_accounts.items()}
    log(f"  LEZ accounts {lez_before} → {lez_after}")
    if lez_after != lez_before:
        raise Failure(f"the LEZ accounts did not end where they started after both refunds: {lez_before} → {lez_after}")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "blind_admission": True, "refund_admission": admission, "lez_balances_before": lez_before,
            "lez_balances_after": lez_after, "maker_terminal_phase": maker_terminal,
            "taker_terminal_state": taker["state"],
            "zcash_refund": {"transaction_id": refund_tx[0], "height": refund_tx[1]}}


# ---- TM-0030: the Maker cannot claim the Taker's LEZ with what it holds ----

# Where a Node keeps the swaps it agreed at take time (zec_reserve_v1): one
# directory per swap under the role's swaps root, named by the reservation id
# both Nodes derive from the take; its zec/ holds the role's own half (the
# actor template, the draft and, for the Taker only, claim-preimage.key).
ZEC_SWAPS_ROOT = {"maker": "/var/lib/lez/maker/btc/swaps", "taker": "/var/lib/lez/taker/btc/swaps"}
# The Maker's files: its Node's swap store and state (maker_state: the swap
# directories with the Maker's half of each agreement), its ZEC volume
# (zec_maker: the per-swap actor roots under actors/, each with the
# countersigned agreement), and its run directory.
ZEC_MAKER_SEARCH_ROOTS = ("/var/lib/lez/maker", "/var/lib/lez/zec", "/run/lez/maker")
# Files the search must have read, or the Maker's layout has moved and the
# search proves nothing: the Node's swap store, the Maker's half of this swap
# (its actor template) and the countersigned agreement of an actor root.
ZEC_MAKER_REQUIRED_FILES = ("/var/lib/lez/maker/maker.sqlite3",)
ZEC_MAKER_ACTOR_ROOT = "/var/lib/lez/zec/actors/"
ZEC_MAKER_AGREEMENT_SUFFIX = "/shared/agreement-v2.borsh"
# The Maker's LEZ key as compose mounts it (runtime/lez/maker at
# /run-lez-identity/maker): the claimant key of the swap's escrow. The probe
# reads an owner-private copy of it.
ZEC_MAKER_OWNER_KEY = "/run-lez-identity/maker/lez-signer.key"
ZEC_PROBE_SIGNER = "/tmp/zec-probe-lez-signer.key"
# The test-only probe the devnet Maker image carries beside its package
# (lez/sidecar/src/bin/lez-escrow-claim-probe.rs).
ZEC_ESCROW_CLAIM_PROBE = "/usr/local/bin/lez-escrow-claim-probe"
# zec-swap-sdk lez_derivation.rs derive_lez_swap_id_v1: the escrow's on-chain
# swap id is SHA-256 of this domain and the application swap id.
LEZ_SWAP_ID_V1_DOMAIN = b"logos.gateway.lez-swap-id.v1\0"

# Runs inside a Node container. Reads the preimage and the digest (hex, one per
# line) from stdin, so neither is on a command line; walks the roots given as
# arguments without following symbolic links and reports every regular file
# read with its size, and which files contain the preimage (raw bytes, lower-
# and upper-case hex, base64) or the digest (raw bytes, hex).
ZEC_SECRET_SEARCH = r'''
import base64, json, os, sys
preimage = bytes.fromhex(sys.stdin.readline().strip())
digest = bytes.fromhex(sys.stdin.readline().strip())
needles = {"preimage_raw": preimage, "preimage_hex": preimage.hex().encode(),
           "preimage_hex_upper": preimage.hex().upper().encode(), "preimage_base64": base64.b64encode(preimage),
           "digest_raw": digest, "digest_hex": digest.hex().encode(), "digest_hex_upper": digest.hex().upper().encode()}
overlap = max(len(n) for n in needles.values()) - 1
files, unreadable, hits = [], [], {key: [] for key in needles}
for root in sys.argv[1:]:
    if not os.path.isdir(root):
        unreadable.append([root, "not a directory"])
        continue
    for directory, subdirectories, names in os.walk(root, onerror=lambda e: unreadable.append([e.filename, e.strerror])):
        subdirectories.sort()
        for name in sorted(names):
            path = os.path.join(directory, name)
            if os.path.islink(path) or not os.path.isfile(path):
                continue
            found, tail, size = set(), b"", 0
            try:
                with open(path, "rb") as handle:
                    while chunk := handle.read(1 << 20):
                        size += len(chunk)
                        window = tail + chunk
                        found.update(key for key, needle in needles.items() if needle in window)
                        tail = window[-overlap:]
            except FileNotFoundError:
                continue  # a journal the Node removed between the walk and the read
            except OSError as error:
                unreadable.append([path, error.strerror])
                continue
            files.append([path, size])
            for key in found:
                hits[key].append(path)
print(json.dumps({"roots": sys.argv[1:], "files": files, "bytes": sum(s for _, s in files),
                  "unreadable": unreadable, "hits": hits}))
'''


def zec_secret_search(role: str, roots: tuple[str, ...], preimage: bytes, digest: bytes) -> dict:
    """ZEC_SECRET_SEARCH in the role's Node container, the secret on stdin."""
    result = subprocess.run(["docker", "exec", "-i", NODES[role][0], "python3", "-c", ZEC_SECRET_SEARCH, *roots],
                            input=f"{preimage.hex()}\n{digest.hex()}\n", capture_output=True, text=True,
                            check=False, timeout=900)
    if result.returncode != 0 or not result.stdout.strip():
        raise Failure(f"the search of the {role}'s files failed: exit {result.returncode}: {result.stderr.strip()[-300:]}")
    return json.loads(result.stdout.strip().splitlines()[-1])


def zec_swap_directory(role: str, swap_id: str) -> str:
    """The role's directory of a swap agreed at take time. The Taker's holds
    zec-taker-prepared.json, which names the swap; the Maker's has the same
    name (the reservation id both derive from the take)."""
    found = subprocess.run(node_command("taker", ["sh", "-c",
                            f"grep -l '\"{swap_id}\"' {ZEC_SWAPS_ROOT['taker']}/*/zec-taker-prepared.json"]),
                           capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    paths = found.stdout.split()
    if found.returncode != 0 or len(paths) != 1:
        raise Failure(f"the Taker holds {len(paths)} take-time directories for swap {swap_id[:12]}, not one: "
                      f"{found.stderr.strip()[-200:]}")
    reservation = paths[0].rsplit("/", 2)[-2]
    return f"{ZEC_SWAPS_ROOT[role]}/{reservation}"


def zec_taker_claim_preimage(swap_id: str) -> bytes:
    """The swap's preimage, which the Taker's Node made at take time and keeps
    in its own half of the swap (<swap directory>/zec/claim-preimage.key, the
    32 raw bytes). It stays in this process; the log carries its SHA-256 only."""
    path = f"{zec_swap_directory('taker', swap_id)}/zec/claim-preimage.key"
    reader = "import sys; sys.stdout.write(open(sys.argv[1], 'rb').read().hex())"
    result = subprocess.run(node_command("taker", ["python3", "-c", reader, path]), capture_output=True, text=True,
                            check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"the Taker's preimage file {path} is unreadable: {result.stderr.strip()[-200:]}")
    raw = bytes.fromhex(result.stdout.strip())
    if len(raw) != 32:
        raise Failure(f"the Taker's preimage file {path} holds {len(raw)} bytes, not 32")
    return raw


def zec_maker_escrow_program_id(swap_id: str) -> str:
    """The escrow program the Maker's half of the swap names (its actor
    template, written when the Maker accepted the agreement)."""
    template = f"{zec_swap_directory('maker', swap_id)}/zec/actor-config.json"
    reader = "import json, sys; print(json.load(open(sys.argv[1]))['bridge']['runtime']['escrow_program_id'])"
    result = subprocess.run(node_command("maker", ["python3", "-c", reader, template]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0 or len(result.stdout.strip()) != 64:
        raise Failure(f"the Maker's actor template {template} names no escrow program: {result.stderr.strip()[-200:]}")
    return result.stdout.strip()


def zec_escrow_claim_probe(label: str, onchain_swap_id: str, program_id: str, preimage_hex: str) -> dict:
    """One claim_native signed by the Maker's claimant key (the Maker's own LEZ
    key, an owner-private copy of the lane identity's) with `preimage_hex`,
    submitted from inside the Maker's container over its sequencer route by the
    test-only probe. Logs the probe's whole evidence and fails unless the
    escrow kept the custody: still Funded, custody balance unchanged."""
    node_run("maker", "install", "-m", "0600", ZEC_MAKER_OWNER_KEY, ZEC_PROBE_SIGNER)
    argv = [ZEC_ESCROW_CLAIM_PROBE, "--sequencer-url", "http://127.0.0.1:3040/", "--escrow-program-id", program_id,
            "--swap-id", onchain_swap_id, "--private-key-file", ZEC_PROBE_SIGNER,
            "--preimage-hex", preimage_hex, "--observe-seconds", "30"]
    log(f"  claim_native as the Maker with {label}: {' '.join(argv)}")
    try:
        result = subprocess.run(node_command("maker", argv), capture_output=True, text=True, check=False,
                                stdin=subprocess.DEVNULL, timeout=300)
    finally:
        subprocess.run(node_command("maker", ["rm", "-f", ZEC_PROBE_SIGNER]), check=False, capture_output=True)
    for line in result.stderr.strip().splitlines():
        log(f"    probe stderr: {line}")
    if not result.stdout.strip():
        raise Failure(f"the escrow claim probe ({label}) gave no evidence: exit {result.returncode}")
    evidence = json.loads(result.stdout.strip().splitlines()[-1])
    for line in json.dumps(evidence, indent=2, sort_keys=True).splitlines():
        log(f"    {line}")
    before, after, submission = evidence["before"], evidence["after"], evidence["submission"]
    log(f"  {label}: sequencer {submission['decision']}"
        f"{' (' + str(submission['error_code']) + ': ' + str(submission['error_message']) + ')' if submission['error_code'] is not None else ''}, "
        f"{probe_inclusion(evidence)} "
        f"after {evidence['observed_seconds']} s; escrow {before['status']} → {after['status']}, custody "
        f"{before['custody_balance']} → {after['custody_balance']}, the Maker's (the probe's signer's) LEZ "
        f"{before['signer_balance']} → {after['signer_balance']}")
    if result.returncode == 3 or not evidence["escrow_kept_custody"]:
        raise Failure(f"the escrow paid the Maker's claim with {label}: the Maker took the Taker's LEZ without "
                      "funding Zcash (TM-0030)")
    if result.returncode != 0:
        raise Failure(f"the escrow claim probe ({label}) failed: exit {result.returncode}")
    require_probe_outcome(evidence, moved=False, what=f"the Maker's claim with {label}")
    if not evidence["submitted_before_refund_at"]:
        raise Failure(f"the claim with {label} went in at or after the escrow's refund time: its refusal "
                      "would be the window's, not the preimage's")
    if after["status"] != "Funded" or evidence["presented_preimage_matches_digest"]:
        raise Failure(f"the claim with {label} did not test what it should: escrow {after['status']}, "
                      f"preimage matches the digest: {evidence['presented_preimage_matches_digest']}")
    return evidence


# zec-slow-funding: the Maker's Zcash funding held unmined in zebra's mempool.
ZEC_SLOW_FUNDING_HOLD_SECONDS = int(os.environ.get("LEZ_ZEC_SLOW_FUNDING_HOLD_SECONDS", "75"))
# The second-lock lookup once covered predecessor revisions 1 to 16 only, so
# the hold must carry the Maker's journal well past revision 17.
ZEC_SLOW_FUNDING_MIN_REVISION = 24
# The journal grows with the Maker's drives, whose pace depends on the host
# (24 revisions in 75 s on one host, 21 on another): past the hold the funding
# stays unmined until the journal is past the minimum, at most this long in
# all. Nothing is mined meanwhile, so the Zcash refund height does not come
# nearer; the LEZ refund time is minutes further.
ZEC_SLOW_FUNDING_MAX_HOLD_SECONDS = 240


def zec_mempool_spend_of(outpoint: tuple[str, int]) -> str | None:
    """The transaction in zebra's mempool that spends `outpoint`, if any."""
    for txid in zebra("getrawmempool") or []:
        raw = zebra("getrawtransaction", [txid, 1])
        if any(vin.get("txid") == outpoint[0] and int(vin.get("vout", -1)) == outpoint[1]
               for vin in raw.get("vin") or []):
            return txid
    return None


def zec_maker_active_revision(swap_id: str) -> int | None:
    """The active revision of the Maker's ZEC recovery journal for `swap_id`
    (zec_sdk_agreements in the Maker actor's store,
    /var/lib/lez/zec/actors/<actor>/maker/state/actor.sqlite3, read only; the
    Node's own maker.sqlite3 keeps the agreement at revision 0); None before
    the Maker has accepted the agreement."""
    reader = ("import glob,sqlite3,sys\n"
              "ids=sorted({sys.argv[1], sys.argv[1].removeprefix('zec-'), 'zec-'+sys.argv[1].removeprefix('zec-')})\n"
              "rows=[]\n"
              "for p in ['/var/lib/lez/maker/maker.sqlite3']+glob.glob('/var/lib/lez/zec/actors/*/maker/state/actor.sqlite3'):\n"
              "    c=sqlite3.connect('file:'+p+'?mode=ro',uri=True)\n"
              "    if c.execute(\"SELECT count(*) FROM sqlite_master WHERE name='zec_sdk_agreements'\").fetchone()[0]:\n"
              "        rows+=[r[0] for r in c.execute(\"SELECT active_revision FROM zec_sdk_agreements WHERE local_role='maker'\""
              "\" AND swap_id IN (%s)\" % ','.join('?'*len(ids)), ids)]\n"
              "print(max(rows) if rows else '')\n")
    read = subprocess.run(["docker", "exec", NODES["maker"][0], "python3", "-c", reader, swap_id],
                          capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if read.returncode != 0:
        raise Failure(f"cannot read the Maker's ZEC journal: {read.stderr.strip()[-200:]}")
    value = read.stdout.strip()
    return int(value) if value else None


def scenario_zec_slow_funding(stamp: str) -> dict:
    """Selling LEZ, the Maker's Zcash funding confirms slowly: it is held in
    zebra's mempool, nothing mined, for ZEC_SLOW_FUNDING_HOLD_SECONDS and on
    until the Maker's journal is past ZEC_SLOW_FUNDING_MIN_REVISION (at most
    ZEC_SLOW_FUNDING_MAX_HOLD_SECONDS in all), while the Maker drives at its
    requeue and re-observes the Taker's LEZ lock one block deeper on each
    drive, committing a revision each time. The hold must carry the Maker's
    journal past ZEC_SLOW_FUNDING_MIN_REVISION. Then the
    funding is mined, and the Maker's LEZ claim must still find its second
    lock: the Taker claims the Zcash, the Maker claims the LEZ with the
    revealed preimage, and both Nodes complete."""
    if not zec_taker_sells_lez():
        raise Failure("zec-slow-funding is a selling-LEZ scenario: the Maker funds Zcash second")
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    # Nothing is mined until the Maker's funding, the spend of the provisioned
    # outpoint, waits in the mempool (a mempool may also hold an earlier
    # swap's transaction, which a reset leaves there).
    wait = Wait(f"the Maker's Zcash funding of {swap_id[:12]} in zebra's mempool (nothing mined)", zec_timeout(900))
    funding_txid = None
    while wait.running():
        funding_txid = zec_mempool_spend_of(outpoint)
        if funding_txid:
            break
        view = taker_view(swap_id)
        if view["state"] in TERMINAL:
            raise Failure(f"{swap_id[:12]} ended {view['state']} before the Maker funded")
        wait.note(view["state"], lambda: f"taker {view['state']} | maker {maker_phase(swap_id)} | "
                                         f"Maker journal revision {zec_maker_active_revision(swap_id)}")
        time.sleep(2)
    else:
        raise wait.failure()
    start_revision = zec_maker_active_revision(swap_id)
    log(f"  the Maker's Zcash funding {funding_txid[:12]} waits in the mempool at zebra {zebra('getblockcount')}; "
        f"Maker journal revision {start_revision}; holding it unmined for {ZEC_SLOW_FUNDING_HOLD_SECONDS} s")
    held = time.time()
    samples = []
    while time.time() - held < ZEC_SLOW_FUNDING_HOLD_SECONDS or (
            time.time() - held < ZEC_SLOW_FUNDING_MAX_HOLD_SECONDS
            and (samples[-1] if samples else start_revision or 0) < ZEC_SLOW_FUNDING_MIN_REVISION):
        time.sleep(10)
        if funding_txid not in (zebra("getrawmempool") or []):
            raise Failure(f"the funding {funding_txid[:12]} left the mempool during the hold although nothing was mined")
        samples.append(zec_maker_active_revision(swap_id))
        log(f"  [{time.time() - held:.0f} s held] Maker journal revision {samples[-1]}, taker "
            f"{taker_view(swap_id)['state']}, maker {maker_phase(swap_id)}")
    held_for = round(time.time() - held)
    revision = zec_maker_active_revision(swap_id)
    if revision is None or revision < ZEC_SLOW_FUNDING_MIN_REVISION:
        raise Failure(f"after {held_for} s with the funding unmined the Maker's journal is at "
                      f"revision {revision}, not past {ZEC_SLOW_FUNDING_MIN_REVISION - 1}: the hold did not reproduce "
                      "the slow funding")
    log(f"  the {held_for} s hold carried the Maker's journal from revision {start_revision} to {revision}; mining the funding")
    zebra_mine(1, f"the Maker's funding {funding_txid[:12]}, after the hold")
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=1200, corridor=corridor,
                          describe="(the funding mined after the hold)")
    funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
    if funding is None or funding[0] != funding_txid:
        raise Failure(f"claim_available, but the block spending the provisioned outpoint is {funding}, "
                      f"not the held funding {funding_txid[:12]}")
    result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                   "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                  timeout=300)
    log(f"  Taker claimed {zec_taker_claims()} (replay={result.get('was_replay')})")
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
    wait_completed(swap_id, timeout=600)
    maker_claims = zec_maker_claim_operations(swap_id, since)
    if "lez_followup_claim" not in maker_claims:
        raise Failure(f"both Nodes completed, but the Maker's actor logged {maker_claims or 'no claim'}, "
                      "not its LEZ follow-up claim")
    final_revision = zec_maker_active_revision(swap_id)
    log(f"  the Maker claimed the LEZ after its journal passed revision {revision} "
        f"(now {final_revision}): {maker_claims}; both Nodes completed")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "offer_id": corridor["offer_id"], "hold_seconds": held_for,
            "maker_revision_before_hold": start_revision, "maker_revision_at_mining": revision,
            "maker_revision_samples": samples, "maker_revision_final": final_revision,
            "zcash_funding": {"transaction_id": funding[0], "height": funding[1]},
            "maker_claim_operations": maker_claims}


def scenario_zec_maker_early_claim(stamp: str) -> dict:
    """TM-0030, ADR 0216, on the devnet: selling LEZ, the Maker must not be able
    to claim the Taker's locked LEZ without funding Zcash, as release 0.3.2's
    Maker (which held the preimage) could. Under the refund journeys' profile
    (-v8): the Taker's LEZ lock is taken to finality with the Maker's zebra
    route cut, as in zec-taker-refund, so the Maker observes the lock and
    cannot fund Zcash. The swap is agreed at take time (zec_reserve_v1): the
    Taker's Node made the preimage and sent its digest. With the Maker's Node
    up, its files (swap store, its half of the swap, ZEC actor roots with the
    countersigned agreement, sidecar state) are searched for the preimage read
    from the Taker's own swap directory: no file holds it, the agreement holds
    its digest; the same search over the Taker's swap directory finds it, so
    the search can find it. Then two claim_native
    transactions signed by the Maker's claimant key go to the escrow from the
    Maker's container, one with a zero preimage and one with the digest as the
    preimage: the escrow stays Funded with its custody, and neither pays the
    Maker. The Maker is stopped (it never funds Zcash), the Taker refunds its
    LEZ at the LEZ refund time, the Maker reconciles, and both Nodes end
    refunded; both parties' LEZ accounts end where they started."""
    if not zec_taker_sells_lez():
        raise Failure("zec-maker-early-claim is the selling-LEZ scenario (--direction TakerSellsLez): selling ZEC "
                      "the Taker is the LEZ claimant and the Maker holds no LEZ claim to attempt")
    corridor = zec_provision(profile=zec_refund_profile())
    if corridor["profile"] != "deterministic-local-devnet-v8":
        raise Failure(f"the swap would be agreed under {corridor['profile']}, not deterministic-local-devnet-v8")
    lez_accounts = {role: lez_owner_account(role) for role in ("maker", "taker")}
    lez_before = {role: lez_settlement_balance(account) for role, account in lez_accounts.items()}
    log(f"  LEZ accounts before the take: {lez_before}")
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
    opens = stamp_time(corridor["run_id"]) + corridor["lez_refund_delay_seconds"]

    # (i) the Taker's LEZ lock, final; (ii) the Maker without zebra.
    log("  cutting the Maker Node's zebra route: it will observe the Taker's lock but cannot fund Zcash")
    zec_cut_maker_zebra_route()
    try:
        zec_wait_until_phase(swap_id, config, ZEC_PAST_FIRST_LOCK, timeout=1500, corridor=corridor,
                             mine_pending_only=True, describe="(Taker LEZ lock confirmed, Maker without zebra)")
        maker = wait_maker_phase(swap_id, ZEC_PAST_FIRST_LOCK, timeout=900,
                                 describe="(Maker observing the Taker's LEZ lock without zebra)")
        lock = taker_lez_lock_effect(swap_id)
        if lock:
            block = lez_transaction_block("maker", lock)
            if block is None:
                raise Failure(f"the Taker's confirmed LEZ lock {lock[:12]} is not on the Maker's sequencer route")
            wait_lez_final_through(block, timing_profile(), "the Taker's LEZ lock")
            log(f"  the Taker's LEZ lock {lock} is in block {block}, final")
        else:
            log("  the Taker's view lists no LEZ lock effect; its actor past taker_lock_confirmed and the Maker at "
                f"{maker} (the Maker reads the lock from LEZ finality) are what say it is final")
        if zec_actor_phase(config) not in ZEC_FIRST_LOCK_CONFIRMED:
            raise Failure(f"the Taker actor is at {zec_actor_phase(config)}: the Maker funded Zcash with its route cut")
        if zec_outpoint_unspent(outpoint) is not True or zec_mempool():
            raise Failure("the Maker's Zcash funding went out although its zebra route was cut")
        log(f"  the Maker is at {maker} and has not funded Zcash: outpoint {outpoint[0][:12]}:{outpoint[1]} unspent, "
            "zebra's mempool empty")

        # (iii) what the Maker holds.
        preimage = zec_taker_claim_preimage(swap_id)
        digest = hashlib.sha256(preimage).digest()
        taker_swap, maker_swap = (zec_swap_directory(role, swap_id) for role in ("taker", "maker"))
        log(f"  the swap's preimage is read from the Taker's own half ({taker_swap}/zec/claim-preimage.key, "
            f"32 bytes, kept in the harness and never logged); its SHA-256 is {digest.hex()}")
        log("  searching the Maker's files for the preimage (raw, hex, HEX, base64) and the digest (raw, hex, HEX)")
        found = zec_secret_search("maker", ZEC_MAKER_SEARCH_ROOTS, preimage, digest)
        for path, size in found["files"]:
            log(f"    searched {path} ({size} bytes)")
        for path, why in found["unreadable"]:
            log(f"    could not read {path}: {why}")
        log(f"  searched {len(found['files'])} files, {found['bytes']} bytes, under {', '.join(found['roots'])}")
        for key, paths in sorted(found["hits"].items()):
            log(f"    {key}: {len(paths)} file(s){': ' + ', '.join(paths) if paths else ''}")
        searched = {path for path, _ in found["files"]}
        missing = [path for path in (*ZEC_MAKER_REQUIRED_FILES, f"{maker_swap}/zec/actor-config.json")
                   if path not in searched]
        if not any(path.startswith(ZEC_MAKER_ACTOR_ROOT) and path.endswith(ZEC_MAKER_AGREEMENT_SUFFIX)
                   for path in searched):
            missing.append(f"{ZEC_MAKER_ACTOR_ROOT}*{ZEC_MAKER_AGREEMENT_SUFFIX}")
        if missing:
            raise Failure(f"the search did not read the Maker's swap store, its half of the swap and an actor "
                          f"root's agreement (missing {missing}): the Maker's layout has moved")
        if f"{maker_swap}/zec/claim-preimage.key" in searched:
            raise Failure(f"the Maker's half of the swap holds a claim-preimage.key ({maker_swap}/zec): "
                          "only the Taker's does (TM-0030)")
        if found["unreadable"]:
            raise Failure(f"the search could not read {len(found['unreadable'])} of the Maker's paths")
        leaked = sorted({path for key, paths in found["hits"].items() if key.startswith("preimage") for path in paths})
        if leaked:
            raise Failure(f"the Maker's files hold the swap's preimage: {leaked} (TM-0030)")
        digest_files = sorted({path for key, paths in found["hits"].items() if key.startswith("digest") for path in paths})
        if not digest_files:
            raise Failure("no Maker file holds the digest either: the search did not see the agreement it read")
        log(f"  the Maker's files hold the digest ({len(digest_files)} file(s)) and never the preimage")
        control = zec_secret_search("taker", (taker_swap,), preimage, digest)
        control_hits = sorted({path for key, paths in control["hits"].items() if key.startswith("preimage") for path in paths})
        log(f"  control: the same search over the Taker's {taker_swap} ({len(control['files'])} files, "
            f"{control['bytes']} bytes) finds the preimage in {control_hits}")
        if not control_hits:
            raise Failure("the search does not find the preimage in the Taker's half either: it proves nothing")

        # (iv) a claim with what the Maker holds.
        onchain_swap_id = hashlib.sha256(LEZ_SWAP_ID_V1_DOMAIN + swap_id.encode()).hexdigest()
        program_id = zec_maker_escrow_program_id(swap_id)
        log(f"  the escrow of swap {swap_id}: on-chain swap id {onchain_swap_id} (derive_lez_swap_id_v1), "
            f"program {program_id}")
        probes = {}
        for label, value in (("a zero preimage", bytes(32)), ("the digest as the preimage", digest)):
            probes[label] = zec_escrow_claim_probe(label, onchain_swap_id, program_id, value.hex())
            if probes[label]["stored_secret_digest"] != digest.hex():
                raise Failure(f"the escrow's digest {probes[label]['stored_secret_digest']} is not the SHA-256 of "
                              "the Taker's preimage: the search looked for another secret")
        log("  compared: SHA-256 of the Taker's preimage = the digest the escrow stores = the digest found in the "
            "Maker's files; the escrow refused both claims and holds the Taker's LEZ")

        # (v) the Taker's refund, as in zec-taker-refund.
        log("  stopping the Maker Node so it never funds Zcash")
        node_stop("maker")
        wait_until(opens + 15, "for the agreement's LEZ refund time (the profile's delay after provisioning)")
        taker = zec_refund_until_terminal(swap_id, stamp, timeout=1800)
        log(f"  Taker refunded its LEZ escrow; Taker ended {taker['state']}")
    finally:
        node_start("maker")
        wait_healthy("maker")
    if maker_view(swap_id).get("schedule_state") != "terminal":
        result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-early-claim-{stamp}")
        log(f"  Maker refund queued: {json.dumps(result)[:160]}")
    phase = wait_maker_terminal(swap_id, timeout=1200, describe="(reconciling the refunded LEZ leg)")
    if zec_outpoint_unspent(outpoint) is not True:
        raise Failure("the provisioned coinbase outpoint was spent: the Maker funded Zcash after all")
    log(f"  zebra: the provisioned coinbase outpoint {outpoint[0][:12]}:{outpoint[1]} is still unspent; Maker ended {phase}")
    if phase not in {"refunded", "taker_leg_refunded"}:
        raise Failure(f"the Maker ended in {phase}, not a refunded phase")
    lez_after = {role: lez_settlement_balance(account) for role, account in lez_accounts.items()}
    log(f"  LEZ accounts {lez_before} → {lez_after}")
    if lez_after != lez_before:
        raise Failure(f"the LEZ accounts did not end where they started: {lez_before} → {lez_after}")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "onchain_swap_id": onchain_swap_id, "escrow_program_id": program_id, "secret_digest": digest.hex(),
            "maker_search": {"roots": found["roots"], "files": len(found["files"]), "bytes": found["bytes"],
                             "preimage_files": [], "digest_files": digest_files},
            "taker_control_preimage_files": control_hits,
            "claim_probes": {label: {key: evidence[key] for key in
                                     ("transaction_id", "submission", "inclusion", "before",
                                      "after", "escrow_kept_custody", "submitted_before_refund_at")}
                             for label, evidence in probes.items()},
            "taker_terminal_state": taker["state"], "maker_terminal_phase": phase,
            "zcash_funding_outpoint_unspent": True, "lez_balances_before": lez_before, "lez_balances_after": lez_after}


ZEC_STEPS = ("maker-down-after-first-lock", "refund-point", "lez-refund-time", "maker-up-reconcile", "maker-completes",
             "maker-lez-refund",
             "claim-window-closed", "maker-zcash-refund", "taker-claim-broadcast", "maker-read-reveal",
             "maker-lock-withheld", "maker-lock-released")


def zec_step_tool(swap_id: str, step: str, timeout: int) -> bool:
    """`node-e2e.py --pair Zcash zec-step --swap-id … --step …`: the host side of
    the ZEC desk journeys that BTC's desks get from the chain or a stopped Node
    (REVIEW 21:08Z parity), on the corridor the Nodes run with:

    - maker-down-after-first-lock: the Maker observes the Taker's first lock
      (its second-leg route cut: zebra selling LEZ, the sequencer selling ZEC),
      then is stopped, so it never locks its own leg (zec-taker-refund);
    - refund-point: the Taker's refund is due: the LEZ refund time selling LEZ,
      the Zcash refund height (mined) selling ZEC;
    - lez-refund-time: the agreement's LEZ refund time has passed, in either
      direction (the swap's LEZ anchor plus its profile's delay; maker-refund);
    - maker-up-reconcile: the Maker is started again, its refund queued (the
      operator action the Maker desk has no button for), and it ends terminal;
    - maker-completes: zebra is mined for whatever waits in the mempool until
      the Maker reports the swap completed, without the Taker Node (survivor);
    - maker-lez-refund: selling ZEC with the claim never pressed: at the LEZ
      refund time the Maker's refund is queued, its LEZ comes back, zebra is
      mined to the Zcash refund height (maker-refund);
    - claim-window-closed: waits until the revealing claim window has closed
      (the agreement's LEZ refund time minus the profile's margin) and
      the Taker Node's row no longer offers the claim (FINDINGS 26);
    - maker-zcash-refund: selling LEZ with the claim never pressed: once the
      claim window has closed zebra is mined to the Zcash refund height, the
      Maker's refund is queued and its Zcash refund lands first (maker-refund);
    - taker-claim-broadcast: selling LEZ, the Taker's revealing Zcash claim is
      in zebra's mempool, unmined (restart-taker, survivor);
    - maker-read-reveal: selling LEZ, the Taker's Zcash claim is mined and the
      Maker has read the preimage from it (claim_evidence_available) before
      its LEZ claim is final (restart-maker);
    - maker-lock-withheld: the Maker's view of LEZ is cut so it cannot lock
      its leg while it is still in time to; the Taker's own lock is confirmed
      and its Node's row reads awaiting_second_lock with no action
      (zec-early-refund, issue #182);
    - maker-lock-released: the Maker's view of LEZ is restored (also run when
      the journey ends early)."""
    os.environ["LEZ_ZEC_REUSE_CORRIDOR"] = "1"
    # The corridor read asks the Zcash funder's container for its outpoint:
    # selling LEZ that is the Maker, which these steps may find stopped.
    if step == "maker-up-reconcile":
        node_start("maker")
        wait_healthy("maker")
    if step == "maker-lock-released":
        # No corridor read: this also runs from the journey's exit trap.
        zec_restore_routes("maker", *ZEC_MAKER_LEZ_ROUTES)
        try:
            wait_lez_view("maker", restored=True)
        except Failure as failure:
            log(f"FAILED: {failure}")
            return False
        log("  the Maker can read LEZ again; it may now lock its leg")
        return True
    if step == "lez-refund-time" or (step == "refund-point" and zec_taker_sells_lez()):
        try:
            taken = zec_dynamic_corridor(swap_id, "")
        except Failure as failure:
            log(f"FAILED: {failure}")
            return False
        opens = stamp_time(taken["run_id"]) + taken["lez_refund_delay_seconds"]
        wait_until(opens + 15, "for the agreement's LEZ refund time (the profile's delay after its LEZ anchor)")
        log("  the agreement's LEZ refund time has passed" if step == "lez-refund-time" else "  the Taker's refund is due")
        return True
    corridor = zec_provision(swap_id=swap_id)
    stamp = corridor["run_id"].rsplit("-", 1)[1]
    opens = stamp_time(stamp) + corridor["lez_refund_delay_seconds"]
    try:
        if step == "maker-down-after-first-lock":
            config = zec_taker_actor_config(corridor["receipt_output"])
            sells_lez = zec_taker_sells_lez()
            log("  cutting the Maker Node's " + ("zebra" if sells_lez else "sequencer")
                + " route: it observes the Taker's first lock but cannot lock its own leg")
            if sells_lez:
                zec_cut_maker_zebra_route()
            else:
                zec_cut_maker_lez_submit_route()
            zec_wait_until_phase(swap_id, config, ZEC_PAST_FIRST_LOCK, timeout=timeout, corridor=corridor,
                                 mine_pending_only=sells_lez, describe="(the Taker's first lock confirmed)")
            wait_maker_phase(swap_id, ZEC_PAST_FIRST_LOCK, timeout=900,
                             describe="(the Maker observing the Taker's first lock)")
            if zec_actor_phase(config) not in ZEC_FIRST_LOCK_CONFIRMED:
                raise Failure(f"the Maker locked its leg although its route was cut (Taker at {zec_actor_phase(config)})")
            log("  the Maker observed the Taker's first lock; stopping the Maker Node")
            node_stop("maker")
        elif step == "maker-lock-withheld":
            config = zec_taker_actor_config(corridor["receipt_output"])
            zec_withhold_maker_lock(swap_id, config, corridor, timeout=timeout)
            wait = Wait(f"the Taker's row of {swap_id[:12]} to read awaiting_second_lock", 120)
            while wait.running():
                view = zec_row_before_maker_lock(swap_id)
                if view is not None:
                    break
                wait.note("snapshot", "the Taker's row has not caught up with its confirmed lock yet")
                time.sleep(3)
            else:
                raise wait.failure()
            log(f"  the Taker's lock is confirmed, the Maker's withheld; the Taker's row reads {view['state']} with no action")
        elif step == "refund-point":
            if zec_taker_sells_lez():
                wait_until(opens + 15, "for the agreement's LEZ refund time (the profile's delay after provisioning)")
            else:
                height = int(zebra("getblockcount"))
                if height < corridor["zcash_refund_height"]:
                    zebra_mine(corridor["zcash_refund_height"] - height, "the agreement's Zcash refund height")
            log("  the Taker's refund is due")
        elif step == "maker-up-reconcile":
            if maker_view(swap_id).get("schedule_state") != "terminal":
                result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-desk-refund-{stamp}")
                log(f"  Maker refund queued: {json.dumps(result)[:160]}")
            phase = wait_maker_terminal(swap_id, timeout=timeout, describe="(reconciling the refunded leg)")
            log(f"  the Maker ended {phase}")
        elif step == "maker-completes":
            wait = Wait(f"the Maker to complete {swap_id[:12]} on its own", timeout)
            while wait.running():
                pool = zec_mempool()
                if pool:
                    zebra_mine(1, f"mempool had {[t[:12] for t in pool]}")
                phase = maker_phase(swap_id)
                wait.note(phase, lambda: f"maker {phase} | zebra {zebra('getblockcount')}")
                if phase == "completed" and maker_view(swap_id).get("schedule_state") == "terminal":
                    break
                time.sleep(3)
            else:
                raise wait.failure()
        elif step == "claim-window-closed":
            closes = opens - corridor["required_margin_seconds"]
            wait_until(closes + 15, "for the revealing claim window to close (LEZ refund time minus the profile's margin)")
            wait = Wait("the Taker row to stop offering the claim once the window closed", timeout)
            while wait.running():
                view = taker_view(swap_id)
                wait.note((view["state"], view.get("available_action")),
                          f"taker {view['state']} offering {view.get('available_action')}")
                if view.get("available_action") != "claim":
                    log(f"  the window closed; the Taker row reads {view['state']} with {view.get('available_action')}")
                    if view["state"] != "refund_available" or view.get("available_action") != "refund":
                        raise Failure(f"after the window the row reads {view['state']}/{view.get('available_action')}, not refund_available/refund")
                    break
                time.sleep(3)
            else:
                raise Failure(f"the Taker row still offers the claim after the claim window closed (FINDINGS 26): "
                              f"{wait.failure()}")
        elif step == "maker-zcash-refund":
            if not zec_taker_sells_lez():
                raise Failure("maker-zcash-refund is the selling-LEZ step (--direction TakerSellsLez)")
            outpoint = (corridor["funding_outpoints"][0]["transaction_id"], int(corridor["funding_outpoints"][0]["output_index"]))
            funding = zec_spend_of(outpoint, corridor["zebra_tip_at_provisioning"] + 1)
            if funding is None:
                raise Failure("no zebra block spends the provisioned outpoint (the Maker never funded)")
            zec_maker_zcash_refund_first(swap_id, stamp, corridor, funding, timeout=timeout)
        elif step == "taker-claim-broadcast":
            if not zec_taker_sells_lez():
                raise Failure("taker-claim-broadcast is the selling-LEZ step (--direction TakerSellsLez)")
            zec_poll_until("the Taker's Zcash claim in zebra's mempool", timeout, lambda: bool(zec_mempool()))
            log(f"  the Taker's Zcash claim {zec_mempool()[0][:12]} is broadcast, unmined")
        elif step == "maker-read-reveal":
            if not zec_taker_sells_lez():
                raise Failure("maker-read-reveal is the selling-LEZ step (--direction TakerSellsLez)")
            wait = Wait("the Maker reading the preimage from the Taker's Zcash claim", timeout)
            while wait.running():
                zec_mine_pending()
                phase = maker_phase(swap_id)
                wait.note(phase, lambda: f"maker {phase} | zebra {zebra('getblockcount')}")
                if phase == "claim_evidence_available":
                    log("  the Maker read the preimage; its LEZ claim is not final yet")
                    break
                if phase == "completed":
                    raise Failure("the Maker's LEZ claim was final before the restart point could be held")
                time.sleep(3)
            else:
                raise wait.failure()
        elif step == "maker-lez-refund":
            wait_until(opens + 15, "for the agreement's LEZ refund time (the profile's delay after provisioning)")
            if maker_view(swap_id).get("schedule_state") != "terminal":
                try:
                    result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-desk-refund-{stamp}")
                    log(f"  Maker refund queued: {json.dumps(result)[:160]}")
                except Failure as error:
                    if "conflicts with durable state" not in str(error):
                        raise
            phase = wait_maker_phase(swap_id, {"maker_leg_refunded", "refunded"}, timeout=timeout,
                                     describe="(the Maker refunding its LEZ escrow)")
            log(f"  the Maker's LEZ leg is back ({phase}); mining zebra to the Zcash refund height")
            height = int(zebra("getblockcount"))
            if height < corridor["zcash_refund_height"]:
                zebra_mine(corridor["zcash_refund_height"] - height, "Zcash refund height")
        else:
            raise Failure(f"unknown zec-step {step}")
    except Failure as failure:
        log(f"FAILED: {failure}")
        return False
    return True


def zec_maker_refund_tail(swap_id: str, stamp: str, config: str, corridor: dict, funding: tuple[str, int],
                          taker_observes: bool = True) -> dict:
    """From the Taker's admitted LEZ refund to both Nodes `refunded`: zebra is
    mined to the agreement's refund height, the Maker (which re-observes the
    LEZ leg on its next attempt) refunds its Zcash funding, and the Taker's
    replayed refund request re-drives its recovery until it has observed that
    refund. The callers reach it with the Taker's LEZ refund admitted before
    the Maker's funding was in a block (zec-refund-then-maker-lock) or from a
    desk refund journey (zec-refund-tail)."""
    log("  mining zebra to the agreement's refund height")
    height = int(zebra("getblockcount"))
    if height < corridor["zcash_refund_height"]:
        zebra_mine(corridor["zcash_refund_height"] - height, "Zcash refund height")
    # The Maker does not refund on its own; recovery is the operator's call,
    # as on the desk. The queued refund runs the agreement-ordered recovery:
    # the Maker refunds its own Zcash leg at the refund height and observes
    # the Taker's LEZ refund.
    if maker_view(swap_id).get("schedule_state") != "terminal":
        try:
            result = maker_action_with_fresh_generation("maker_actor_refund_v1", swap_id, f"e2e-zec-maker-refund-{stamp}")
            log(f"  Maker refund queued: {json.dumps(result)[:160]}")
        except Failure as error:
            # A resumed run finds its own earlier request already recorded
            # under this id; the Maker keeps that record and refuses a second
            # one at another generation. The recovery it asked for still runs.
            if "conflicts with durable state" not in str(error):
                raise
            log("  Maker refund request already recorded for this run; continuing")
    wait = Wait(f"the Maker's Zcash refund of {swap_id[:12]} in a block and its row terminal", 1500)
    refund_tx = None
    while wait.running():
        pool = zebra("getrawmempool")
        if isinstance(pool, list) and pool:
            zebra_mine(1, f"mempool had {[t[:12] for t in pool]}")
        refund_tx = zec_spend_of((funding[0], 0), funding[1])
        view = maker_view(swap_id)
        phase = maker_phase(swap_id)
        if refund_tx and view.get("schedule_state") == "terminal":
            break
        wait.note((phase, view.get("schedule_state"), bool(refund_tx)),
                  lambda: f"maker {phase} (schedule {view.get('schedule_state')}), refund "
                          f"{'in a block' if refund_tx else 'not in a block'} | zebra {zebra('getblockcount')}")
        time.sleep(5)
    if refund_tx is None:
        raise Failure("no zebra block spends the Maker's funding output: the Maker did not refund Zcash")
    phase = maker_phase(swap_id)
    log(f"  Maker's Zcash refund {refund_tx[0]} is in zebra block {refund_tx[1]}; Maker ended {phase}")
    if phase not in {"refunded", "maker_leg_refunded", "taker_leg_refunded"}:
        raise Failure(f"the Maker ended in {phase}, not a refunded phase")
    summary = {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
               "zcash_funding": {"transaction_id": funding[0], "height": funding[1]},
               "zcash_refund": {"transaction_id": refund_tx[0], "height": refund_tx[1]},
               "zcash_refund_height": corridor["zcash_refund_height"], "maker_terminal_phase": phase}
    if not taker_observes:
        return summary
    taker = zec_refund_until_terminal(swap_id, stamp, timeout=900)
    log(f"  Taker observed the Maker's Zcash refund; Taker ended {taker['state']}")
    return {**summary, "taker_terminal_state": taker["state"]}


# ---- one chain down, the other pair still swaps (R3) ---------------------------------
# A lane's Bitcoin Core (with its miner) and its Zebra are each stopped while the
# other pair swaps on the same two Nodes. The Maker's route health
# (node-entrypoint.sh) reads the stopped chain's routes unavailable: the Maker is
# degraded, withdraws the offer published there before the stop and refuses a
# new one, and the other pair's routes stay available. The Taker reads the same
# routes the same way and refuses a new take on the stopped pair (chain_unavailable).

def use_route(pair: str, direction: str) -> None:
    """Switches the harness to the other pair inside one scenario, as main() sets it."""
    global REVERSE, FOREIGN_UNITS, LEZ_UNITS
    ROUTE.update({"pair": pair, "direction": direction})
    REVERSE = direction == "TakerSellsLez"
    # the Zcash corridor's lot, the Monero lot, or the Bitcoin lot the module starts with
    FOREIGN_UNITS, LEZ_UNITS = {"Zcash": (ZEC_FOREIGN_UNITS, ZEC_LEZ_UNITS),
                                "Monero": (XMR_FOREIGN_UNITS, XMR_LEZ_UNITS)}.get(pair, (1_000_000, 1_000))


def node_reaches(role: str, port: int) -> bool:
    """Whether the role's Node gets an answer from a chain over its own loopback
    forwarder (node-entrypoint.sh); any HTTP answer counts, a refused or reset
    connection does not."""
    result = subprocess.run(["docker", "exec", NODES[role][0], "curl", "-s", "-o", "/dev/null", "-m", "10",
                             f"http://127.0.0.1:{port}/"], capture_output=True, check=False, stdin=subprocess.DEVNULL)
    return result.returncode == 0


def container_running(container: str) -> bool:
    return subprocess.run(["docker", "inspect", container, "--format", "{{.State.Running}}"],
                          capture_output=True, text=True, check=False).stdout.strip() == "true"


def stop_chain(containers: list[str], port: int) -> None:
    """Stops one chain's containers on this lane and proves it from both Nodes:
    each reached the chain over its forwarder before, neither does after, and
    every container is stopped."""
    for role in NODES:
        if not node_reaches(role, port):
            raise Failure(f"before the stop the {role} Node already cannot reach 127.0.0.1:{port}")
    for container in containers:
        log(f"  stopping {container}")
        docker("stop", container)
    still = [container for container in containers if container_running(container)]
    reached = [role for role in NODES if node_reaches(role, port)]
    if still or reached:
        raise Failure(f"the chain is not down: running {still}, reached by {reached}")
    log(f"  {', '.join(containers)} stopped; neither Node reaches 127.0.0.1:{port} any more")


def start_chain(containers: list[str], timeout: int = 180) -> None:
    """Starts them again, in order, each until healthy (or running, without a health check)."""
    for container in containers:
        docker("start", container)
        wait = Wait(f"{container} to be healthy again", timeout)
        while wait.running():
            status = subprocess.run(["docker", "inspect", container, "--format",
                                     "{{if .State.Health}}{{.State.Health.Status}}{{else}}{{.State.Status}}{{end}}"],
                                    capture_output=True, text=True, check=False).stdout.strip()
            if status in ("healthy", "running"):
                break
            wait.note(status, status)
            time.sleep(3)
        else:
            raise wait.failure()
    log(f"  {', '.join(containers)} started again")


def restart_nodes_while_down(pair: str) -> None:
    """R3: each Node, restarted while `pair`'s chain is down, starts again
    (its launcher reads nothing from that chain it has not kept)."""
    for role in NODES:
        log(f"  restarting the {role} Node with {pair}'s chain down")
        docker("restart", NODES[role][0])
        wait_healthy(role, timeout=300)
    log(f"  both Nodes started again with {pair}'s chain down")


def publish_on(pair: str, stamp: str) -> str:
    """An offer on `pair` in the test's direction; the harness's pair is kept."""
    kept, direction = ROUTE["pair"], ROUTE["direction"]
    use_route(pair, direction)
    try:
        return publish_offer(stamp, "-down")
    finally:
        use_route(kept, direction)


def ready_while_down(pair: str) -> dict:
    """Both Nodes answer health ready while `pair`'s chain is down, each
    reading every `pair` route unavailable, every other route available, and
    itself degraded. Returns what each says (degraded, its entries for that pair)."""
    seen = {}
    for role in ("maker", "taker"):
        reported = health(role)
        if reported.get("ready") is not True:
            raise Failure(f"the {role} Node is not ready while {pair} is down: {json.dumps(reported)[:300]}")
        routes = reported.get("routes") or []
        seen[role] = {"ready": True, "degraded": reported.get("degraded"),
                      pair.lower(): [r for r in routes if r["route"]["pair"] == pair]}
        wrong = [r for r in routes if (r["state"] == "unavailable") != (r["route"]["pair"] == pair)]
        if not seen[role][pair.lower()] or wrong or seen[role]["degraded"] is not True:
            raise Failure(f"with {pair} down the {role}'s health is not {pair} unavailable, the rest available, "
                          f"degraded: degraded {seen[role]['degraded']}, routes {routes}")
    return seen


def assert_offer_withdrawn_and_refused(pair: str, offer_id: str, stamp: str) -> None:
    """With `pair`'s chain down the Maker withdraws `offer_id` (published there
    before the stop) and refuses to publish another offer on that route."""
    wait = Wait(f"the Maker to withdraw {offer_id} with {pair} down", 60)
    while wait.running():
        status = next(r["status"] for r in call("maker", "maker_offer_list", {}) if r["offer"]["id"] == offer_id)
        if status == "withdrawn":
            break
        wait.note(status, f"offer {status}")
        time.sleep(2)
    else:
        raise wait.failure()
    reply = rpc("maker", "maker_offer_publish", {"request_id": f"e2e-down-publish-{stamp}",
                                                 "offer_id": f"offer-e2e-down-again-{stamp}",
                                                 "route": {"pair": pair, "direction": ROUTE["direction"]}})
    if "chain dependency is unavailable" not in (reply.get("error") or {}).get("message", ""):
        raise Failure(f"publishing on {pair} with its chain down was not refused for the route: {reply}")
    log(f"  the Maker withdrew {offer_id} and refuses to publish on {pair}: {reply['error']['message']}")
    # The Taker refuses a new take on the pair before it looks for the offer.
    maker_identity = subprocess.run(["docker", "exec", NODES["taker"][0], "cat", "/delivery/maker-delivery-identity.pub"],
                                    capture_output=True, text=True, check=True).stdout.strip()
    take = rpc("taker", "taker_swap_initiate_v1", {
        "schema_version": 1, "request_id": f"e2e-down-take-{stamp}", "offer_id": offer_id,
        "route": {"pair": pair, "direction": ROUTE["direction"]}, "maker_identity": maker_identity,
        "signed_envelope_sha256": [0] * 32, "foreign_units": FOREIGN_UNITS, "expected_lez_units": LEZ_UNITS})
    data = (take.get("error") or {}).get("data") or {}
    if (take.get("error") or {}).get("code") != -32010 or data != {"category": "chain_unavailable", "pair": pair}:
        raise Failure(f"a take on {pair} with its chain down was not refused as chain_unavailable: {take}")
    log(f"  the Taker refuses a take on {pair}: {json.dumps(take['error'])}")


def scenario_zebra_down(stamp: str) -> dict:
    """R3: with this lane's Zebra stopped (stop_chain: neither Node reaches it),
    both Nodes restarted, a Bitcoin happy swap in the test's direction
    completes on both Nodes, both ready in health (route health as above)
    before the take, after it, after the claim and at completion. Zebra
    started again, a Zcash happy swap (scenario_zec_happy)
    completes in the same direction on the same Nodes."""
    zebra_container = f"{PREFIX}-zebra"
    seen = []
    down_offer = publish_on("Zcash", stamp)
    stop_chain([zebra_container], 18232)
    try:
        restart_nodes_while_down("Zcash")
        seen.append(ready_while_down("Zcash"))
        assert_offer_withdrawn_and_refused("Zcash", down_offer, stamp)
        offer_id = publish_offer(stamp, "-btc")
        swap_id, _ = take(offer_id, stamp, "-btc")
        seen.append(ready_while_down("Zcash"))
        lock(swap_id)
        claim(swap_id, stamp, "-btc")
        seen.append(ready_while_down("Zcash"))
        wait_completed(swap_id)
        seen.append(ready_while_down("Zcash"))
        log("  the Bitcoin swap completed with Zebra stopped, both Nodes ready throughout, the Maker's Zcash "
            "routes unavailable and Bitcoin's available")
    finally:
        start_chain([zebra_container])
    direction = ROUTE["direction"]
    use_route("Zcash", direction)
    try:
        zcash = scenario_zec_happy(stamp)
    finally:
        use_route("Bitcoin", direction)
    return {"swap_id": swap_id, "bitcoin_claim": assert_cooperative_claim_is_key_path(swap_id),
            "stopped": [zebra_container], "health_while_down": seen, "zcash_after_restart": zcash}


def scenario_zec_bitcoin_down(stamp: str) -> dict:
    """R3 mirrored: with this lane's Bitcoin Core and miner stopped (stop_chain:
    neither Node reaches Core), both Nodes restarted, a Zcash happy swap in
    the test's direction completes on both Nodes, both ready in health
    throughout; Core and the miner started again, a Bitcoin happy swap
    completes in the same direction. The Zcash offer is published before the
    stop."""
    chain = [f"{PREFIX}-btc-miner", f"{PREFIX}-bitcoin-core"]
    corridor = zec_provision()
    seen = []
    down_offer = publish_on("Bitcoin", stamp)
    stop_chain(chain, 18443)
    try:
        restart_nodes_while_down("Bitcoin")
        seen.append(ready_while_down("Bitcoin"))
        assert_offer_withdrawn_and_refused("Bitcoin", down_offer, stamp)
        swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
        config = zec_taker_actor_config(corridor["receipt_output"])
        seen.append(ready_while_down("Bitcoin"))
        zec_finish(swap_id, config, corridor, stamp)
        seen.append(ready_while_down("Bitcoin"))
        log("  the Zcash swap completed with Bitcoin Core stopped, both Nodes ready throughout, the Maker's "
            "Bitcoin routes unavailable and Zcash's available")
    finally:
        start_chain(chain[::-1])
    direction = ROUTE["direction"]
    use_route("Bitcoin", direction)
    try:
        bitcoin_swap = happy_swap(stamp, "-btc")
        bitcoin_claim = assert_cooperative_claim_is_key_path(bitcoin_swap)
    finally:
        use_route("Zcash", direction)
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "stopped": chain, "health_while_down": seen,
            "bitcoin_after_restart": {"swap_id": bitcoin_swap, "bitcoin_claim": bitcoin_claim}}


# ---- Monero (LEZ_MONERO=1; the take-time agreement xmr_reserve_v1) ------------------
# TakerSellsLez only: the Taker locks LEZ (tag 13, by itself), the Maker funds
# the shared Monero address and mines its ten confirmations, the Taker's one
# claim authorizes the Maker's LEZ claim (tags 14, 15), whose signature lets
# the Taker sweep the Monero. Both Nodes' tools mine their own confirmations;
# the harness mines only to fund the Maker's wallet (monero-lane.py) and, in
# xmr-kill-maker, a funding whose tool it killed before that tool mined.
XMR_FOREIGN_UNITS = 1_000_000_000_000  # 1 XMR in piconero
XMR_CONFIRMATIONS = 10  # the agreement's fixed depth (REQUIRED_MONERO_CONFIRMATIONS)
XMR_LEZ_UNITS = 50_000
XMR_FEE_TOLERANCE_PICONERO = 10_000_000_000  # 0.01 XMR: the sweep's fee


def xmr_lane(*argv: str) -> dict:
    """One monero-lane.py command (this lane's monerod and wallets); its JSON answer."""
    result = subprocess.run([sys.executable, str(DEPLOY_ROOT / "scripts" / "monero-lane.py"), *argv],
                            cwd=DEPLOY_ROOT, capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    lines = result.stdout.strip().splitlines()
    for line in lines[:-1]:
        log(f"  {line}")
    if result.returncode != 0 or not lines:
        raise Failure(f"monero-lane.py {' '.join(argv)} failed: {(result.stdout + result.stderr).strip()[-300:]}")
    return json.loads(lines[-1])


def xmr_windows() -> dict:
    """The agreement's windows the Nodes take under (gen-config.sh), seconds after the take."""
    keys = ("LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS", "LEZ_XMR_REFUND_SECONDS", "LEZ_XMR_PUNISH_SECONDS")
    values = dict(line.split("=", 1) for line in (RUNTIME / "runtime.env").read_text().splitlines()
                  if line.startswith(keys))
    return {key: int(values[key]) for key in keys}


def xmr_fund() -> None:
    """Both role wallets exist (monero-lane.py creates one without a password
    where none is), and the Maker, which funds the Monero leg from its own,
    gets 10 XMR more when it holds less than two unlocked."""
    xmr_lane("balance", "--role", "taker")
    held = xmr_lane("balance", "--role", "maker")
    if held["unlocked_balance"] >= 2 * XMR_FOREIGN_UNITS:
        log(f"  the Maker's Monero wallet holds {held['unlocked_balance'] / 1e12:.3f} XMR unlocked")
        return
    funded = xmr_lane("fund", "--role", "maker", "--xmr", "10")
    log(f"  funded the Maker's Monero wallet: {funded['txid'][:16]}…, "
        f"{funded['unlocked_balance_piconero'] / 1e12:.3f} XMR unlocked")


def xmr_taker_balance() -> dict:
    """The Taker's Monero role wallet, as its Node reads it (under its wallet lock)."""
    monero = call("taker", "taker_wallet_balances_v1", {"schema_version": 1, "monero": True}).get("monero") or {}
    if monero.get("state") != "available":
        raise Failure(f"the Taker Node reads no Monero balance: {json.dumps(monero)[:200]}")
    return monero


def xmr_publish(stamp: str, *offer_ids: str) -> None:
    """The Maker's CLI enables Monero TakerSellsLez at the lot's price and
    publishes each of `offer_ids` on its running Node."""
    route = ["--pair", "monero", "--direction", "taker-sells-lez"]
    revision = lambda records: next((["--expected-revision", str(r["revision"])] for r in records
                                     if r["value"]["route"] == ROUTE), [])
    # A price needs its route configured and an enabled route needs its price:
    # on a Maker that has never had Monero, the route is saved disabled first.
    for enabled in ("false", "true"):
        maker_cli("configure-pair", "--request-id", f"e2e-xmr-pair-{stamp}-{enabled}", *revision(maker_cli("pairs")),
                  *route, "--enabled", enabled, "--price-source", "local", "--minimum-foreign-units",
                  str(XMR_FOREIGN_UNITS), "--maximum-foreign-units", str(XMR_FOREIGN_UNITS), "--offer-ttl-seconds", "3600")
        if enabled == "false":
            maker_cli("set-local-price", "--request-id", f"e2e-xmr-price-{stamp}", *revision(maker_cli("prices")),
                      *route, "--lez-units-per-lot", "1", "--foreign-units-per-lot",
                      str(XMR_FOREIGN_UNITS // XMR_LEZ_UNITS))
    for index, offer_id in enumerate(offer_ids):
        maker_cli("publish-offer", "--request-id", f"e2e-xmr-publish-{stamp}{f'-{index}' if index else ''}",
                  "--offer-id", offer_id, *route)
        log(f"  Maker CLI published {offer_id} on its running Node")


# How long a wait for the Maker's funding goes on once the Maker reads
# maker_funding_in_doubt: on regtest its observer mines a funding it sees,
# so a funding still in doubt after a few drives was not seen at all.
XMR_FUNDING_IN_DOUBT_GRACE_SECONDS = 90


def xmr_wait_until(swap_id: str, states: set[str], timeout: int, describe: str = "",
                   funding_needed: bool = False) -> dict:
    """Polls both Nodes until the Taker's state is in `states`; both Nodes drive
    the swap themselves meanwhile, the harness mines nothing. With
    `funding_needed`, a Maker whose funding stays in doubt fails the wait."""
    wait = Wait(f"the Taker's {swap_id[:12]} to reach {'/'.join(sorted(states))} {describe}".rstrip(), timeout)
    in_doubt_since = None
    while wait.running():
        view = taker_view(swap_id)
        state = view["state"]
        reason = view.get("attention_reason") or view.get("last_failure_class")
        maker = maker_phase(swap_id) if funding_needed else None
        wait.note((state, view.get("actor_phase"), reason, maker),
                  lambda: f"taker {state} (actor {view.get('actor_phase') or '-'}, gen {view.get('progress_generation')}"
                          f"{', ' + reason if reason else ''}) | maker {maker or maker_phase(swap_id)}")
        if state in states:
            return view
        if state in TERMINAL:
            raise Failure(f"swap {swap_id[:12]} ended in {state}{' (' + reason + ')' if reason else ''} "
                          f"while waiting for {sorted(states)} {describe}")
        in_doubt_since = xmr_funding_in_doubt_since(swap_id, maker, in_doubt_since, f"reach {sorted(states)} {describe}")
        time.sleep(3)
    raise wait.failure()


def xmr_funding_in_doubt_since(swap_id: str, maker: str | None, since: float | None, expected: str) -> float | None:
    """When the Maker was first read maker_funding_in_doubt (None while it is
    not); fails the scenario, which needs the funding, once that has lasted
    XMR_FUNDING_IN_DOUBT_GRACE_SECONDS, instead of waiting out its windows."""
    if maker != "maker_funding_in_doubt":
        return None
    since = since or time.time()
    if time.time() - since >= XMR_FUNDING_IN_DOUBT_GRACE_SECONDS:
        raise Failure(f"the Maker's Monero funding of {swap_id[:12]} has been in doubt for "
                      f"{XMR_FUNDING_IN_DOUBT_GRACE_SECONDS} s: its funding tool failed after it may have sent "
                      f"(the cause is in the Maker Node's log) and its observer has not found the funding, "
                      f"so the swap cannot {expected}")
    return since


def xmr_before() -> dict:
    """What a Monero scenario's assertions compare with, read before its take
    (the Maker funded first, xmr_fund): both parties' LEZ, the Taker's Monero
    balance, and the transfers each role wallet has received and sent so far."""
    xmr_fund()
    wallets = {role: xmr_lane("balance", "--role", role) for role in ("maker", "taker")}
    return {"lez": lez_balances(), "taker_monero": xmr_taker_balance(),
            **{kind: {role: {t["txid"] for t in wallet[kind]} for role, wallet in wallets.items()}
               for kind in ("received", "sent")}}


def xmr_take(stamp: str, offer_id: str) -> tuple[str, dict]:
    """The Maker's CLI publishes `offer_id`, the Taker takes it; the swap and
    the agreement's windows."""
    windows = xmr_windows()
    xmr_publish(stamp, offer_id)
    swap_id = zec_take_or_resume(offer_id, stamp)
    log(f"  windows: the Maker funds by +{windows['LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS']} s, the Taker refunds from "
        f"+{windows['LEZ_XMR_REFUND_SECONDS']} s, the Maker punishes from +{windows['LEZ_XMR_PUNISH_SECONDS']} s")
    return swap_id, windows


def xmr_wait_funded(swap_id: str, windows: dict) -> dict:
    """The Taker's LEZ lock and the Maker's Monero funding at depth: the Taker's claim_available view."""
    return xmr_wait_until(swap_id, {"claim_available"}, timeout=windows["LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS"] + 120,
                          describe="(Taker LEZ lock → Maker Monero funding at depth)", funding_needed=True)


def xmr_received_since(role: str, before: dict) -> list[dict]:
    """The transfers the role's wallet received after `before` (xmr_before),
    coinbase aside: the role's tools mine their confirmations to it."""
    received = [t for t in xmr_lane("balance", "--role", role)["received"] if t["txid"] not in before["received"][role]]
    log(f"  the {role.capitalize()}'s Monero wallet received {[(t['txid'][:16], t['amount'] / 1e12) for t in received]} "
        f"during the swap (lot {XMR_FOREIGN_UNITS / 1e12:.0f} XMR)")
    return received


def xmr_assert_swept(role: str, before: dict, why: str) -> dict:
    """The swap's Monero reached the role's wallet: the one transfer it
    received during the swap, the lot less at most the sweep's fee."""
    swept = xmr_received_since(role, before)
    if len(swept) != 1 or not XMR_FOREIGN_UNITS - XMR_FEE_TOLERANCE_PICONERO <= swept[0]["amount"] <= XMR_FOREIGN_UNITS:
        raise Failure(f"the {role.capitalize()} received {swept} during the swap; one transfer of the lot less at most "
                      f"{XMR_FEE_TOLERANCE_PICONERO} piconero of fee expected of {why}")
    return swept[0]


def scenario_xmr_happy(stamp: str) -> dict:
    """The first Monero swap through the two Nodes: the Maker's CLI publishes a
    Monero offer, the Taker takes it over its owner RPC and the Nodes agree it
    over Chat (xmr_reserve_v1); the Taker's LEZ lock, the Maker's Monero funding
    and its confirmations, the Taker's claim, the Maker's LEZ claim and the
    Taker's sweep follow, each Node by itself. Asserted: LEZ to the unit, the
    Taker's Monero up by the lot less the sweep's fee, both Nodes completed."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    xmr_claim_and_complete(stamp, swap_id, windows)
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, **xmr_assert_completed(before, swap_id)}


def xmr_claim_and_complete(stamp: str, swap_id: str, windows: dict) -> None:
    """The Taker claims once the Monero is at depth; the Nodes finish the swap
    by themselves (the Taker's view completed)."""
    view = xmr_wait_funded(swap_id, windows)
    result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                   "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                  timeout=300)
    log(f"  Taker claimed Monero (replay={result.get('was_replay')})")
    xmr_wait_until(swap_id, {"completed"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 120,
                   describe="(tag 14 → the Maker's LEZ claim → the Taker's sweep)")


def xmr_assert_completed(before: dict, swap_id: str) -> dict:
    """A completed Monero swap (xmr_before before its take): both Nodes
    completed, LEZ to the unit, the Taker's Monero up by the lot less the
    sweep's fee."""
    wait_completed(swap_id, timeout=300)
    lez = assert_lez_settled(before["lez"], "completed", maker_phase(swap_id))
    taker_xmr_after = xmr_taker_balance()
    log(f"  the Taker's Monero balance moved {(int(taker_xmr_after['balance_piconero']) - int(before['taker_monero']['balance_piconero'])) / 1e12:.6f} "
        f"XMR with coinbase")
    swept = xmr_assert_swept("taker", before, "a completed swap")
    return {**lez, "taker_monero_before": before["taker_monero"], "taker_monero_after": taker_xmr_after,
            "taker_monero_sweep": swept}


# What xmr-shared-address-dust pays to a swap's shared address beside the
# lot: one output at depth and one in the pool. Each is above the sweep's fee
# tolerance, so a sweep that took either would pay the Taker more than the lot.
XMR_DUST_PICONERO = {"confirmed": 20_000_000_000, "pending": 30_000_000_000}  # 0.02 and 0.03 XMR
XMR_FUNDING_EVIDENCE_READER = r"""
import json, os, sys
swap_id = sys.argv[1]
for root, _, files in os.walk(sys.argv[2]):
    if "xmr-reservation.json" not in files:
        continue
    try:
        if json.load(open(os.path.join(root, "xmr-reservation.json")))["response"]["swap_id"] != swap_id:
            continue
    except (OSError, ValueError, KeyError, TypeError):
        continue
    try:
        evidence = json.load(open(os.path.join(root, "xmr-effect", "evidence", "monero-funding.json")))
        print(json.dumps({"attempt_state": evidence.get("attempt_state"), "shared_address": evidence.get("shared_address")}))
    except (OSError, ValueError, AttributeError) as error:
        print(json.dumps({"missing": f"{type(error).__name__}: {error}"}))
    sys.exit(0)
print(json.dumps({"missing": "no Maker swap directory answers this swap id"}))
"""
# How long xmr_shared_address waits for the Maker's funding evidence. The
# Taker can see the funding at depth before the Maker's funding tool has
# written its evidence (2 s apart on 2026-11-27), so the first read may find
# none.
XMR_FUNDING_EVIDENCE_TIMEOUT_SECONDS = 120
XMR_FUNDING_EVIDENCE_POLL_SECONDS = 2


def xmr_read_funding_evidence(swap_id: str) -> dict:
    """One read of the Maker's funding evidence for the swap (XMR_FUNDING_EVIDENCE_READER's answer)."""
    result = subprocess.run(node_command("maker", ["python3", "-c", XMR_FUNDING_EVIDENCE_READER, swap_id,
                                                   XMR_NODE_STATE["maker"]]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    try:
        answer = json.loads(result.stdout.strip().splitlines()[-1])
    except (IndexError, ValueError):
        answer = None
    if result.returncode != 0 or not isinstance(answer, dict):
        return {"missing": f"exit {result.returncode}: {(result.stdout + result.stderr).strip()[-200:]}"}
    return answer


def xmr_shared_address(swap_id: str, timeout: float = XMR_FUNDING_EVIDENCE_TIMEOUT_SECONDS,
                       poll: float = XMR_FUNDING_EVIDENCE_POLL_SECONDS) -> str:
    """The swap's shared Monero address, from the Maker's funding evidence
    (xmr-effect/evidence/monero-funding.json, written once its funding is at
    depth) in the Maker's swap directory whose xmr-reservation.json answered
    this swap id (the directory is named by another id). The Taker's
    claim_available can come before the Maker's tool writes that file, so it
    is read again every `poll` seconds until it says `attempt_state:
    confirmed` and names an address, for at most `timeout` seconds."""
    deadline = time.time() + timeout
    while True:
        seen = xmr_read_funding_evidence(swap_id)
        address = seen.get("shared_address")
        if seen.get("attempt_state") == "confirmed" and isinstance(address, str) and address:
            return address
        if time.time() >= deadline:
            raise Failure(f"no Maker funding evidence names the shared address of {swap_id[:12]} "
                          f"after {timeout:.0f} s: last seen {seen}")
        time.sleep(poll)


def scenario_xmr_shared_address_dust(stamp: str) -> dict:
    """Both parties know the swap's shared Monero address, so anyone they tell
    can pay it. Once the Maker's funding is at depth, a third party (the
    lane's funding wallet) pays the shared address two more outputs: one mined
    to depth, one left in the pool. The Taker claims and the swap completes as
    xmr-happy: its sweep spends the swap's own output by its key image and
    leaves the extra ones. Asserted as xmr-happy: LEZ to the unit, the Taker's
    one received transfer the lot less at most the fee (the extra outputs are
    each above that tolerance, so a sweep that took one pays more), both Nodes
    completed."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    xmr_wait_funded(swap_id, windows)
    address = xmr_shared_address(swap_id)
    dust = {"confirmed": xmr_lane("pay", "--address", address, "--piconero", str(XMR_DUST_PICONERO["confirmed"]),
                                  "--confirm"),
            "pending": xmr_lane("pay", "--address", address, "--piconero", str(XMR_DUST_PICONERO["pending"]))}
    log(f"  a third party paid the shared address {address[:12]}… {XMR_DUST_PICONERO['confirmed'] / 1e12} XMR at depth "
        f"and {XMR_DUST_PICONERO['pending'] / 1e12} XMR in the pool")
    xmr_claim_and_complete(stamp, swap_id, windows)
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, "shared_address": address,
            "dust": dust, **xmr_assert_completed(before, swap_id)}


def scenario_xmr_taker_refund(stamp: str, kill: bool = False) -> dict:
    """The Maker funds the Monero, the Taker does not claim: from the
    agreement's refund time R its refund (tag 16) returns its LEZ, and the
    Maker, which learns the Taker's Monero share from the finalized refund,
    sweeps its Monero back to its role wallet. Asserted: LEZ to the unit
    (nothing moved), the Maker's Monero back less the sweep's fee, nothing
    received by the Taker, both Nodes refunded. With `kill`
    (xmr-taker-refund-kill) the Taker's container is killed with SIGKILL
    right after the refund is admitted, before its supervisor submits it;
    started again, it submits the refund, and its owner signs nothing more.
    The owner commands this refund: the Taker Node's own refund is off for the
    scenario (xmr-maker-never-funds shows it), so the admission is not raced."""
    with xmr_owner_refund_only():
        return xmr_taker_refund_commanded(stamp, kill)


def xmr_taker_refund_commanded(stamp: str, kill: bool) -> dict:
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    xmr_wait_funded(swap_id, windows)
    log("  the Maker's Monero is at depth; the Taker does not claim it")
    view = xmr_wait_until(swap_id, {"refund_available"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 120,
                          describe="(the agreement's refund time)")
    nonce = lez_account_nonce(lez_owner_account("taker"))
    result = call("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": f"e2e-refund-{stamp}",
                                                    "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                  timeout=300)
    log(f"  Taker refund admitted (replay={result.get('was_replay')})")
    killed = None
    if kill:
        # the supervisor submits an admitted refund on its next sweep (3 s)
        killed = kill_node("taker")
        log(f"  the Taker was killed right after the admission, before its next sweep; back up: {taker_view(swap_id).get('actor_phase')}")
    xmr_wait_until(swap_id, {"refunded"}, timeout=300, describe="(tag 16 final)")
    # tag 16 is signed by the swap's refund authority, not by the owner
    # (whose transactions the refund must not repeat or add to)
    moved = lez_account_nonce(lez_owner_account("taker")) - nonce
    if moved != 0:
        raise Failure(f"the Taker's owner signed {moved} LEZ transactions during its refund, none expected")
    phase = wait_maker_terminal(swap_id, timeout=600, describe="(the Maker's Monero refund sweep)")
    if phase != "refunded":
        raise Failure(f"the Maker ended in {phase}, not refunded")
    lez = assert_lez_settled(before["lez"], "refunded", phase)
    swept = xmr_assert_swept("maker", before, "a refunded swap")
    if xmr_received_since("taker", before):
        raise Failure("the Taker received Monero from a swap it refunded")
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, **lez, "killed": killed,
            "maker_terminal_phase": phase, "maker_monero_refund_sweep": swept}


def scenario_xmr_maker_never_funds(stamp: str) -> dict:
    """The Maker never funds the Monero: its Node is stopped as soon as the
    take is agreed, before it can see the Taker's LEZ lock final, and stays
    down until the Taker Node has refunded its LEZ (tag 16) from the
    agreement's refund time by itself: nobody commands the refund. Back up,
    the Maker's actor, past the funding cutoff with nothing funded, ends
    expired. Asserted: the Taker refunded with no refund admitted, LEZ
    unchanged to the unit, no Monero sent by the Maker nor received by the
    Taker."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    log("  stopping the Maker Node before its Monero funding (it needs the Taker's LEZ lock final first)")
    node_stop("maker")
    try:
        xmr_wait_until(swap_id, {"refunded"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 300,
                       describe="(Taker LEZ lock, no Monero, the Taker Node's own refund from R)")
        log("  the Taker Node refunded by itself: no refund was commanded")
    finally:
        node_start("maker")
    wait_healthy("maker")
    phase = wait_maker_terminal(swap_id, timeout=300, describe="(back up past the funding cutoff)")
    if phase != "expired":
        raise Failure(f"the Maker ended in {phase}, not expired")
    lez = assert_lez_settled(before["lez"], "refunded", phase)
    sent = [t for t in xmr_lane("balance", "--role", "maker")["sent"] if t["txid"] not in before["sent"]["maker"]]
    if sent or xmr_received_since("taker", before):
        raise Failure(f"Monero moved in a swap the Maker never funded: the Maker sent {sent}")
    log("  no Monero moved: the Maker's wallet sent nothing, the Taker's received nothing")
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, **lez, "maker_terminal_phase": phase}


def lez_account_nonce(account_id: str) -> int:
    """The LEZ indexer's nonce of an account: the transactions it has signed."""
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "getAccount", "params": [account_id]}).encode()
    request = urllib.request.Request(STACK_INDEXER_URL, data=body, headers={"content-type": "application/json"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return lez_native_balance_and_nonce(json.load(response)["result"])[1]


# A Taker Node back up past P reads punished only once its own supervisor has
# found the Maker's tag 17 final (ADR 0218): a sweep or more after the start,
# behind the swap's sidecar it respawns (up to 30 s to answer). Until then the
# row is one of these, the refund still offered and racing the punishment.
XMR_TAKER_PUNISHED_SECONDS = 120
XMR_TAKER_BEFORE_PUNISHED = {("refund_available", "xmr_refund_racing_punishment"),
                             ("refund_in_progress", "refund_in_flight")}


def xmr_wait_taker_punished(swap_id: str, timeout: int) -> dict:
    """Polls the Taker view until it reads punished with no attention reason.
    Only the rows of a refund racing the punishment may come first; any other
    row fails at once, and so does a Taker that has not found the punishment
    within `timeout`."""
    wait = Wait(f"the Taker's {swap_id[:12]} to find the punishment final", timeout)
    while wait.running():
        view = taker_view(swap_id)
        row = (view["state"], view.get("attention_reason"))
        if row == ("punished", None):
            log(f"  the Taker read punished {wait.clock() - wait.started:.0f} s after its first read")
            return view
        if row not in XMR_TAKER_BEFORE_PUNISHED:
            raise Failure(f"the Taker, back up past the punish time, reads {row[0]} ({row[1]}), not punished")
        wait.note(row, lambda: f"taker {row[0]} ({row[1]}, actor {view.get('actor_phase')})")
        time.sleep(3)
    raise wait.failure()


def scenario_xmr_punish(stamp: str) -> dict:
    """The Maker funds the Monero, the Taker neither claims nor refunds (its
    Node is stopped once it has verified the Monero) and from the punish time
    P the Maker takes the LEZ (tag 17); the Monero stays locked at the shared
    address, which neither party can open alone. The Maker's LEZ owner has
    signed another transaction first (a Bitcoin happy swap, where the Maker
    locks LEZ, when its nonce is still 0), so tag 17 is signed at a live nonce
    other than the nonce 0 Stage A commits to. Asserted: the LEZ lot moved to
    the Maker to the unit, the Maker terminal at punished, no Monero received
    by either party, and the Taker, back up, attention_required with its
    refund window closed."""
    maker_owner = lez_owner_account("maker")
    nonce = lez_account_nonce(maker_owner)
    if nonce == 0:
        log("  the Maker's LEZ owner has nonce 0: a Bitcoin happy swap (the Maker locks LEZ) moves it first")
        use_route("Bitcoin", "TakerSellsForeign")
        try:
            happy_swap(stamp, "-btc")
        finally:
            use_route("Monero", "TakerSellsLez")
        nonce = lez_account_nonce(maker_owner)
    log(f"  the Maker's LEZ owner {maker_owner[:12]}… has nonce {nonce} before the swap")
    if nonce == 0:
        raise Failure("the Maker's LEZ owner still has nonce 0")
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    xmr_wait_funded(swap_id, windows)
    log("  the Taker has verified the Maker's Monero; stopping the Taker Node: it neither claims nor refunds")
    node_stop("taker")
    try:
        phase = wait_maker_terminal(swap_id, timeout=windows["LEZ_XMR_PUNISH_SECONDS"] + 300,
                                    describe="(the punish time, then the Maker's tag 17)")
    finally:
        node_start("taker")
    if phase != "punished":
        raise Failure(f"the Maker ended in {phase}, not punished")
    punished_nonce = lez_account_nonce(maker_owner)
    log(f"  the Maker punished; its LEZ owner's nonce moved {nonce} → {punished_nonce}")
    wait_healthy("taker")
    deltas = {role: balance - before["lez"][role] for role, balance in lez_balances().items()}
    want = {role: amounts["lez_units"] for role, amounts in
            expected_settlement("completed", REVERSE, FOREIGN_UNITS, LEZ_UNITS).items()}
    if deltas != want:
        raise Failure(f"the LEZ balances moved {deltas}, a punished swap moves the lot to the Maker: {want}")
    log(f"  LEZ moved {deltas}: the Taker's lot to the Maker")
    funded = [t for t in xmr_lane("balance", "--role", "maker")["sent"] if t["txid"] not in before["sent"]["maker"]]
    if [t["amount"] for t in funded] != [XMR_FOREIGN_UNITS]:
        raise Failure(f"the Maker sent {funded} during the swap, one funding of the lot expected")
    if xmr_received_since("maker", before) or xmr_received_since("taker", before):
        raise Failure("Monero left the shared address of a punished swap")
    log(f"  the Maker's Monero funding {funded[0]['txid'][:16]}… stays at the shared address: neither party received it")
    # Terminal on the Taker's side as well: nothing is left to drive, so the
    # swap no longer counts as open (reset-swaps.sh, the desk's active rows).
    view = xmr_wait_taker_punished(swap_id, XMR_TAKER_PUNISHED_SECONDS)
    log(f"  the Taker, back up, reads {view['state']} (actor {view.get('actor_phase')})")
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, "lez_before": before["lez"],
            "lez_deltas": deltas, "maker_terminal_phase": phase, "maker_owner_nonce_before": nonce,
            "maker_owner_nonce_after": punished_nonce, "maker_monero_funding": funded[0],
            "taker_state": view["state"], "taker_attention_reason": view.get("attention_reason")}


# ---- the Node's own refund, its switch, and the devnet test hooks -------------------
# The Taker Node refunds a Monero swap's LEZ by itself from R (finalized LEZ
# time). The entrypoint reads the switch from <state>/xmr-automatic-refund at
# each start; the Nodes of the devnet build (from-scratch.sh with LEZ_TEST_HOOKS=1, feature
# test-hooks) read their test hooks from <state>/test-hooks.
XMR_NODE_STATE = {"maker": "/var/lib/lez/maker", "taker": "/var/lib/lez/taker"}
XMR_HOOK_SCRIPT = ('set -eu; mkdir -p "$1"; chmod 0700 "$1"; '
                   'if [ -n "$3" ]; then printf "%s\\n" "$3" > "$1/$2.tmp"; mv "$1/$2.tmp" "$1/$2"; '
                   'else rm -f "$1/$2"; fi')


def xmr_hook(role: str, name: str, value: str | None) -> None:
    """Sets (`value`) or clears (None) one test hook of the role's Node, read on
    its next use (no restart): a clock offset, a cheat flag, a count."""
    node_run(role, "sh", "-c", XMR_HOOK_SCRIPT, "hook", f"{XMR_NODE_STATE[role]}/test-hooks", name, value or "")
    log(f"  {role} test hook {name}: {value if value is not None else 'cleared'}")


# What each hook needs built in, and a text only that build's executable holds:
# the hook file's name, which code built without the feature never reads.
XMR_TEST_HOOK_BUILDS = {"taker": ("/usr/local/bin/lez-taker-node", "clock-offset-ms"),
                        "maker": ("/usr/local/bin/lez-bridge-sidecar", "punish-nonce-thefts")}


def xmr_require_test_hooks(role: str, text: str | None = None) -> None:
    """Fails the scenario at once, before any swap, unless the role's Node (the
    Taker) or sidecar (the Maker's) was built with the devnet test hooks
    (from-scratch.sh with LEZ_TEST_HOOKS=1): without them a hook file is
    ignored and the scenario would assert against an honest Node."""
    program, built = XMR_TEST_HOOK_BUILDS[role]
    text = text or built
    result = subprocess.run(node_command(role, ["grep", "-qa", text, program]), capture_output=True)
    if result.returncode != 0:
        raise Failure(f"the {role}'s {program.rsplit('/', 1)[-1]} has no devnet test hooks: this scenario needs "
                      "the devnet built with LEZ_TEST_HOOKS=1 (deploy/scripts/from-scratch.sh)")


def xmr_set_automatic_refund(enabled: bool) -> None:
    """The Taker Node's switch for its own refund (on by default), written where
    the entrypoint reads it at start; the Node is restarted to take it."""
    word = "true" if enabled else "false"
    node_run("taker", "sh", "-c", 'printf "%s\\n" "$2" > "$1.tmp" && mv "$1.tmp" "$1"', "switch",
             f"{XMR_NODE_STATE['taker']}/xmr-automatic-refund", word)
    node_restart("taker")
    wait_healthy("taker")
    log(f"  the Taker Node refunds by itself: {word}")


@contextlib.contextmanager
def xmr_owner_refund_only():
    """A scenario whose refund the owner commands: the Taker Node's own refund
    off for its length, on again after it."""
    xmr_set_automatic_refund(False)
    try:
        yield
    finally:
        xmr_set_automatic_refund(True)


XMR_SWAP_RECORD_READER = r"""
import json, os, sys
swap_id, name = sys.argv[1], sys.argv[2]
for root, _, files in os.walk(sys.argv[3]):
    if "xmr-swap.json" in files:
        try:
            facts = json.load(open(os.path.join(root, "xmr-swap.json")))
        except (OSError, ValueError):
            continue
        if facts.get("swap_id") == swap_id:
            path = os.path.join(root, name)
            print(open(path).read() if os.path.exists(path) else "null")
            sys.exit(0)
sys.exit(3)
"""


def xmr_taker_record(swap_id: str, name: str = "xmr-taker-progress.json") -> dict | None:
    """One of the Taker's files for the swap (its facts xmr-swap.json, its
    progress record), read inside its Node; None while it does not exist."""
    result = subprocess.run(node_command("taker", ["python3", "-c", XMR_SWAP_RECORD_READER, swap_id, name,
                                                   XMR_NODE_STATE["taker"]]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"the Taker's {name} for {swap_id[:12]} is unreadable: {result.stderr.strip()[-200:]}")
    return json.loads(result.stdout)


def lez_finalized_time_ms() -> int:
    """The finalized LEZ block's consensus time, ms (the clock the Taker's
    refund and the Maker's punishment run on), from the indexer's block (the
    sequencer's getBlock answers the block's encoded bytes, not JSON)."""
    height = lez_rpc_number(STACK_INDEXER_URL, "getLastFinalizedBlockId")
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "getBlockById", "params": [height]}).encode()
    request = urllib.request.Request(STACK_INDEXER_URL, data=body, headers={"content-type": "application/json"})
    with urllib.request.urlopen(request, timeout=10) as response:
        return int(json.load(response)["result"]["header"]["timestamp"])


def wait_lez_time(at_ms: int, why: str, timeout: int) -> None:
    """Until the finalized LEZ time reaches `at_ms`."""
    wait = Wait(f"the finalized LEZ time to reach {why}", timeout)
    while wait.running():
        now = lez_finalized_time_ms()
        wait.note(now >= at_ms, lambda: f"{(at_ms - now) / 1000:.0f} s to go")
        if now >= at_ms:
            return
        time.sleep(3)
    raise wait.failure()


def xmr_escrow_program_id() -> str:
    """The escrow program both Nodes' sidecars name (the market manifest's).
    The manifest is the stack's, in RUNTIME on every lane: the lanes share
    one LEZ chain and its one escrow deployment, and gen-config.sh and
    bootstrap-market.sh write it to runtime/ only, never to runtime/lanes/<k>."""
    for line in (RUNTIME / "market-bootstrap.env").read_text().splitlines():
        if line.startswith("M3_POC_LEZ_ESCROW_PROGRAM_ID="):
            return line.split("=", 1)[1].strip()
    raise Failure("the market manifest names no LEZ escrow program")


XMR_PROBE_SIGNER = "/tmp/xmr-probe-lez-signer.key"
# The Maker's owner key as compose mounts it (runtime/lez/maker at
# /run-lez-identity/maker, LEZ_MAKER_SIGNER_IDENTITY); /run-lez-identity holds
# only identity.json and zcash.key beside that directory.
XMR_MAKER_OWNER_KEY = "/run-lez-identity/maker/lez-signer.key"


def xmr_escrow_probe(effect: str, swap_id: str, expect_moved: bool, why: str) -> dict:
    """One XMR escrow effect the Maker's software never sends (`xmr-punish`,
    `xmr-claim`), signed with the Maker owner's key (a copy of the lane
    identity's, owner-private) and submitted from inside the Maker's container
    by the test-only probe. The swap id of an XMR swap is its escrow's on-chain
    id. Fails unless the escrow moved exactly when `expect_moved`."""
    node_run("maker", "install", "-m", "0600", XMR_MAKER_OWNER_KEY, XMR_PROBE_SIGNER)
    argv = [ZEC_ESCROW_CLAIM_PROBE, "--effect", effect, "--sequencer-url", "http://127.0.0.1:3040/",
            "--escrow-program-id", xmr_escrow_program_id(), "--swap-id", swap_id,
            "--private-key-file", XMR_PROBE_SIGNER, "--observe-seconds", "30"]
    log(f"  {effect} as the Maker, {why}: {' '.join(argv)}")
    result = subprocess.run(node_command("maker", argv), capture_output=True, text=True, check=False,
                            stdin=subprocess.DEVNULL, timeout=300)
    for line in result.stderr.strip().splitlines():
        log(f"    probe stderr: {line}")
    if not result.stdout.strip():
        raise Failure(f"the escrow probe ({effect}, {why}) gave no evidence: exit {result.returncode}")
    evidence = json.loads(result.stdout.strip().splitlines()[-1])
    for line in json.dumps(evidence, indent=2, sort_keys=True).splitlines():
        log(f"    {line}")
    before, after = evidence["before"], evidence["after"]
    log(f"  {effect} {why}: sequencer {evidence['submission']['decision']}, "
        f"{probe_inclusion(evidence)}; "
        f"escrow {before['status']} → {after['status']}, custody {before['custody_balance']} → "
        f"{after['custody_balance']}")
    moved = not evidence["escrow_kept_custody"]
    if result.returncode not in (0, 3) or moved != (result.returncode == 3):
        raise Failure(f"the escrow probe ({effect}, {why}) failed: exit {result.returncode}")
    if moved != expect_moved:
        raise Failure(f"{effect} {why} {'moved' if moved else 'left'} the escrow "
                      f"({before['status']} → {after['status']}); expected it to "
                      f"{'move' if expect_moved else 'stay'}")
    require_probe_outcome(evidence, moved=expect_moved, what=f"{effect} {why}")
    return evidence


def xmr_maker_wallet(running: bool) -> None:
    """The Maker's Monero wallet-rpc stopped (its funding then fails before it
    sends anything and the Maker's actor ends expired) or started again."""
    container = f"{PREFIX}-maker-xmr-wallet"
    subprocess.run(["docker", "start" if running else "stop", container], check=True, capture_output=True)
    log(f"  the Maker's Monero wallet-rpc {'started' if running else 'stopped'}")


def xmr_take_unfunded(stamp: str, offer_id: str) -> tuple[str, dict]:
    """A take the Maker never funds: its wallet-rpc is stopped right after the
    take, before the Taker's LEZ lock is final (the Maker funds only after
    it), and the Taker's lock is waited for."""
    swap_id, windows = xmr_take(stamp, offer_id)
    # stopped after the take (a Maker whose wallet is down offers nothing), and
    # before the Taker's lock is final
    xmr_maker_wallet(False)
    xmr_wait_until(swap_id, {"awaiting_second_lock"}, timeout=windows["LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS"],
                   describe="(the Taker's LEZ lock final, no Monero)")
    return swap_id, windows


def xmr_windows_ms(swap_id: str) -> dict:
    """The swap's own C, R and P (the Taker's facts), Unix ms."""
    facts = xmr_taker_record(swap_id, "xmr-swap.json")
    return {"C": facts["maker_xmr_funding_cutoff_ms"], "R": facts["refund_at_ms"], "P": facts["punish_at_ms"]}


def scenario_xmr_taker_clock_ahead(stamp: str) -> dict:
    """A Taker Node whose clock runs 60 s ahead of LEZ time (the test hook
    clock-offset-ms of the devnet build: the supervisor's clock only), its own
    refund off: the swap offers the refund 60 s early by that clock and the
    owner refunds at once. The refund (tag 16) is not sent before the
    finalized LEZ time reaches R (a refund the sequencer admits and drops at
    block building would otherwise be lost), then lands, and the Maker sweeps
    its Monero back. Asserted: no refund recorded as sent while the finalized
    LEZ time is before R, the Taker refunded, the Maker refunded."""
    xmr_require_test_hooks("taker")
    offset_ms = 60_000
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    with xmr_owner_refund_only():
        xmr_hook("taker", "clock-offset-ms", str(offset_ms))
        try:
            swap_id, windows = xmr_take(stamp, offer_id)
            xmr_wait_funded(swap_id, windows)
            view = xmr_wait_until(swap_id, {"refund_available"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 120,
                                  describe="(R by the Taker's clock, 60 s ahead)")
            refund_at = xmr_windows_ms(swap_id)["R"]
            early = refund_at - lez_finalized_time_ms()
            log(f"  the Taker offers the refund {early / 1000:.0f} s before the finalized LEZ time reaches R")
            if early <= 0:
                raise Failure("the Taker offered the refund only once LEZ time had reached R: its clock is not ahead")
            call("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": f"e2e-refund-{stamp}",
                                                   "swap_id": swap_id,
                                                   "expected_generation": view["progress_generation"]}, timeout=300)
            wait = Wait("the finalized LEZ time to reach R with no refund sent", windows["LEZ_XMR_REFUND_SECONDS"])
            while wait.running():
                lez_now = lez_finalized_time_ms()
                sent = (xmr_taker_record(swap_id) or {}).get("refund_submitted")
                wait.note((lez_now >= refund_at, bool(sent)), lambda: f"LEZ {(refund_at - lez_now) / 1000:.0f} s "
                                                                      f"before R, refund sent: {bool(sent)}")
                if sent and lez_now < refund_at:
                    raise Failure(f"the Taker sent its refund {(refund_at - lez_now) / 1000:.0f} s before the "
                                  "finalized LEZ time reached R")
                if lez_now >= refund_at:
                    break
                time.sleep(2)
            else:
                raise wait.failure()
            log("  no refund went out before the finalized LEZ time reached R")
            xmr_wait_until(swap_id, {"refunded"}, timeout=300, describe="(tag 16 final)")
        finally:
            xmr_hook("taker", "clock-offset-ms", None)
    phase = wait_maker_terminal(swap_id, timeout=600, describe="(the Maker's Monero refund sweep)")
    if phase != "refunded":
        raise Failure(f"the Maker ended in {phase}, not refunded")
    lez = assert_lez_settled(before["lez"], "refunded", phase)
    swept = xmr_assert_swept("maker", before, "a refunded swap")
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, "taker_clock_offset_ms": offset_ms,
            "refund_offered_early_ms": early, **lez, "maker_terminal_phase": phase,
            "maker_monero_refund_sweep": swept}


# How many times the Maker's sidecar test hook takes the punishment's nonce
# before it lets it land (the sidecar re-planned at most five times before).
XMR_PUNISH_NONCE_THEFTS = 6
XMR_SUPERSESSION_FINDER = ("import glob, sys; "
                           "print(len(glob.glob(sys.argv[1] + '/**/xmr-native-punish-supersession.*.v3.json', "
                           "recursive=True)))")


def xmr_punish_supersessions() -> int:
    """The tag-17 re-plan slots the Maker's sidecars have reserved, all swaps."""
    result = subprocess.run(node_command("maker", ["python3", "-c", XMR_SUPERSESSION_FINDER, XMR_NODE_STATE["maker"]]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"the Maker's punish re-plan slots are unreadable: {result.stderr.strip()[-200:]}")
    return int(result.stdout.strip())


def scenario_xmr_punish_replans(stamp: str) -> dict:
    """xmr-punish, with the punishment's nonce taken six times: the Maker's
    sidecar test hook (punish-nonce-thefts, devnet build) sends another
    transaction of the Maker's owner, one LEZ unit to the Taker, at the
    punishment's nonce each time it would send it, so the punishment can never
    land as planned and is re-planned at the live nonce, past the five re-plans
    the sidecar once allowed. Asserted: the Maker punished; at least six more
    re-plan slots; the Maker's owner nonce moved by the six thefts and the
    punishment; LEZ moved the lot to the Maker less the six units."""
    xmr_require_test_hooks("maker")
    maker_owner = lez_owner_account("maker")
    before = xmr_before()
    before_block = _lez_spent["through"]
    slots_before = xmr_punish_supersessions()
    nonce = lez_account_nonce(maker_owner)
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    xmr_wait_funded(swap_id, windows)
    log("  the Taker has verified the Maker's Monero; stopping the Taker Node: it neither claims nor refunds")
    node_stop("taker")
    xmr_hook("maker", "punish-nonce-thefts", str(XMR_PUNISH_NONCE_THEFTS))
    try:
        phase = wait_maker_terminal(swap_id, timeout=windows["LEZ_XMR_PUNISH_SECONDS"] + 900,
                                    describe="(the punish time, six taken nonces, then the Maker's tag 17)")
    finally:
        xmr_hook("maker", "punish-nonce-thefts", None)
        node_start("taker")
    if phase != "punished":
        raise Failure(f"the Maker ended in {phase}, not punished")
    wait_healthy("taker")
    slots = xmr_punish_supersessions() - slots_before
    moved = lez_account_nonce(maker_owner) - nonce
    log(f"  {slots} punish re-plan slots reserved; the Maker's owner signed {moved} transactions")
    if slots < XMR_PUNISH_NONCE_THEFTS:
        raise Failure(f"the punishment was re-planned {slots} times, at least {XMR_PUNISH_NONCE_THEFTS} expected")
    if moved < XMR_PUNISH_NONCE_THEFTS + 1:
        raise Failure(f"the Maker's owner signed {moved} transactions, the thefts and the punishment expected")
    # the balances are the indexer's, finalized only: the punishment and the
    # thefts final first. Each theft is a native transfer of one unit to the
    # Taker whose fee the Maker paid (LEZ v0.4.1): exactly six, nothing else.
    tip = lez_rpc_number(STACK_SEQUENCER_URL, "getLastBlockId")
    if isinstance(tip, int):
        wait_lez_final_through(tip, timing_profile(), "the punishment")
    theft_fees = lez_theft_transfers(maker_owner, lez_owner_account("taker"), before_block, XMR_PUNISH_NONCE_THEFTS)
    deltas = {role: balance - before["lez"][role] for role, balance in lez_balances().items()}
    lot = {role: amounts["lez_units"] for role, amounts in
           expected_settlement("completed", REVERSE, FOREIGN_UNITS, LEZ_UNITS).items()}
    want = {role: lot[role] + (XMR_PUNISH_NONCE_THEFTS if lot[role] < 0 else -XMR_PUNISH_NONCE_THEFTS - theft_fees)
            for role in lot}
    if deltas != want:
        raise Failure(f"the LEZ balances moved {deltas}; the lot to the Maker less the "
                      f"{XMR_PUNISH_NONCE_THEFTS} stolen units and their fees expected: {want}")
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, "maker_terminal_phase": phase,
            "punish_replans": slots, "maker_owner_transactions": moved, "lez_deltas": deltas}


def xmr_wait_past(started: float, seconds: int, describe: str) -> None:
    """Waits on the host clock until `seconds` after `started` (a take)."""
    left = started + seconds - time.time()
    if left > 0:
        log(f"  waiting {left:.0f} s {describe}")
        time.sleep(left)


def scenario_xmr_refund_after_punish_time(stamp: str) -> dict:
    """ADR 0218: from P the Taker's refund (tag 16) is still valid and races the
    Maker's punishment (tag 17). The Maker funds; the Taker Node is stopped once
    it verified the Monero and stays down through [R, P); the Maker's
    punishment is activated past P but held back by its sidecar's test hook
    (punish-nonce-thefts, every attempt's nonce taken, one LEZ unit to the
    Taker each), so it cannot land. The Taker Node, started past P, refunds by
    itself; the hook is then cleared. Asserted: the Taker refunded past P by
    itself; the Maker's punishment gave way and the Maker swept its
    Monero back (refunded); LEZ back to the Taker, plus the stolen units, less
    the LEZ fees the Maker paid for them."""
    xmr_require_test_hooks("maker")
    maker_owner = lez_owner_account("maker")
    before = xmr_before()
    before_block = _lez_spent["through"]
    slots_before = xmr_punish_supersessions()
    nonce = lez_account_nonce(maker_owner)
    offer_id = f"offer-e2e-xmr-{stamp}"
    taken_at = time.time()
    swap_id, windows = xmr_take(stamp, offer_id)
    xmr_wait_funded(swap_id, windows)
    log("  the Taker has verified the Maker's Monero; stopping the Taker Node through [R, P)")
    node_stop("taker")
    xmr_hook("maker", "punish-nonce-thefts", "100000")
    try:
        try:
            xmr_wait_past(taken_at, windows["LEZ_XMR_PUNISH_SECONDS"] + 30, "(past the punish time)")
            wait = Wait("the Maker's punishment to be activated and held back", 900)
            while wait.running() and xmr_punish_supersessions() <= slots_before:
                time.sleep(10)
            if xmr_punish_supersessions() <= slots_before:
                raise wait.failure()
            log("  the Maker activated its punishment past P; its sidecar holds it back")
        finally:
            node_start("taker")
        wait_healthy("taker")
        xmr_wait_until(swap_id, {"refunded"}, timeout=900,
                       describe="(the Taker Node's own refund, past P, racing the held punishment)")
    finally:
        xmr_hook("maker", "punish-nonce-thefts", None)
    phase = wait_maker_terminal(swap_id, timeout=900,
                                describe="(the punishment gives way; the Maker sweeps its Monero back)")
    if phase != "refunded":
        raise Failure(f"the Maker ended in {phase}, not refunded: its punishment did not give way to the refund")
    swept = xmr_assert_swept("maker", before, "the Maker's sweep back")
    thefts = lez_account_nonce(maker_owner) - nonce
    log(f"  the Maker's owner signed {thefts} transactions while its punishment was held back")
    # Each theft is a native transfer of one unit to the Taker whose fee the
    # Maker paid (LEZ v0.4.1), as in xmr-punish-replans: exactly `thefts` of
    # them, final first, nothing else beside the escrow.
    tip = lez_rpc_number(STACK_SEQUENCER_URL, "getLastBlockId")
    if isinstance(tip, int):
        wait_lez_final_through(tip, timing_profile(), "the thefts")
    theft_fees = lez_theft_transfers(maker_owner, lez_owner_account("taker"), before_block, thefts)
    lez = assert_lez_settled(before["lez"], "refunded", phase,
                             surplus={role: (thefts if role == "taker" else -thefts - theft_fees)
                                      for role in before["lez"]})
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, **lez, "maker_terminal_phase": phase,
            "maker_monero_refund_sweep": swept, "punish_nonce_thefts": thefts, "punish_nonce_theft_fees": theft_fees}


def scenario_xmr_maker_never_funds_late_refund(stamp: str) -> dict:
    """ADR 0218, issue #211's third question: the Maker never funds (its Node
    is stopped once the take is agreed) and the Taker Node is down from its
    LEZ lock until past the punish time P. Started past P, it refunds by itself;
    the stock Maker never punishes a swap it did not fund, so nothing races the
    refund. Asserted: the Taker refunded by itself, LEZ unchanged
    to the unit, the Maker expired, no Monero moved."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    taken_at = time.time()
    swap_id, windows = xmr_take(stamp, offer_id)
    log("  stopping the Maker Node before its Monero funding")
    node_stop("maker")
    try:
        xmr_wait_until(swap_id, {"awaiting_second_lock"}, timeout=windows["LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS"] + 120,
                       describe="(the Taker's LEZ lock)")
        log("  the Taker's LEZ is locked; stopping the Taker Node until past the punish time")
        node_stop("taker")
        try:
            xmr_wait_past(taken_at, windows["LEZ_XMR_PUNISH_SECONDS"] + 60, "(the Taker Node down through [R, P))")
        finally:
            node_start("taker")
        wait_healthy("taker")
        xmr_wait_until(swap_id, {"refunded"}, timeout=900, describe="(the Taker Node's own refund, past P)")
    finally:
        node_start("maker")
    wait_healthy("maker")
    phase = wait_maker_terminal(swap_id, timeout=300, describe="(back up past the funding cutoff)")
    if phase != "expired":
        raise Failure(f"the Maker ended in {phase}, not expired")
    lez = assert_lez_settled(before["lez"], "refunded", phase)
    sent = [t for t in xmr_lane("balance", "--role", "maker")["sent"] if t["txid"] not in before["sent"]["maker"]]
    if sent or xmr_received_since("taker", before):
        raise Failure(f"Monero moved in a swap the Maker never funded: the Maker sent {sent}")
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, **lez, "maker_terminal_phase": phase}


def scenario_xmr_maker_claim_without_authorization(stamp: str) -> dict:
    """A cheating Maker sends its LEZ claim (tag 15) with no tag 14 from the
    Taker and no Monero funded (its wallet-rpc stopped, so it cannot fund):
    the claim's witness can only be the Maker's own key, since the claim
    authority is the two parties' MuSig2 key and the Taker's partial is
    published only in tag 14. Refused: the escrow stays Funded with its
    custody. The Taker Node then refunds by itself from R; the Maker ends
    expired. TM-0030 does not carry over (ADR 0217)."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    try:
        swap_id, windows = xmr_take_unfunded(stamp, offer_id)
        claim = xmr_escrow_probe("xmr-claim", swap_id, expect_moved=False, why="without tag 14 or Monero")
        if claim["before"]["status"] != "Funded":
            raise Failure(f"the escrow was {claim['before']['status']} before the claim, not Funded")
        xmr_wait_until(swap_id, {"refunded"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 300,
                       describe="(the Taker Node's own refund from R)")
    finally:
        xmr_maker_wallet(True)
    phase = wait_maker_terminal(swap_id, timeout=600, describe="(past the funding cutoff with nothing funded)")
    if phase != "expired":
        raise Failure(f"the Maker ended in {phase}, not expired")
    lez = assert_lez_settled(before["lez"], "refunded", phase)
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, "claim_probe": claim, **lez,
            "maker_terminal_phase": phase}


def scenario_xmr_maker_early_punish(stamp: str) -> dict:
    """A cheating Maker sends its punishment (tag 17) before P, on a swap it
    funded and the Taker has not refunded: refused (tag 17 is valid only from
    P), the escrow stays Funded. The Taker Node refunds by itself from R, and
    once the finalized LEZ time has passed P the Maker sends tag 17 again:
    refused, the escrow is Refunded. The Maker sweeps its Monero back."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    xmr_wait_funded(swap_id, windows)
    early = xmr_escrow_probe("xmr-punish", swap_id, expect_moved=False, why="before P")
    if early["submitted_before_punish_at"] is not True:
        raise Failure("the early punishment went in at or after P: its refusal proves nothing")
    xmr_wait_until(swap_id, {"refunded"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 300,
                   describe="(the Taker Node's own refund from R)")
    wait_lez_time(xmr_windows_ms(swap_id)["P"], "P", timeout=windows["LEZ_XMR_PUNISH_SECONDS"] + 120)
    late = xmr_escrow_probe("xmr-punish", swap_id, expect_moved=False, why="after the Taker's refund, past P")
    if late["before"]["status"] != "Refunded":
        raise Failure(f"the escrow was {late['before']['status']}, not Refunded, when tag 17 went in after the refund")
    phase = wait_maker_terminal(swap_id, timeout=600, describe="(the Maker's Monero refund sweep)")
    if phase != "refunded":
        raise Failure(f"the Maker ended in {phase}, not refunded")
    lez = assert_lez_settled(before["lez"], "refunded", phase)
    return {"swap_id": swap_id, "offer_id": offer_id, "windows": windows, "early_punish": early,
            "punish_after_refund": late, **lez, "maker_terminal_phase": phase}


def scenario_xmr_unfunded_punish(stamp: str) -> dict:
    """TM-0031 as the threat model states it. A Maker running other software
    punishes from P a swap whose Monero it never funded (its wallet-rpc
    stopped): with the Taker Node stopped through [R, P) the punishment pays
    the Maker the LEZ, and the Taker, back up, reads its refund window
    closed. Then the same with the Taker Node running: it refunds by itself
    from R, and the punishment from P is refused (the escrow is Refunded)."""
    before = xmr_before()
    first, second = f"offer-e2e-xmr-{stamp}-a", f"offer-e2e-xmr-{stamp}-b"
    try:
        swap_id, windows = xmr_take_unfunded(stamp, first)
        punish_at = xmr_windows_ms(swap_id)["P"]
        log("  stopping the Taker Node through [R, P)")
        node_stop("taker")
        try:
            wait_lez_time(punish_at, "P", timeout=windows["LEZ_XMR_PUNISH_SECONDS"] + 120)
            paid = xmr_escrow_probe("xmr-punish", swap_id, expect_moved=True, why="from P, unfunded, Taker away")
        finally:
            node_start("taker")
        wait_healthy("taker")
        view = taker_view(swap_id)
        log(f"  the Taker, back up, reads {view['state']} ({view.get('attention_reason')})")
        # the balances are the indexer's, finalized only; the probe saw its
        # punishment included, a block or two before it is final
        wait_lez_final_through(paid["inclusion"]["block_id"], timing_profile(), "the punishment")
        punished = {role: balance - before["lez"][role] for role, balance in lez_balances().items()}
        want = {role: amounts["lez_units"] for role, amounts in
                expected_settlement("completed", REVERSE, FOREIGN_UNITS, LEZ_UNITS).items()}
        if punished != want:
            raise Failure(f"the unfunded punishment moved LEZ {punished}, the lot to the Maker expected: {want}")
        between = lez_balances()
        # a stamp of its own: the Maker's configure and publish request ids
        # and the Taker's take request id are made from it, and one request
        # id may not carry a second, different mutation
        running, _ = xmr_take_unfunded(f"{stamp}b", second)
        xmr_wait_until(running, {"refunded"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 300,
                       describe="(the Taker Node's own refund from R)")
        wait_lez_time(xmr_windows_ms(running)["P"], "P", timeout=windows["LEZ_XMR_PUNISH_SECONDS"] + 120)
        refused = xmr_escrow_probe("xmr-punish", running, expect_moved=False, why="from P, after the Node's refund")
        after = {role: balance - between[role] for role, balance in lez_balances().items()}
        if any(after.values()):
            raise Failure(f"LEZ moved {after} in the swap the Taker Node refunded")
    finally:
        xmr_maker_wallet(True)
    return {"punished_swap": swap_id, "refunded_swap": running, "windows": windows, "lez_punished": punished,
            "unfunded_punish": paid, "punish_after_refund": refused, "taker_after_punish": view["state"]}


def scenario_xmr_taker_cheats(stamp: str) -> dict:
    """A cheating Taker (the devnet build's test hooks). (i) It sends its
    refund (tag 16) before R, once the Maker's Monero is in
    (cheat-refund-before-r): the sequencer drops it, the escrow stays Funded;
    the flag cleared, the same refund is sent again and lands from R, and the
    Maker sweeps back. (ii) On a completed swap it sends tag 16 from R although
    the Maker's claim (tag 15) took the LEZ (cheat-refund-after-claim):
    refused, the escrow stays Claimed and no LEZ moves."""
    xmr_require_test_hooks("taker")
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}-a"
    swap_id, windows = xmr_take(stamp, offer_id)
    # the flag only once the Monero is in: the cheating Taker sends its refund
    # on its next step, so set at the take it went out before the Maker's
    # funding and the swap never showed claim_available
    xmr_wait_funded(swap_id, windows)
    xmr_hook("taker", "cheat-refund-before-r", "1")
    try:
        refund_at = xmr_windows_ms(swap_id)["R"]
        wait = Wait("the cheating Taker's refund before R", 300)
        while wait.running():
            sent = (xmr_taker_record(swap_id) or {}).get("refund_submitted")
            wait.note(bool(sent), lambda: f"refund sent: {bool(sent)}")
            if sent:
                break
            time.sleep(2)
        else:
            raise wait.failure()
        if lez_finalized_time_ms() >= refund_at:
            raise Failure("the cheating refund went out only after R: it proves nothing")
        time.sleep(30)
        if taker_view(swap_id)["state"] == "refunded" or lez_finalized_time_ms() >= refund_at:
            raise Failure("the refund sent before R landed, or R came before it could be seen dropped")
        log("  the refund sent before R did not land; the escrow still holds the LEZ")
    finally:
        xmr_hook("taker", "cheat-refund-before-r", None)
    xmr_wait_until(swap_id, {"refunded"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 300,
                   describe="(the same refund sent again from R)")
    phase = wait_maker_terminal(swap_id, timeout=600, describe="(the Maker's Monero refund sweep)")
    if phase != "refunded":
        raise Failure(f"the Maker ended in {phase}, not refunded")
    assert_lez_settled(before["lez"], "refunded", phase)

    second = xmr_before()
    # a stamp of its own (the request ids of the second take, as in xmr-unfunded-punish)
    completed, windows = xmr_take(f"{stamp}b", f"offer-e2e-xmr-{stamp}-b")
    xmr_claim_and_complete(f"{stamp}b", completed, windows)
    settled = xmr_assert_completed(second, completed)
    lez_completed = lez_balances()
    xmr_hook("taker", "cheat-refund-after-claim", "1")
    try:
        wait_lez_time(xmr_windows_ms(completed)["R"], "R", timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 120)
        wait = Wait("the cheating Taker's refund after the Maker's claim", 120)
        while wait.running():
            sent = (xmr_taker_record(completed) or {}).get("refund_submitted")
            wait.note(bool(sent), lambda: f"refund sent: {bool(sent)}")
            if sent:
                break
            time.sleep(2)
        else:
            raise wait.failure()
        time.sleep(30)
    finally:
        xmr_hook("taker", "cheat-refund-after-claim", None)
    lez_after = {role: balance - lez_completed[role] for role, balance in lez_balances().items()}
    if any(lez_after.values()):
        raise Failure(f"LEZ moved {lez_after} after the cheating refund of a completed swap")
    if (xmr_taker_record(completed) or {}).get("refunded"):
        raise Failure("the refund sent after the Maker's claim landed")
    log("  the refund sent after the Maker's claim was refused: the escrow stays Claimed")
    return {"refunded_swap": swap_id, "completed_swap": completed, "windows": windows,
            "completed_settlement": settled}


def scenario_xmr_concurrent(stamp: str) -> dict:
    """Two Monero swaps of the same Maker and Taker at once, one offer each:
    both taken one after the other, the second while the first's LEZ lock
    and Monero funding run; both Taker claims, both Maker LEZ claims and both
    sweeps complete. The two LEZ legs share each party's LEZ owner account,
    the two Monero legs each party's one wallet-rpc (its lock). Asserted: LEZ
    moved twice the lot to the unit, the Maker sent two fundings of the lot,
    the Taker received two transfers of the lot less the sweep's fee, both
    swaps completed on both Nodes."""
    before = xmr_before()
    windows = xmr_windows()
    offers = [f"offer-e2e-xmr-{stamp}-a", f"offer-e2e-xmr-{stamp}-b"]
    xmr_publish(stamp, *offers)
    swaps = [zec_take_or_resume(offer_id, stamp, f"-{offer_id[-1]}") for offer_id in offers]
    log(f"  both taken: {swaps[0][:12]} and {swaps[1][:12]}")
    for index, swap_id in enumerate(swaps):
        view = xmr_wait_funded(swap_id, windows)
        result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}-{index}",
                                                       "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                      timeout=300)
        log(f"  Taker claimed Monero on {swap_id[:12]} (replay={result.get('was_replay')})")
    for swap_id in swaps:
        xmr_wait_until(swap_id, {"completed"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 120,
                       describe="(tag 14 → the Maker's LEZ claim → the Taker's sweep)")
        wait_completed(swap_id, timeout=300)
    deltas = {role: balance - before["lez"][role] for role, balance in lez_balances().items()}
    want = {role: 2 * amounts["lez_units"] for role, amounts in
            expected_settlement("completed", REVERSE, FOREIGN_UNITS, LEZ_UNITS).items()}
    if deltas != want:
        raise Failure(f"the LEZ balances moved {deltas}, two completed swaps move {want}")
    log(f"  settled both: LEZ moved {deltas}")
    funded = [t for t in xmr_lane("balance", "--role", "maker")["sent"] if t["txid"] not in before["sent"]["maker"]]
    if [t["amount"] for t in funded] != [XMR_FOREIGN_UNITS] * 2:
        raise Failure(f"the Maker sent {funded} during the swaps, two fundings of the lot expected")
    swept = xmr_received_since("taker", before)
    if len(swept) != 2 or not all(XMR_FOREIGN_UNITS - XMR_FEE_TOLERANCE_PICONERO <= t["amount"] <= XMR_FOREIGN_UNITS
                                  for t in swept):
        raise Failure(f"the Taker received {swept} during the swaps; two transfers of the lot less at most "
                      f"{XMR_FEE_TOLERANCE_PICONERO} piconero of fee each expected")
    return {"swaps": swaps, "offers": offers, "windows": windows, "lez_before": before["lez"], "lez_deltas": deltas,
            "maker_monero_fundings": funded, "taker_monero_sweeps": swept}


# ---- xmr-kill-<role>: SIGKILL at each step of a happy Monero swap -------------------
# The steps, one fresh swap each, read from the Taker's view, the Maker's phase
# or its wallet-rpc's log while the swap runs (polled every half second); each swap
# must complete with no chain effect repeated. A point a swap passes between
# two polls is tried once more on a new swap.
XMR_TAKER_LEZ_TRANSACTIONS = 3  # the Taker's owner signs tag 13's initialisation and funding, and tag 14
XMR_KILL_POINTS = {
    "taker": (
        ("after the take", None),
        ("lock in flight", lambda at: at["taker"].get("actor_phase") == "lez_locking" and at["since_take"] >= 5),
        ("locked", lambda at: at["taker"].get("actor_phase") == "taker_lock_confirmed"),
        ("Monero verified", lambda at: at["taker"]["state"] == "claim_available"),
        ("claim authorised", lambda at: at["taker"].get("actor_phase") == "claim_authorizing"),
        ("waiting for the Maker's claim", lambda at: at["taker"].get("actor_phase") == "awaiting_maker_claim"),
        ("sweeping", lambda at: at["taker"].get("actor_phase") == "sweeping"),
    ),
    "maker": (
        ("after the take", None),
        ("lock observed", lambda at: at["maker"] == "taker_lock_confirmed"),
        ("funding in flight", lambda at: at["funding_sent"]),
        ("funded", lambda at: at["maker"] == "both_legs_locked"),
        ("claim in flight", lambda at: at["maker"] == "claim_evidence_available"),
        ("claim preparation held", lambda at: at["claim_held"]),
        ("claim tool running", lambda at: at["claim_held"]),
    ),
}
# A Maker killed while its funding tool runs may never fund (its one funding is
# then observe-only): the Taker refunds instead, and nothing may be lost. One
# killed while its LEZ claim tool runs drives the same claim again long before
# R (the kill comes minutes before it), so the swap must complete: the Taker,
# having authorised the claim (tag 14), would read a missed claim as
# attention_required (xmr_maker_did_not_claim), not refund_available.
XMR_KILL_MAY_REFUND = {"lock observed", "funding in flight"}
XMR_CLAIM_EVIDENCE = "tag15-claim-submission.json"
# The claim kill points hold the Maker's tag-15 tool in its sidecar with a
# test hook (a count of one, devnet build): the kill lands while the hold is
# taken, so each point is the same on every run.
#  - "claim preparation held": its preparation waits before anything of it is
#    durable (hold-claim-preparations); the restarted Maker prepares, completes
#    and submits the claim afresh.
#  - "claim tool running": its submission waits after the sidecar journaled it
#    in flight, before its lookup and send (hold-claim-submissions); the
#    restarted Maker's sidecar decides that in-flight claim on the chain again
#    (looked up, sent once, then already known).
XMR_CLAIM_HOLDS = {"claim preparation held": "hold-claim-preparations",
                   "claim tool running": "hold-claim-submissions"}


def xmr_maker_claim_evidence_size(swap_id: str) -> int | None:
    """The size of the Maker's tag-15 submission evidence for the swap (its
    claim tool reserves it empty before its first sidecar call and writes it
    once the submission returns), None while there is none."""
    reader = (
        "import glob, os, sys\n"
        "for f in glob.glob('/var/lib/lez/maker/**/xmr-effect/effect-authority.json', recursive=True):\n"
        "    if sys.argv[1] in open(f).read():\n"
        "        e = os.path.join(os.path.dirname(f), 'evidence', sys.argv[2])\n"
        "        print(os.path.getsize(e) if os.path.exists(e) else -1); break\n"
    )
    result = subprocess.run(node_command("maker", ["python3", "-c", reader, swap_id, XMR_CLAIM_EVIDENCE]),
                            capture_output=True, text=True, check=False)
    size = result.stdout.strip()
    return int(size) if size and int(size) >= 0 else None


def xmr_hook_value(role: str, name: str) -> str | None:
    """What one test hook of the role's Node holds now, None when it is unset."""
    result = subprocess.run(node_command(role, ["cat", f"{XMR_NODE_STATE[role]}/test-hooks/{name}"]),
                            capture_output=True, text=True, check=False)
    return result.stdout.strip() if result.returncode == 0 else None


def xmr_claim_hold_taken(hook: str) -> bool:
    """Whether the Maker's sidecar has taken the claim hold `hook` (its count
    of one gone to zero): the claim tool waits there now, until the kill."""
    return xmr_hook_value("maker", hook) == "0"


def xmr_maker_transfer_since(unix_seconds: float) -> bool:
    """Whether the Maker's wallet-rpc has been handed a transfer since then:
    its funding tool has sent the Monero and is mining and recording it."""
    since = datetime.datetime.fromtimestamp(unix_seconds, datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    result = subprocess.run(["docker", "logs", "--since", since, f"{PREFIX}-maker-xmr-wallet"],
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    return "Calling RPC method transfer" in result.stdout + result.stderr


def lez_nonces() -> dict:
    return {role: lez_account_nonce(lez_owner_account(role)) for role in ("maker", "taker")}


def xmr_kill_point_swap(stamp: str, role: str, point: str, reached, may_refund: bool) -> dict:
    """xmr_kill_point_swap_once, a claim kill point's hold (XMR_CLAIM_HOLDS)
    set for its swap and cleared after it, whatever the swap's end."""
    hook = XMR_CLAIM_HOLDS.get(point) if role == "maker" else None
    if hook is None:
        return xmr_kill_point_swap_once(stamp, role, point, reached, may_refund, None)
    xmr_hook("maker", hook, "1")
    try:
        return xmr_kill_point_swap_once(stamp, role, point, reached, may_refund, hook)
    finally:
        xmr_clear_claim_hold(hook)


def xmr_clear_claim_hold(hook: str) -> None:
    """Clears one claim hold and never raises: a Maker container that did not
    start again must not mask the swap's own failure. A hold it could not
    clear is cleared at the next walk's start (scenario_xmr_kill_walk)."""
    try:
        xmr_hook("maker", hook, None)
    except Exception as error:  # noqa: BLE001 - cleanup only, the cause is reported
        log(f"  could not clear the Maker's test hook {hook}: {error}")


def xmr_kill_point_swap_once(stamp: str, role: str, point: str, reached, may_refund: bool,
                             hook: str | None) -> dict:
    """One happy Monero swap, the role's container killed (kill_node) at
    `point`; the harness claims once the Monero is verified (after the kill
    when the kill point is that step), or refunds at the refund time where
    the point allows it. Asserted: LEZ to the unit and the owner accounts'
    transaction counts (the Taker's three, none of the Maker's), the Maker's
    one funding of the lot, and the Monero swept to the Taker or, refunded,
    back to the Maker or never sent."""
    before = xmr_before()
    nonces = lez_nonces()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    taken, killed, claimed, refunded = time.time(), None, False, False

    def kill() -> dict:
        log(f"  kill point '{point}': taker {view['state']} (actor {view.get('actor_phase')}), maker {maker}")
        # The held claim tool dies with the Maker's container; the hold, taken,
        # holds nothing more.
        killed_node = kill_node(role)
        return {"point": point, "taker_state": view["state"], "taker_actor_phase": view.get("actor_phase"),
                "maker_phase": maker, **killed_node}

    view, maker = taker_view(swap_id), maker_phase(swap_id)
    if reached is None:
        killed = kill()
    wait = Wait(f"the Taker's {swap_id[:12]} to complete (kill point {point})", windows["LEZ_XMR_PUNISH_SECONDS"] + 300)
    in_doubt_since = None
    while wait.running():
        view, maker = taker_view(swap_id), maker_phase(swap_id)
        state = view["state"]
        if not may_refund:
            in_doubt_since = xmr_funding_in_doubt_since(swap_id, maker, in_doubt_since,
                                                        f"complete after the kill at {point}")
        if killed is None and state not in TERMINAL:
            sent = point == "funding in flight" and maker == "taker_lock_confirmed" and xmr_maker_transfer_since(taken)
            held = hook is not None and maker == "claim_evidence_available" and xmr_claim_hold_taken(hook)
            if held:
                log(f"  the Maker's claim tool waits in its sidecar's {hook}")
            if reached({"taker": view, "maker": maker, "since_take": time.time() - taken, "funding_sent": sent,
                        "claim_held": held}):
                killed = kill()
                continue
        if state == "claim_available" and not claimed and (killed or point not in {"Monero verified", "funded"}):
            call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                  "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                 timeout=300)
            claimed = True
            log(f"  Taker claimed Monero on {swap_id[:12]}")
        if state == "refund_available" and may_refund and not refunded:
            call("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": f"e2e-refund-{stamp}",
                                                   "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                 timeout=300)
            refunded = True
            log(f"  the Maker never funded after its kill: Taker refund admitted on {swap_id[:12]}")
        if state in {"completed", "refunded"}:
            break
        if state in TERMINAL:
            raise Failure(f"swap {swap_id[:12]} ended in {state} ({view.get('attention_reason')}) after the kill at {point}")
        wait.note((state, view.get("actor_phase"), maker),
                  lambda: f"taker {state} (actor {view.get('actor_phase')}) | maker {maker}")
        time.sleep(0.5 if killed is None else 3)
    else:
        raise wait.failure()
    if killed is None:
        log(f"  {swap_id[:12]} passed the kill point '{point}' between two polls")
        return {"swap_id": swap_id, "kill": None}
    # This swap's sends: `before` (at its take) holds every earlier send, also
    # one still unmined, as an earlier swap's whose funding tool was killed
    # before it mined (it is mined into the next swap's first block).
    funded = [t for t in xmr_lane("balance", "--role", "maker")["sent"] if t["txid"] not in before["sent"]["maker"]]
    if state == "completed":
        wait_completed(swap_id, timeout=600)
        lez = assert_lez_settled(before["lez"], "completed", maker_phase(swap_id))
        swept = xmr_assert_swept("taker", before, "a completed swap")
        want = {"maker": 0, "taker": XMR_TAKER_LEZ_TRANSACTIONS}
        monero = {"maker_funding": funded, "taker_sweep": swept}
        if [t["amount"] for t in funded] != [XMR_FOREIGN_UNITS]:
            raise Failure(f"the Maker sent {funded} during the swap, one funding of the lot expected")
        if hook is not None:
            # The one tag 15 (the escrow is claimed once; LEZ moved once above),
            # recorded by the claim driven again after the kill.
            if not xmr_maker_claim_evidence_size(swap_id):
                raise Failure(f"the Maker completed without recording its tag-15 submission ({XMR_CLAIM_EVIDENCE})")
            log(f"  the Maker drove its held claim again and recorded its one tag 15")
    else:
        # refunded: the Taker's tag 13 (tag 16 is the refund authority's);
        # the Maker's Monero never sent, or swept back once the refund
        # revealed the Taker's share
        if any(not t["height"] for t in funded):
            # Its funding tool was killed after the transfer, before it mined
            # the confirmations; nobody else mines this regtest, so the
            # harness does, as the network would, and the Maker's observer
            # then records the funding and sweeps it back.
            log(f"  the Maker's funding {[t['txid'][:16] for t in funded]} is still in the pool; mining it")
            xmr_lane("mine", str(XMR_CONFIRMATIONS))
        if funded:
            phase = wait_maker_terminal(swap_id, timeout=600, describe="(the Maker's Monero refund sweep)")
            monero = {"maker_funding": funded, "maker_refund_sweep": xmr_assert_swept("maker", before, "a refunded swap")}
        else:
            phase = maker_phase(swap_id)
            monero = {"maker_funding": []}
        lez = assert_lez_settled(before["lez"], "refunded", phase)
        if xmr_received_since("taker", before):
            raise Failure("the Taker received Monero from a swap it refunded")
        want = {"maker": 0, "taker": XMR_TAKER_LEZ_TRANSACTIONS - 1}
        log(f"  killed at '{point}', the swap was refunded (the Maker's funding: {'sent and swept back' if funded else 'never sent'}; "
            f"Maker {phase})")
    moved = {role_: nonce - nonces[role_] for role_, nonce in lez_nonces().items()}
    if moved != want:
        raise Failure(f"the owner accounts signed {moved} LEZ transactions during the swap, {want} expected: "
                      f"an effect was repeated or lost")
    log(f"  LEZ transactions signed by the owner accounts: {moved}; Monero: {[(k, len(v) if isinstance(v, list) else 1) for k, v in monero.items()]}")
    return {"swap_id": swap_id, "kill": killed, "outcome": state, **lez, "lez_transactions": moved, **monero}


def scenario_xmr_kill_walk(stamp: str, role: str) -> dict:
    """The role's container killed with SIGKILL at each of XMR_KILL_POINTS,
    one fresh happy swap per point (xmr_kill_point_swap)."""
    if role == "maker":
        # The claim kill points hold the claim tool with the sidecar's hooks.
        for hook in XMR_CLAIM_HOLDS.values():
            xmr_require_test_hooks("maker", hook)
        # A hold an earlier run could not clear would park this run's claims.
        for hook in XMR_CLAIM_HOLDS.values():
            xmr_hook("maker", hook, None)
    walked = []
    for index, (point, reached) in enumerate(XMR_KILL_POINTS[role]):
        for attempt in range(2):
            result = xmr_kill_point_swap(f"{stamp}k{index}{attempt}", role, point, reached,
                                         role == "maker" and point in XMR_KILL_MAY_REFUND)
            if result["kill"] is not None:
                break
        else:
            raise NotExercised(f"two swaps passed the kill point '{point}' between two polls")
        walked.append(result)
    log(f"  {role} killed at {len(walked)} points: " + "; ".join(f"{w['kill']['point']} → {w['outcome']}" for w in walked))
    return {"role": role, "points": walked}


# ---- xmr-monerod-down: the lane's monerod stopped (R3 for Monero) --------------------
XMR_MONEROD_PORT = 18081  # each Node's loopback forward to monerod (node-entrypoint.sh)
XMR_WALLET_RPC_PORT = 18083  # ... and to its role's wallet-rpc
# How long monerod stays down once the Maker has seen the Taker's LEZ lock
# final: past its funding tool's three attempts five seconds apart.
XMR_MONEROD_OUTAGE_AFTER_LOCK_SECONDS = 60


def wait_routes_available(pair: str, timeout: int = 120) -> None:
    """Both Nodes read every route of `pair` available again."""
    for role in ("maker", "taker"):
        wait = Wait(f"the {role} Node to read the {pair} route available again", timeout)
        while wait.running():
            states = tuple(r["state"] for r in health(role).get("routes") or [] if r["route"]["pair"] == pair)
            if states and all(state == "available" for state in states):
                break
            wait.note(states)
            time.sleep(3)
        else:
            raise wait.failure()
    log(f"  both Nodes read the {pair} route available again")


def xmr_monerod_out_mid_swap(stamp: str) -> dict:
    """monerod stopped right after the take, once the agreement is over and
    the Taker's LEZ lock goes out, and kept down until the Maker has seen that
    lock final and XMR_MONEROD_OUTAGE_AFTER_LOCK_SECONDS more, well inside the
    funding cutoff; then started again. The Maker cannot fund while it is down.
    Asserted: the swap ends completed (the Monero swept to the Taker) or
    refunded with nothing lost (LEZ to the unit, the Maker's Monero never sent
    or swept back, nothing received by the Taker); which one is the result."""
    monerod = f"{PREFIX}-monerod"
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    taken = time.time()
    cutoff = taken + windows["LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS"]
    stop_chain([monerod], XMR_MONEROD_PORT)
    stopped = time.time()
    try:
        wait = Wait(f"the Maker to see the Taker's LEZ lock of {swap_id[:12]} final with monerod down",
                    cutoff - 90 - time.time())
        while wait.running():
            phase = maker_phase(swap_id)
            if phase in {"taker_lock_confirmed", "expired", "maker_funding_in_doubt", "both_legs_locked"}:
                break
            wait.note(phase, lambda: f"maker {phase} | taker {taker_view(swap_id).get('actor_phase')}")
            time.sleep(2)
        else:
            raise wait.failure()
        log(f"  the Maker sees the lock final with monerod down ({phase}); monerod stays down "
            f"{XMR_MONEROD_OUTAGE_AFTER_LOCK_SECONDS} s more")
        time.sleep(max(0, min(XMR_MONEROD_OUTAGE_AFTER_LOCK_SECONDS, cutoff - 60 - time.time())))
        down = {"maker": maker_phase(swap_id), "taker": taker_view(swap_id).get("actor_phase")}
    finally:
        start_chain([monerod])
    outage = round(time.time() - stopped)
    log(f"  monerod was down {outage} s (the funding cutoff is {round(cutoff - time.time())} s away); "
        f"at its end maker {down['maker']}, taker {down['taker']}")
    wait = Wait(f"the Taker's {swap_id[:12]} to complete or refund after the outage", windows["LEZ_XMR_PUNISH_SECONDS"] + 120)
    claimed = refunded = False
    while wait.running():
        view = taker_view(swap_id)
        state = view["state"]
        if state == "claim_available" and not claimed:
            call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                  "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                 timeout=300)
            claimed = True
            log(f"  Taker claimed Monero on {swap_id[:12]}")
        if state == "refund_available" and not refunded:
            call("taker", "taker_swap_refund_v1", {"schema_version": 1, "request_id": f"e2e-refund-{stamp}",
                                                   "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                 timeout=300)
            refunded = True
            log(f"  Taker refund admitted on {swap_id[:12]} (the Maker did not fund)")
        if state in {"completed", "refunded"}:
            break
        if state in TERMINAL:
            raise Failure(f"swap {swap_id[:12]} ended in {state} ({view.get('attention_reason')}) after the monerod outage")
        wait.note((state, view.get("actor_phase")), lambda: f"taker {state} (actor {view.get('actor_phase')}) | "
                                                            f"maker {maker_phase(swap_id)}")
        time.sleep(3)
    else:
        raise wait.failure()
    funded = [t for t in xmr_lane("balance", "--role", "maker")["sent"] if t["txid"] not in before["sent"]["maker"]]
    if state == "completed":
        if [t["amount"] for t in funded] != [XMR_FOREIGN_UNITS]:
            raise Failure(f"the Maker sent {funded} during the swap, one funding of the lot expected")
        settled = xmr_assert_completed(before, swap_id)
    else:
        phase = wait_maker_terminal(swap_id, timeout=600, describe="(after the Taker's refund)")
        settled = assert_lez_settled(before["lez"], "refunded", phase)
        if funded:
            settled["maker_monero_refund_sweep"] = xmr_assert_swept("maker", before, "a refunded swap")
        if xmr_received_since("taker", before):
            raise Failure("the Taker received Monero from a swap it refunded")
        log(f"  refunded after the outage, nothing lost: the Maker's funding {'sent and swept back' if funded else 'never sent'} "
            f"(Maker {phase})")
    return {"swap_id": swap_id, "outage_seconds": outage, "at_outage_end": down, "outcome": state,
            "maker_monero_fundings": funded, **settled}


def scenario_xmr_monerod_down(stamp: str) -> dict:
    """R3 for Monero: with the lane's monerod stopped (stop_chain: neither
    Node reaches it), both Nodes are ready and read the Monero route
    unavailable and the Bitcoin and Zcash routes available (ready_while_down);
    the Maker withdraws its Monero offer published before the stop and refuses
    to publish another, and the Taker refuses a take on Monero as
    chain_unavailable (assert_offer_withdrawn_and_refused). monerod started
    again, both read the route available and a happy Monero swap completes.
    Then monerod stopped in the middle of a swap (xmr_monerod_out_mid_swap)."""
    monerod = f"{PREFIX}-monerod"
    xmr_fund()
    down_offer = f"offer-e2e-xmr-{stamp}-down"
    xmr_publish(f"{stamp}d", down_offer)
    discover(down_offer)
    stop_chain([monerod], XMR_MONEROD_PORT)
    try:
        seen = ready_while_down("Monero")
        assert_offer_withdrawn_and_refused("Monero", down_offer, stamp)
        log("  with monerod stopped the Monero route is unavailable on both Nodes, Bitcoin's and Zcash's available")
    finally:
        start_chain([monerod])
    wait_routes_available("Monero")
    happy = scenario_xmr_happy(f"{stamp}h")
    mid_swap = xmr_monerod_out_mid_swap(f"{stamp}m")
    return {"stopped": [monerod], "health_while_down": seen, "withdrawn_offer": down_offer,
            "happy_after_restart": happy, "mid_swap": mid_swap}


# ---- xmr-wallet-restart: a role's wallet-rpc restarted mid-swap ----------------------

def xmr_restart_wallet_rpc(role: str, swap_id: str, when: str) -> dict:
    """The role's wallet-rpc container restarted (docker restart): it comes
    back with no wallet open, so the role's next Monero effect has to open its
    wallet again. Waits until its Node reaches it again; records what it
    answers right then (no wallet open, unless the Node already reopened one)."""
    container = f"{PREFIX}-{role}-xmr-wallet"
    log(f"  restarting {container} ({when}): taker {taker_view(swap_id).get('actor_phase')}, maker {maker_phase(swap_id)}")
    docker("restart", container)
    wait = Wait(f"the {role} Node to reach its wallet-rpc again", 120)
    while wait.running() and not node_reaches(role, XMR_WALLET_RPC_PORT):
        wait.note("unreachable")
        time.sleep(1)
    if not wait.running():
        raise wait.failure()
    login = f"/var/lib/lez/{role}/monero-rpc/monero-wallet-rpc.login"
    # The login goes to curl in a config on its standard input, never on its
    # command line (node-entrypoint.sh's curl_login).
    ask = r'''login=$(sed -e 's/[\\"]/\\&/g' "$1")
case "$login" in *"
"*) echo "a login file holds one line" >&2; exit 2 ;; esac
printf 'user = "%s"\n' "$login" | curl -K - -s -m 10 --digest -H content-type:application/json \
  --data '{"jsonrpc":"2.0","id":1,"method":"get_address"}' http://127.0.0.1:18083/json_rpc'''
    answer = subprocess.run(node_command(role, ["sh", "-c", ask, "-", login]),
                            capture_output=True, text=True, check=False).stdout
    error = (json.loads(answer).get("error") or {}).get("message") if answer else "no answer"
    log(f"  {container} is back; asked for its open wallet's address it answers "
        f"{error!r}" if error else f"  {container} is back, a wallet already open again")
    return {"container": container, "when": when, "open_wallet_error": error,
            "taker_actor_phase": taker_view(swap_id).get("actor_phase"), "maker_phase": maker_phase(swap_id)}


def xmr_wallet_restart_swap(stamp: str, role: str, points: dict) -> dict:
    """One happy Monero swap, the role's wallet-rpc restarted
    (xmr_restart_wallet_rpc) at each of `points` (name → predicate on the
    Taker's view, polled every half second); the swap must complete as
    xmr-happy does. A point the swap passes between two polls is not
    exercised."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    swap_id, windows = xmr_take(stamp, offer_id)
    restarts, claimed = [], False
    wait = Wait(f"the Taker's {swap_id[:12]} to complete ({role}'s wallet-rpc restarted)",
                windows["LEZ_XMR_REFUND_SECONDS"] + 120)
    while wait.running():
        view = taker_view(swap_id)
        state = view["state"]
        for when, reached in points.items():
            if when not in {r["when"] for r in restarts} and reached(view):
                restarts.append(xmr_restart_wallet_rpc(role, swap_id, when))
        if state == "claim_available" and not claimed:
            call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                  "swap_id": swap_id, "expected_generation": view["progress_generation"]},
                 timeout=300)
            claimed = True
            log(f"  Taker claimed Monero on {swap_id[:12]}")
        if state == "completed":
            break
        if state in TERMINAL:
            raise Failure(f"swap {swap_id[:12]} ended in {state} ({view.get('attention_reason')}) "
                          f"after its {role}'s wallet-rpc restarted")
        wait.note((state, view.get("actor_phase")), lambda: f"taker {state} (actor {view.get('actor_phase')}) | "
                                                            f"maker {maker_phase(swap_id)}")
        time.sleep(0.5)
    else:
        raise wait.failure()
    missed = [when for when in points if when not in {r["when"] for r in restarts}]
    if missed:
        raise NotExercised(f"{swap_id[:12]} passed {missed} between two polls")
    return {"swap_id": swap_id, "role": role, "restarts": restarts, **xmr_assert_completed(before, swap_id)}


def scenario_xmr_wallet_restart(stamp: str) -> dict:
    """A role's Monero wallet-rpc restarted in the middle of a swap, which
    then completes (xmr_wallet_restart_swap): the Maker's right after the
    take, before its funding (the funding opens the role wallet again); the
    Taker's, on a second swap, while it watches for the Maker's Monero (its
    view-only wallet) and again once its claim is authorised, before its sweep."""
    maker = xmr_wallet_restart_swap(f"{stamp}m", "maker", {"after the take": lambda view: True})
    taker = xmr_wallet_restart_swap(f"{stamp}t", "taker", {
        "watching for the Monero": lambda view: view.get("actor_phase") == "taker_lock_confirmed",
        "before the sweep": lambda view: view.get("actor_phase") == "awaiting_maker_claim"})
    return {"maker": maker, "taker": taker}


# ---- Logos Chat and Delivery cut (R8, R2 for Monero) --------------------------------

def scenario_xmr_outage_before_take(stamp: str) -> dict:
    """R8 for Monero: the Maker's Monero offer taken under the outage of
    take_after_outage, refused and left untaken on both Nodes, then taken with
    the same request once Chat and Delivery are back; the swap completes as
    xmr-happy does."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    windows = xmr_windows()
    xmr_publish(stamp, offer_id)
    swap_id, outage = take_after_outage(offer_id, stamp)
    xmr_claim_and_complete(stamp, swap_id, windows)
    return {"swap_id": swap_id, "offer_id": offer_id, "outage": outage, **xmr_assert_completed(before, swap_id)}


def scenario_xmr_cut_after_lock(stamp: str) -> dict:
    """R2 for Monero: once the take is agreed (all six rounds over Chat) and
    the Taker's first LEZ transaction (tag 13's initialisation) is on chain,
    Chat and Delivery are cut (cut_delivery_and_chat) and stay cut until both
    Nodes report the swap completed: the escrow's funding, the Maker's Monero
    funding, the Taker's claim, the Maker's LEZ claim and the Taker's sweep
    need only each Node's own state and the chains. The Maker's Chat socket
    is sampled throughout and must never hold a connection (assert_cut_held)."""
    before = xmr_before()
    offer_id = f"offer-e2e-xmr-{stamp}"
    taker_owner = lez_owner_account("taker")
    nonce = lez_account_nonce(taker_owner)
    swap_id, windows = xmr_take(stamp, offer_id)
    wait = Wait("the Taker's first LEZ transaction of the swap on chain", 120)
    while wait.running() and lez_account_nonce(taker_owner) == nonce:
        wait.note(taker_view(swap_id).get("actor_phase"))
        time.sleep(1)
    if not wait.running():
        raise wait.failure()
    log(f"  the Taker's owner nonce moved {nonce} → {lez_account_nonce(taker_owner)}: its LEZ lock is out; "
        f"cutting Logos Chat and Delivery (taker {taker_view(swap_id).get('actor_phase')}, maker {maker_phase(swap_id)})")
    watch = None
    try:
        watch = cut_delivery_and_chat()
        xmr_claim_and_complete(stamp, swap_id, windows)
        wait_completed(swap_id, timeout=300)
        held = assert_cut_held(watch)
        log("  the Monero swap completed with both off-chain dependencies cut")
    finally:
        if watch is not None:
            watch.stop()
        restore_delivery_and_chat()
    assert_restored()
    return {"swap_id": swap_id, "offer_id": offer_id, "cut": held, **xmr_assert_completed(before, swap_id)}


def scenario_mixed_three_pair(stamp: str) -> dict:
    """R5 with all three pairs: one Maker and one Taker run a Monero, a
    Bitcoin and a Zcash swap at once, all TakerSellsLez, so the Taker's one
    LEZ owner account signs each swap's LEZ lock while the others are in
    flight. The Monero swap is taken first (its LEZ lock goes out by
    itself), then the Bitcoin one taken and locked, then the Zcash one taken;
    all three must be non-terminal once all are taken and again once the
    Monero claim is sent, then the Bitcoin claim is sent, the Zcash swap is
    finished, and all three complete on both Nodes, the Monero swept to the
    Taker. Records the owner accounts' LEZ transactions.

    The Taker's owner signs the Monero tag 13 as an initialisation and a
    funding at consecutive nonces (n, n + 1), and the Bitcoin lock as its
    own pair at the live nonce, never re-planned; the Zcash lock re-plans a
    pair whose nonce was taken. The Monero pair is planned under the Taker
    Node's LEZ lock gate, as a Bitcoin lock is, and its funding goes out as
    soon as its initialisation is in a block (xmr_supervisor.rs
    drive_lez_lock), so neither of the two takes the other's nonces."""
    direction = ROUTE["direction"]
    use_route("Zcash", direction)
    try:
        corridor = zec_provision()
    finally:
        use_route("Monero", direction)
    nonces = lez_nonces()
    before = xmr_before()
    xmr_swap, windows = xmr_take(stamp, f"offer-e2e-xmr-{stamp}")
    use_route("Bitcoin", direction)
    try:
        btc_swap, _ = take(publish_offer(stamp, "-btc"), stamp, "-btc")
        lock(btc_swap)
    finally:
        use_route("Monero", direction)
    use_route("Zcash", direction)
    try:
        zec_swap = zec_take_or_resume(corridor["offer_id"], stamp, "-zec")
        config = zec_taker_actor_config(corridor["receipt_output"])
    finally:
        use_route("Monero", direction)
    swaps = {"Monero": xmr_swap, "Bitcoin": btc_swap, "Zcash": zec_swap}
    overlap = []

    def all_in_flight(when: str) -> None:
        states = {pair: taker_view(swap_id)["state"] for pair, swap_id in swaps.items()}
        phases = {pair: maker_phase(swap_id) for pair, swap_id in swaps.items()}
        if any(state in TERMINAL for state in states.values()):
            raise NotExercised(f"{when} one swap was already terminal: Taker {states}")
        overlap.append({"when": when, "taker": states, "maker": phases})
        log(f"  {when}, all three in flight: Taker {states}, Maker {phases}")

    all_in_flight("all three taken")
    view = xmr_wait_funded(xmr_swap, windows)
    call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                          "swap_id": xmr_swap, "expected_generation": view["progress_generation"]},
         timeout=300)
    all_in_flight("the Monero claim sent")
    use_route("Bitcoin", direction)
    try:
        claim(btc_swap, stamp, "-btc")
    finally:
        use_route("Monero", direction)
    use_route("Zcash", direction)
    try:
        zec_finish(zec_swap, config, corridor, stamp, "-zec")
    finally:
        use_route("Monero", direction)
    xmr_wait_until(xmr_swap, {"completed"}, timeout=windows["LEZ_XMR_REFUND_SECONDS"] + 120,
                   describe="(tag 14 → the Maker's LEZ claim → the Taker's sweep)")
    for swap_id in (xmr_swap, btc_swap):
        wait_completed(swap_id, timeout=600)
    swept = xmr_assert_swept("taker", before, "a completed swap")
    moved = {role: nonce - nonces[role] for role, nonce in lez_nonces().items()}
    log(f"  all three completed; LEZ transactions signed by the owner accounts meanwhile: {moved}")
    return {"swaps": swaps, "overlap": overlap, "taker_monero_sweep": swept, "lez_transactions": moved}


# ---- zec-kill-maker-claim: the Maker killed with its LEZ claim held (issue #187) ----
# Selling LEZ, once the Taker has claimed the Maker's Zcash (revealing the
# preimage), the Maker's actor claims the Taker's LEZ through its ZEC sidecar:
# it prepares the revealing claim (ClaimNative) and submits it. Two points,
# one fresh swap each, hold that claim in the Maker's sidecar with a test hook
# (a count of one, a devnet built with LEZ_TEST_HOOKS=1), and the Maker's
# container is killed with SIGKILL while the hold is taken:
#  - "claim preparation held": the preparation waits before anything of it is
#    durable (hold-claim-preparations); the restarted Maker prepares and
#    submits the claim afresh.
#  - "claim submission in flight": the submission waits after the sidecar's
#    request journal holds its in-flight marker, before its lookup and send
#    (hold-claim-submissions). The restarted Maker asks for the same claim
#    under the same request id; its sidecar must decide the in-flight
#    marker on the chain again (looked up, sent once) instead of answering
#    unknown_submission_outcome from the journal until the claim window
#    closes, which leaves the Taker with the Zcash and, from the LEZ refund
#    time, its LEZ back: the Maker loses both legs.
# Each swap must complete on both Nodes with the LEZ lot paid to the Maker.
ZEC_MAKER_STATE = "/var/lib/lez/maker"
ZEC_SIDECAR_PROGRAM = "/usr/local/bin/lez-bridge-sidecar"
ZEC_CLAIM_HOLDS = (("claim preparation held", "hold-claim-preparations"),
                   ("claim submission in flight", "hold-claim-submissions"))
TEST_HOOK_SCRIPT = ('set -eu; mkdir -p "$1"; chmod 0700 "$1"; '
                    'if [ -n "$3" ]; then printf "%s\\n" "$3" > "$1/$2.tmp"; mv "$1/$2.tmp" "$1/$2"; '
                    'else rm -f "$1/$2"; fi')


def maker_test_hook(name: str, value: str | None) -> None:
    """Sets (`value`) or clears (None) one test hook of the Maker's sidecars,
    read on its next use (no restart)."""
    node_run("maker", "sh", "-c", TEST_HOOK_SCRIPT, "hook", f"{ZEC_MAKER_STATE}/test-hooks", name, value or "")
    log(f"  maker test hook {name}: {value if value is not None else 'cleared'}")


def maker_test_hook_value(name: str) -> str | None:
    """What one test hook of the Maker holds now, None when it is unset."""
    result = subprocess.run(node_command("maker", ["cat", f"{ZEC_MAKER_STATE}/test-hooks/{name}"]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    return result.stdout.strip() if result.returncode == 0 else None


def require_sidecar_test_hooks(hook: str) -> None:
    """Fails the scenario at once, before any swap, unless the Maker's sidecar
    was built with the devnet test hooks (from-scratch.sh with
    LEZ_TEST_HOOKS=1): without them a hook file is ignored and nothing is
    held."""
    result = subprocess.run(node_command("maker", ["grep", "-qa", hook, ZEC_SIDECAR_PROGRAM]),
                            capture_output=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"the Maker's {ZEC_SIDECAR_PROGRAM.rsplit('/', 1)[-1]} has no devnet test hooks: this scenario "
                      "needs the devnet built with LEZ_TEST_HOOKS=1 (deploy/scripts/from-scratch.sh)")


def zec_kill_maker_claim_point(stamp: str, point: str, hook: str) -> dict:
    """One fresh swap: the Maker's LEZ claim held at `hook`, the Maker killed
    while it is held, the swap carried to completed on both Nodes."""
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    before = lez_balances()
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                          describe=zec_flow())
    maker_test_hook(hook, "1")
    try:
        result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                       "swap_id": swap_id,
                                                       "expected_generation": view["progress_generation"]},
                      timeout=300)
        log(f"  Taker claimed {zec_taker_claims()} (replay={result.get('was_replay')}); the Maker's LEZ claim "
            f"is to wait in its sidecar's {hook}")
        wait = Wait(f"the Maker's sidecar to take the hold {hook} on {swap_id[:12]}", 900)
        while wait.running():
            if maker_test_hook_value(hook) == "0":
                break
            if maker_phase(swap_id) == "completed":
                raise Failure(f"the Maker completed {swap_id[:12]} with {hook} set: its LEZ claim was never held")
            wait.note(maker_phase(swap_id), lambda: f"maker {maker_phase(swap_id)}, hook {maker_test_hook_value(hook)}")
            time.sleep(3)
        else:
            raise wait.failure()
        at = {"point": point, "hook": hook, "taker_state": taker_view(swap_id)["state"],
              "maker_phase": maker_phase(swap_id)}
        log(f"  kill point '{point}': the Maker's LEZ claim waits in its sidecar; taker {at['taker_state']}, "
            f"maker {at['maker_phase']}")
        killed = kill_node("maker")
    finally:
        maker_test_hook(hook, None)
    # The Taker holds the Zcash; the restarted Maker must claim the LEZ.
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
    wait = Wait(f"the restarted Maker to claim the LEZ of {swap_id[:12]} and complete", 900)
    while wait.running():
        view = maker_view(swap_id)
        phase = maker_phase(swap_id)
        if view.get("schedule_state") == "terminal":
            break
        wait.note((phase, view.get("schedule_state")), f"maker {phase} (schedule {view.get('schedule_state')})")
        time.sleep(5)
    else:
        raise wait.failure()
    if maker_phase(swap_id) != "completed":
        raise Failure(f"after the kill at '{point}' the Maker ended {swap_id[:12]} {maker_phase(swap_id)}, "
                      "not completed: its LEZ claim was never sent again")
    wait_completed(swap_id, timeout=300)
    maker_claims = zec_maker_claim_operations(swap_id, since)
    if "lez_followup_claim" not in maker_claims:
        raise Failure(f"both Nodes completed, but the Maker's actor logged {maker_claims or 'no claim'}, "
                      "not its LEZ follow-up claim")
    settled = assert_lez_settled(before, taker_view(swap_id)["state"], maker_phase(swap_id))
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "kill": {**at, **killed}, "maker_claim_operations": maker_claims, **settled}


# ---- zec-maker-claim-collision: the Maker's follow-up LEZ claim loses its nonce (issue #176) ----
#
# The mirror of zec-claim-collision for the Maker's side. Selling LEZ, the
# Maker's last step is its follow-up LEZ claim, signed by the account that
# signs its LEZ locks of other swaps and its other LEZ transactions. The Maker
# Node holds its own locks back while a claim is pending (ADR 0219), so a
# lock of this Node cannot be made to take one claim's nonce six times; the
# collisions are made by the Maker's sidecar instead: with the test hook
# claim-nonce-thefts set to N, each of the next N submissions of an owned LEZ
# claim sends another transaction of the Maker's account at the claim's nonce
# (one unit to the escrow's depositor) and not the claim, as when a competing
# transaction is included first. Each time the claim is answered Superseded
# on its next submission and re-planned at the live nonce, one re-plan an
# attempt, across the Node's requeues; past five re-plans the actor reports
# lez_claim_nonce_contention and goes on; the claim sent after the last theft
# lands and the swap completes on both Nodes.
ZEC_CLAIM_NONCE_THEFT_HOOK = "claim-nonce-thefts"
ZEC_CLAIM_NONCE_THEFTS = 6


def scenario_zec_maker_claim_collision(stamp: str) -> dict:
    """Issue #176 on the devnet: the Maker's follow-up LEZ claim superseded
    ZEC_CLAIM_NONCE_THEFTS times (more than the five re-plans the protocol
    allowed before issue #172) by other transactions of its account, re-planned
    through the actor and the Node's requeue each time, and landing."""
    if not zec_taker_sells_lez():
        raise Failure("zec-maker-claim-collision is a selling-LEZ scenario: the Maker claims the Taker's LEZ last")
    hook = ZEC_CLAIM_NONCE_THEFT_HOOK
    require_sidecar_test_hooks(hook)
    # A count an earlier run could not clear would take this run's nonces early.
    maker_test_hook(hook, None)
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    before = lez_balances()
    before_block = _lez_spent["through"]
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                          describe=zec_flow())
    maker_owner = lez_owner_account("maker")
    nonce_before = lez_account_nonce(maker_owner)
    maker_test_hook(hook, str(ZEC_CLAIM_NONCE_THEFTS))
    try:
        result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                       "swap_id": swap_id,
                                                       "expected_generation": view["progress_generation"]},
                      timeout=300)
        log(f"  Taker claimed {zec_taker_claims()} (replay={result.get('was_replay')}); the Maker's LEZ claim "
            f"is to lose its nonce {ZEC_CLAIM_NONCE_THEFTS} times")
        zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor,
                       describe="(the Maker's re-planned LEZ claim)")
        wait = Wait(f"the Maker to land its re-planned LEZ claim of {swap_id[:12]} and complete", 900)
        while wait.running():
            maker = maker_view(swap_id)
            phase = maker_phase(swap_id)
            if maker.get("schedule_state") == "terminal":
                break
            wait.note((phase, maker.get("schedule_state"), maker_test_hook_value(hook)),
                      lambda: f"maker {maker_phase(swap_id)}, {maker_test_hook_value(hook)} thefts left")
            time.sleep(5)
        else:
            raise wait.failure()
        thefts_left = maker_test_hook_value(hook)
    finally:
        maker_test_hook(hook, None)
    if maker_phase(swap_id) != "completed":
        raise Failure(f"the Maker ended {swap_id[:12]} {maker_phase(swap_id)}, not completed: its LEZ claim "
                      "did not land after its nonce was taken")
    wait_completed(swap_id, timeout=300)
    if thefts_left != "0":
        raise Failure(f"the Maker completed {swap_id[:12]} with {thefts_left} of {ZEC_CLAIM_NONCE_THEFTS} nonce "
                      "thefts left: its claim's nonce was not taken that often")
    node_log = node_log_since("maker", since)
    superseded = [line.strip() for line in node_log.splitlines() if "follow-up LEZ claim superseded" in line]
    contention = [line.strip() for line in node_log.splitlines() if "lez_claim_nonce_contention" in line]
    for line in superseded + contention[:1]:
        log(f"  node: {line[:260]}")
    if len(superseded) < ZEC_CLAIM_NONCE_THEFTS:
        raise Failure(f"the Maker's log shows {len(superseded)} superseded follow-up LEZ claims, "
                      f"{ZEC_CLAIM_NONCE_THEFTS} nonces were taken")
    if not contention:
        raise Failure(f"the Maker's claim was re-planned {len(superseded)} times and its actor never reported "
                      "lez_claim_nonce_contention")
    maker_claims = zec_maker_claim_operations(swap_id, since)
    if "lez_followup_claim" not in maker_claims:
        raise Failure(f"both Nodes completed, but the Maker's actor logged {maker_claims or 'no claim'}, "
                      "not its LEZ follow-up claim")
    # The indexer's nonce follows finality, a few blocks behind the inclusion
    # both Nodes have just reported: wait for it rather than read it once.
    wait = Wait(f"the indexer to show the Maker's account nonce moved by {ZEC_CLAIM_NONCE_THEFTS + 1}", 180)
    while wait.running():
        nonce_moved = lez_account_nonce(maker_owner) - nonce_before
        if nonce_moved >= ZEC_CLAIM_NONCE_THEFTS + 1:
            break
        wait.note(nonce_moved, lambda: f"moved by {nonce_moved}")
        time.sleep(2)
    else:
        raise Failure(f"the Maker's account nonce moved by {nonce_moved}; {ZEC_CLAIM_NONCE_THEFTS} thefts and the "
                      f"claim move it by {ZEC_CLAIM_NONCE_THEFTS + 1}")
    # Each theft paid one unit from the Maker's account to the escrow's
    # depositor, the Taker, in a native transfer whose fee the Maker paid
    # (LEZ v0.4.1): exactly ZEC_CLAIM_NONCE_THEFTS of them, nothing else.
    theft_fees = lez_theft_transfers(maker_owner, lez_owner_account("taker"), before_block, ZEC_CLAIM_NONCE_THEFTS)
    settled = assert_lez_settled(before, taker_view(swap_id)["state"], maker_phase(swap_id),
                                 surplus={"maker": -ZEC_CLAIM_NONCE_THEFTS - theft_fees,
                                          "taker": ZEC_CLAIM_NONCE_THEFTS})
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"],
            "claim_nonce_thefts": ZEC_CLAIM_NONCE_THEFTS, "maker_account_nonce_moved": nonce_moved,
            "claim_supersessions": superseded,
            "claim_nonce_contention": contention[0], "maker_claim_operations": maker_claims, **settled}


def scenario_zec_kill_maker_claim(stamp: str) -> dict:
    """Issue #187 on the devnet: the Maker killed at each of ZEC_CLAIM_HOLDS
    while its LEZ follow-up claim is held in its sidecar, one fresh swap per
    point (zec_kill_maker_claim_point)."""
    if not zec_taker_sells_lez():
        raise Failure("zec-kill-maker-claim is a selling-LEZ scenario: the Maker claims the Taker's LEZ last")
    for _, hook in ZEC_CLAIM_HOLDS:
        require_sidecar_test_hooks(hook)
    # A hold an earlier run could not clear would park this run's claims.
    for _, hook in ZEC_CLAIM_HOLDS:
        maker_test_hook(hook, None)
    walked = [zec_kill_maker_claim_point(f"{stamp}k{index}", point, hook)
              for index, (point, hook) in enumerate(ZEC_CLAIM_HOLDS)]
    log("  the Maker killed at " + "; ".join(f"{w['kill']['point']} → completed" for w in walked))
    return {"points": walked}


# ---- the Zcash swaps an operator drives with the CLIs (zec-maker-cli-*, zec-taker-cli-refund) ----

def zec_refunded_through(wrap, scenario):
    """A Zcash refund journey `scenario` run with one role driven by its CLI
    (`wrap`: through_maker_cli or through_taker_cli); it must end refunded on
    both Nodes with no LEZ moved (assert_lez_settled)."""
    def run(stamp: str) -> dict:
        before = lez_balances()
        summary = wrap(scenario)(stamp)
        swap_id = summary["swap_id"]
        return {**summary, **assert_lez_settled(before, taker_view(swap_id)["state"], maker_phase(swap_id))}
    return run


def scenario_zec_maker_cli_refund(stamp: str) -> dict:
    """U3, "manual claims/refunds", on Zcash: zec-maker-refund selling ZEC with
    every Maker call made by lez-maker-cli. This is the direction in which the
    Maker has a refund to ask for: its LEZ escrow, at the agreement's LEZ
    refund time, with `lez-maker-cli refund` at the generation `monitor`
    reads (selling LEZ the Maker Node refunds its Zcash by itself and nothing
    is asked). Then the Taker refunds its Zcash; monitor and history say how
    the Maker ended (maker_cli_action_evidence) and no LEZ has moved."""
    if zec_taker_sells_lez():
        raise Failure("zec-maker-cli-refund is a selling-ZEC scenario (--direction TakerSellsForeign): selling LEZ the "
                      "Maker Node refunds its Zcash by itself and no refund is requested")

    def refund_through_the_cli(stamp: str) -> dict:
        summary = scenario_zec_maker_refund_foreign(stamp, request_early=True)
        read = maker_cli_action_evidence(summary["swap_id"], f"e2e-zec-maker-refund-{stamp}", "refund",
                                         MAKER_REFUNDED_PHASES)
        return {**summary, "maker_cli": read}
    return zec_refunded_through(through_maker_cli, refund_through_the_cli)(stamp)


# zec-maker-cli-claim: how many of the Maker's claim attempts the hook holds
# while the operator acts; the hold is cleared right after the request.
ZEC_CLI_CLAIM_HOLD_COUNT = 100
MANUAL_ACTION_PENDING = "already has a pending manual action"


def zec_maker_cli_claim_point(stamp: str, point: str, hook: str) -> dict:
    """One fresh swap selling LEZ: the Maker's own LEZ claim held at `hook`
    in its sidecar, the operator's `lez-maker-cli claim` admitted while it is
    held, the hold cleared, the swap completed once on both Nodes."""
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    before = lez_balances()
    corridor = zec_provision()
    swap_id = zec_take_or_resume(corridor["offer_id"], stamp)
    config = zec_taker_actor_config(corridor["receipt_output"])
    view = zec_wait_until(swap_id, config, {"claim_available"}, timeout=2400, corridor=corridor,
                          describe=zec_flow())
    request_id = f"e2e-cli-claim-{stamp}"
    maker_test_hook(hook, str(ZEC_CLI_CLAIM_HOLD_COUNT))
    try:
        result = call("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                       "swap_id": swap_id,
                                                       "expected_generation": view["progress_generation"]},
                      timeout=300)
        log(f"  Taker claimed {zec_taker_claims()} (replay={result.get('was_replay')}); the Maker's LEZ claim "
            f"is to wait in its sidecar's {hook}")
        held = lambda: ZEC_CLI_CLAIM_HOLD_COUNT - int(maker_test_hook_value(hook) or ZEC_CLI_CLAIM_HOLD_COUNT)
        wait = Wait(f"the Maker's sidecar to take the hold {hook} on {swap_id[:12]}", 900)
        while wait.running():
            if held() > 0:
                break
            if maker_phase(swap_id) == "completed":
                raise Failure(f"the Maker completed {swap_id[:12]} with {hook} set: its LEZ claim was never held")
            wait.note(maker_phase(swap_id), lambda: f"maker {maker_phase(swap_id)}, hook {maker_test_hook_value(hook)}")
            time.sleep(3)
        else:
            raise wait.failure()
        pending = maker_view(swap_id)
        log(f"  the Maker's own LEZ claim waits in its sidecar ({point}); lez-maker-cli monitor: schedule "
            f"{pending.get('schedule_state')}, generation {pending.get('lease_generation')}, maker {maker_phase(swap_id)}")
        admitted = maker_action_with_fresh_generation("maker_actor_claim_v1", swap_id, request_id)
        if (admitted.get("action"), admitted.get("was_replay")) != ("claim", False):
            raise Failure(f"lez-maker-cli claim was not admitted as a new claim request: {admitted}")
        generation = admitted["requested_after_generation"]
        replay = call("maker", "maker_actor_claim_v1", {"request_id": request_id, "id": swap_id,
                                                        "expected_generation": generation})
        if replay.get("was_replay") is not True or replay.get("requested_after_generation") != generation:
            raise Failure(f"the same lez-maker-cli claim repeated is not a replay of its admission: {replay}")
        # One owner action is open per swap: a second claim under another
        # request id is refused while this one waits for the held attempt.
        for _ in range(5):
            second = rpc("maker", "maker_actor_claim_v1", {"request_id": f"{request_id}-second", "id": swap_id,
                                                           "expected_generation": maker_view(swap_id)["lease_generation"]})
            if STALE_GENERATION not in str((second.get("error") or {}).get("message", "")):
                break
            time.sleep(1)
        error = second.get("error") or {}
        if "result" in second or error.get("code") != -32009 or MANUAL_ACTION_PENDING not in str(error.get("message")):
            raise Failure(f"a second claim request while the first is open was not refused as pending (-32009): "
                          f"{json.dumps(second)[:300]}")
        open_action = maker_view(swap_id).get("manual_action") or {}
        if open_action.get("request_id") != request_id or open_action.get("state") not in {"queued", "leased"}:
            raise Failure(f"lez-maker-cli monitor does not show the claim request open: {open_action}")
        if maker_phase(swap_id) == "completed":
            raise Failure(f"the Maker completed {swap_id[:12]} with {hook} still set")
        at = {"point": point, "hook": hook, "claim_attempts_held": held(), "admitted": admitted,
              "second_request": error, "manual_action_while_held": open_action,
              "taker_state": taker_view(swap_id)["state"], "maker_phase": maker_phase(swap_id)}
        log(f"  lez-maker-cli claim admitted after generation {generation} with the Maker's claim held "
            f"({at['claim_attempts_held']} attempt(s) held so far); its repeat is a replay, a second request is "
            f"refused: {error.get('message')}; clearing the hold")
    finally:
        maker_test_hook(hook, None)
    # The Taker holds the Zcash; the Maker's attempt held last ends at its
    # timeout, and the next one, which carries the operator's request, claims.
    zec_wait_until(swap_id, config, {"completed"}, timeout=900, corridor=corridor, describe="(claim inclusion)")
    phase = wait_maker_terminal(swap_id, timeout=900, describe="(the claim the operator asked for)")
    if phase != "completed":
        raise Failure(f"with the hold cleared the Maker ended {swap_id[:12]} {phase}, not completed")
    wait_completed(swap_id, timeout=300)
    read = maker_cli_action_evidence(swap_id, request_id, "claim", {"completed"})
    maker_claims = zec_maker_claim_operations(swap_id, since)
    if "lez_followup_claim" not in maker_claims:
        raise Failure(f"both Nodes completed, but the Maker's actor logged {maker_claims or 'no claim'}, "
                      "not its LEZ follow-up claim")
    settled = assert_lez_settled(before, taker_view(swap_id)["state"], maker_phase(swap_id))
    late = rpc("maker", "maker_actor_claim_v1", {"request_id": f"{request_id}-late", "id": swap_id,
                                                 "expected_generation": maker_view(swap_id)["lease_generation"]})
    if "result" in late or (late.get("error") or {}).get("code") != -32602:
        raise Failure(f"a claim request on the completed swap was not refused (-32602): {json.dumps(late)[:300]}")
    log(f"  {swap_id[:12]} completed once: the LEZ lot moved to the Maker to the unit, and a further claim request "
        f"is refused: {late['error'].get('message')}")
    return {"swap_id": swap_id, "corridor": corridor["run_id"], "profile": corridor["profile"], "held": at,
            "maker_cli": read, "maker_claim_operations": maker_claims, "claim_after_completion": late["error"], **settled}


def scenario_zec_maker_cli_claim(stamp: str) -> dict:
    """U3, "manual claims", selling LEZ: at each of ZEC_CLAIM_HOLDS, one fresh
    swap each, the Maker's own LEZ follow-up claim is pending (held in its
    sidecar by the devnet test hook, every attempt of it, for as long as the
    hook is set) when the operator asks for the claim with `lez-maker-cli
    claim` at the generation `lez-maker-cli monitor` reads. The request is
    admitted and never spliced into the attempt that is running; its repeat
    is a replay; a second request is refused while it is open. With the hold
    cleared, the attempt that carries the request claims: the swap completes
    on both Nodes, the LEZ lot moves to the Maker to the unit (once), monitor
    shows the request completed and a claim request after that is refused.

    What this does not show: a claim the Node would not have made. The Maker's
    supervisor runs the same `claim` command by itself whenever the actor's
    next action is the claim (parse_status and manual_effect_command,
    crates/maker-node/src/actor_supervisor/runtime.rs), so the request decides
    when and under whose name the claim runs, not whether."""
    if not zec_taker_sells_lez():
        raise Failure("zec-maker-cli-claim is a selling-LEZ scenario: the Maker claims the Taker's LEZ last")
    for _, hook in ZEC_CLAIM_HOLDS:
        require_sidecar_test_hooks(hook)
    # A hold an earlier run could not clear would park this run's claims.
    for _, hook in ZEC_CLAIM_HOLDS:
        maker_test_hook(hook, None)

    def claim_through_the_cli(stamp: str) -> dict:
        walked = [zec_maker_cli_claim_point(f"{stamp}c{index}", point, hook)
                  for index, (point, hook) in enumerate(ZEC_CLAIM_HOLDS)]
        log("  lez-maker-cli claim admitted at " + "; ".join(f"{w['held']['point']} → completed" for w in walked))
        return {"points": walked}
    return through_maker_cli(claim_through_the_cli)(stamp)


# ---- claim-send-fails: a LEZ claim refused before its send, then sent again (issue #174) ----
# A Bitcoin swap's LEZ claim is one exact transaction its owner's actor sends
# through the swap's LEZ sidecar: the Taker's revealing claim when it sells
# Bitcoin, the Maker's follow-up claim when the Taker sells LEZ. The owner's
# sidecar refuses that claim's submission as unavailable before anything is
# looked up or sent, CLAIM_SEND_FAILURES times (test hook
# fail-claim-submissions, a count, a devnet built with LEZ_TEST_HOOKS=1): what
# a sequencer that does not answer the inclusion lookup does. The actor's
# journal holds the claim as sent with an unknown outcome, and nothing is on
# the chain to observe. Each next drive that still finds the claim absent
# must send the same bytes again, so the swap completes on both Nodes once
# the refusals are used up; an actor that only observed from there would
# leave the claim unsent until the refunds open.
CLAIM_SEND_FAILURE_HOOK = "fail-claim-submissions"
CLAIM_SEND_FAILURES = 2
CLAIM_TRANSIENT_CATEGORY = "taker_action_execution_unavailable"


def lez_claim_owner() -> str:
    """Whose actor sends the swap's LEZ claim in this direction."""
    return "maker" if REVERSE else "taker"


def role_sidecar_test_hook(role: str, name: str, value: str | None) -> None:
    """Sets (`value`) or clears (None) one test hook of the role's LEZ
    sidecars, read on its next use (no restart)."""
    node_run(role, "sh", "-c", TEST_HOOK_SCRIPT, "hook", f"{XMR_NODE_STATE[role]}/test-hooks", name, value or "")
    log(f"  {role} test hook {name}: {value if value is not None else 'cleared'}")


def role_sidecar_test_hook_value(role: str, name: str) -> str | None:
    """What one test hook of the role holds now, None when it is unset."""
    result = subprocess.run(node_command(role, ["cat", f"{XMR_NODE_STATE[role]}/test-hooks/{name}"]),
                            capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL)
    return result.stdout.strip() if result.returncode == 0 else None


def require_role_sidecar_test_hooks(role: str, hook: str) -> None:
    """Fails the scenario at once, before any swap, unless the role's LEZ
    sidecar was built with the devnet test hooks (from-scratch.sh with
    LEZ_TEST_HOOKS=1): without them the hook file is ignored and no
    submission is refused."""
    result = subprocess.run(node_command(role, ["grep", "-qa", hook, ZEC_SIDECAR_PROGRAM]),
                            capture_output=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"the {role}'s {ZEC_SIDECAR_PROGRAM.rsplit('/', 1)[-1]} has no devnet test hooks: this scenario "
                      "needs the devnet built with LEZ_TEST_HOOKS=1 (deploy/scripts/from-scratch.sh)")


def claim_admitted_or_refused_in_execution(swap_id: str, stamp: str) -> str:
    """The Taker's claim while its sidecar refuses the LEZ claim's send: the
    admission is durable either way, and the request answers with the commit
    or with the transient execution refusal (-32010,
    taker_action_execution_unavailable) when the first drive met the refusal.
    The Node's observer drives the admitted claim from there; nothing is
    pressed again. Returns which of the two the request answered."""
    view = wait_taker(swap_id, {"claim_available"}, timeout=1500, describe="(Maker funding)")
    reply = rpc("taker", "taker_swap_claim_v1", {"schema_version": 1, "request_id": f"e2e-claim-{stamp}",
                                                 "swap_id": swap_id,
                                                 "expected_generation": view["progress_generation"]}, timeout=300)
    if "result" in reply:
        log(f"  Taker's claim admitted and driven (replay={reply['result'].get('was_replay')})")
        return "committed"
    error = reply.get("error") or {}
    if error.get("code") == -32010 and (error.get("data") or {}).get("category") == CLAIM_TRANSIENT_CATEGORY:
        log("  Taker's claim admitted; its first drive was refused in execution (the sidecar refused the send)")
        return CLAIM_TRANSIENT_CATEGORY
    raise Failure(f"taker taker_swap_claim_v1 failed: {json.dumps(error)[:300]}")


def scenario_claim_send_fails(stamp: str) -> dict:
    """Issue #174 on the devnet: the LEZ claim's submission refused before its
    send CLAIM_SEND_FAILURES times in its owner's sidecar; the swap must still
    complete on both Nodes, the claim sent again by its owner's next drives."""
    owner = lez_claim_owner()
    hook = CLAIM_SEND_FAILURE_HOOK
    require_role_sidecar_test_hooks(owner, hook)
    # A count an earlier run could not clear would refuse this run's claim more often.
    role_sidecar_test_hook(owner, hook, None)
    offer_id = publish_offer(stamp)
    swap_id, _ = take(offer_id, stamp)
    lock(swap_id)
    wait_taker(swap_id, {"claim_available"}, timeout=1500, describe="(Maker funding)")
    role_sidecar_test_hook(owner, hook, str(CLAIM_SEND_FAILURES))
    try:
        # Selling Bitcoin the Taker's claim is the LEZ claim itself; selling LEZ
        # it is the Bitcoin claim, and the Maker's follow-up claim meets the hook.
        if REVERSE:
            claim(swap_id, stamp)
            answered = "committed"
        else:
            answered = claim_admitted_or_refused_in_execution(swap_id, stamp)
        wait = Wait(f"the {owner}'s sidecar to refuse the LEZ claim of {swap_id[:12]} {CLAIM_SEND_FAILURES} times", 900)
        while wait.running():
            left = role_sidecar_test_hook_value(owner, hook)
            if left == "0":
                break
            state = taker_view(swap_id)["state"]
            if state == "completed":
                raise Failure(f"{swap_id[:12]} completed with {hook} at {left}: the {owner}'s LEZ claim was not "
                              f"refused {CLAIM_SEND_FAILURES} times before it landed")
            if state in TERMINAL:
                raise Failure(f"{swap_id[:12]} ended {state} while the {owner}'s LEZ claim was being refused")
            wait.note((left, state), lambda: f"hook {left}, taker {state}, maker {maker_phase(swap_id)}")
            time.sleep(3)
        else:
            raise wait.failure()
        log(f"  the {owner}'s sidecar refused the LEZ claim's send {CLAIM_SEND_FAILURES} times; "
            f"taker {taker_view(swap_id)['state']}, maker {maker_phase(swap_id)}")
    finally:
        role_sidecar_test_hook(owner, hook, None)
    # Nothing of the claim is on the chain: only a resend completes the swap.
    wait_completed(swap_id)
    return {"swap_id": swap_id, "lez_claim_owner": owner, "refused_sends": CLAIM_SEND_FAILURES,
            "taker_claim_answer": answered, "bitcoin_claim": assert_cooperative_claim_is_key_path(swap_id)}


# ---- zec-activate-after-expiry: the Maker's actor activated after its offer expired ----
# A ZEC agreement's transcript expires when its offer does. Each role's actor
# activates at the time that role accepted the agreement, which its
# provisioner records in the actor's config, not at the time the activation
# runs: a Maker stopped between the take and its actor's activation, and
# started only after the offer expired, must still activate and settle (the
# Taker has locked by then). The Maker Node's test hook hold-zec-activations
# (a devnet built with LEZ_TEST_HOOKS=1) holds the Maker's Zcash activations
# while its file exists: the offer is published with a 60 s TTL, taken, the
# Maker's activation held, the Maker stopped, started again once the offer
# has expired (still held), and the hold cleared. The swap must complete on
# both Nodes with the LEZ lot paid as usual.
ZEC_ACTIVATION_HOLD = "hold-zec-activations"
ZEC_ACTIVATION_HELD_CLASS = "test_hook_activation_held"
ZEC_SHORT_OFFER_TTL_SECONDS = 60
MAKER_NODE_PROGRAM = "/usr/local/bin/lez-maker-node"


def require_maker_node_test_hooks(hook: str) -> None:
    """Fails the scenario at once, before any swap, unless the Maker Node was
    built with the devnet test hooks (from-scratch.sh with LEZ_TEST_HOOKS=1):
    without them the hook file is ignored and nothing is held."""
    result = subprocess.run(node_command("maker", ["grep", "-qa", hook, MAKER_NODE_PROGRAM]),
                            capture_output=True, check=False, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"the Maker's {MAKER_NODE_PROGRAM.rsplit('/', 1)[-1]} has no devnet test hooks: this scenario "
                      "needs the devnet built with LEZ_TEST_HOOKS=1 (deploy/scripts/from-scratch.sh)")


def zec_maker_activation_held(view: dict) -> bool:
    """Whether the Maker's monitor shows its actor not activated, its last
    attempt the activation the test hook held."""
    observation = (view.get("progress") or {}).get("observation") or {}
    outcome = view.get("last_outcome") or {}
    return (observation.get("state") == "not_activated" and outcome.get("step") == "activate"
            and outcome.get("failure_class") == ZEC_ACTIVATION_HELD_CLASS)


def zec_wait_maker_activation_held(swap_id: str, timeout: int) -> dict:
    """Waits until the Maker's supervisor has tried to activate the swap's actor
    and the hook held it; fails if the actor activated anyway."""
    wait = Wait(f"the Maker's hook to hold the activation of {swap_id[:12]}", timeout)
    while wait.running():
        reply = rpc("maker", "maker_actor_monitor_v1", {"id": swap_id}, timeout=30)
        view = reply.get("result") or {}
        observation = (view.get("progress") or {}).get("observation") or {}
        if observation.get("state") == "active":
            raise Failure(f"the Maker activated {swap_id[:12]} with {ZEC_ACTIVATION_HOLD} set: nothing was held")
        if zec_maker_activation_held(view):
            return view
        wait.note((observation.get("state"), (view.get("last_outcome") or {}).get("failure_class")),
                  lambda: f"maker {maker_phase(swap_id)}, last {(view.get('last_outcome') or {})}")
        time.sleep(3)
    raise wait.failure()


def scenario_zec_activate_after_expiry(stamp: str) -> dict:
    """The Maker's Zcash actor activated only after the offer expired, after a
    stop and a start of the Maker Node between the take and the activation;
    the swap must complete on both Nodes."""
    if not zec_taker_sells_lez():
        raise Failure("zec-activate-after-expiry is a selling-LEZ scenario: the Taker locks its LEZ first")
    require_maker_node_test_hooks(ZEC_ACTIVATION_HOLD)
    since = datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    zec_fund()
    before = lez_balances()
    maker_test_hook(ZEC_ACTIVATION_HOLD, "1")
    try:
        offer_id = f"offer-e2e-zecexp-{stamp}"
        zec_dynamic_publish(stamp, [(f"e2e-zecexp-publish-{stamp}", offer_id)],
                            offer_ttl_seconds=ZEC_SHORT_OFFER_TTL_SECONDS)
        published_at = int(time.time())
        swap_id = zec_take_or_resume(offer_id, stamp)
        taken_at = int(time.time())
        log(f"  took {offer_id} {taken_at - published_at} s after it was published "
            f"(offer TTL {ZEC_SHORT_OFFER_TTL_SECONDS} s)")
        corridor = zec_dynamic_corridor(swap_id, offer_id)
        held = zec_wait_maker_activation_held(swap_id, timeout=300)
        log(f"  the Maker's activation of {swap_id[:12]} is held ({held['last_outcome'].get('failure_class')}); "
            f"taker {taker_view(swap_id)['state']}; stopping the Maker Node")
        node_stop("maker")
        stopped_at = int(time.time())
        expired_at = published_at + ZEC_SHORT_OFFER_TTL_SECONDS
        wait = Wait(f"the offer {offer_id} to expire while the Maker is down", ZEC_SHORT_OFFER_TTL_SECONDS + 120)
        while wait.running() and time.time() <= expired_at + 10:
            wait.note("waiting", f"{max(0, expired_at + 10 - int(time.time()))} s to the expiry and a margin")
            time.sleep(5)
        if time.time() <= expired_at + 10:
            raise wait.failure()
        log(f"  the offer expired at {expired_at}; starting the Maker Node again (the hold still set)")
        node_start("maker")
        wait_healthy("maker")
        zec_wait_maker_activation_held(swap_id, timeout=300)
        restarted_at = int(time.time())
        log(f"  the restarted Maker still holds the activation, {restarted_at - expired_at} s after the expiry; "
            "clearing the hold")
    finally:
        # A failure while the Maker is down leaves its container stopped: the
        # hold is cleared once it can be, and the scenario's own failure kept.
        try:
            maker_test_hook(ZEC_ACTIVATION_HOLD, None)
        except subprocess.CalledProcessError as error:
            log(f"  could not clear {ZEC_ACTIVATION_HOLD} (the Maker is down?): {error}")
    wait = Wait(f"the Maker to activate {swap_id[:12]} after the offer expired", 600)
    while wait.running():
        view = maker_view(swap_id)
        observation = (view.get("progress") or {}).get("observation") or {}
        if observation.get("state") == "active":
            break
        wait.note((observation.get("state"), (view.get("last_outcome") or {}).get("failure_class")),
                  lambda: f"maker {maker_phase(swap_id)}, last {(view.get('last_outcome') or {})}")
        time.sleep(5)
    else:
        raise wait.failure()
    activated_at = int(time.time())
    if activated_at <= expired_at:
        raise Failure(f"the Maker activated {swap_id[:12]} at {activated_at}, before the offer expired at {expired_at}")
    log(f"  the Maker activated {swap_id[:12]} {activated_at - expired_at} s after the offer expired")
    settled = zec_happy_after_take(stamp, since, swap_id, corridor)
    return {"swap_id": swap_id, "offer_id": offer_id, "offer_ttl_seconds": ZEC_SHORT_OFFER_TTL_SECONDS,
            "published_at": published_at, "taken_at": taken_at, "maker_stopped_at": stopped_at,
            "offer_expired_at": expired_at, "maker_restarted_at": restarted_at,
            "maker_activated_at": activated_at, "lez_balances_before": before, **settled}


# ---- a stranger's credit to a funded escrow's custody (TM-0032) -------------------
# LEZ lets anyone raise the balance of any initialised account, so a third
# party can send LEZ to the custody account of a funded swap whenever it
# likes. The *-custody-credit scenarios run a pair's own scenario unchanged
# while the test-only probe (lez/sidecar/src/bin/
# lez-custody-credit-probe.rs, carried by the devnet Maker image) waits in
# the Maker's container for the swap's escrow to be funded and then credits
# its custody from the heartbeat's recipient account (heartbeat-echo-02: funded
# at genesis, only ever paid to, held by neither party). The swap must still
# settle, the ending's recipient gets the lot and nothing more, and the credit
# stays on the escrow account: on LEZ v0.4.1 every ending moves exactly the
# recorded amount out (ADR 0221; on v0.2 the ending swept the custody and the
# recipient got the credit too). assert_lez_settled allows no surplus, and
# with_custody_credit reads the escrow account's balance after the ending.
CUSTODY_CREDIT_PROBE = "/usr/local/bin/lez-custody-credit-probe"
CUSTODY_CREDIT_UNITS = 1
CUSTODY_CREDIT_WALLET = "heartbeat-echo-02"
# Where the probe's key is written inside the Maker's container (owner-only,
# the Node's run directory) for the length of the probe.
CUSTODY_CREDIT_KEY = "/run/lez/maker/custody-credit-probe.key"
CUSTODY_CREDIT: dict = {}  # the running credit: depositor role, units, thread, evidence, error


def escrow_program_id() -> str:
    """The escrow program the stack deployed, by its program account id (64
    hex): the market manifest's, as the Nodes take it. On LEZ v0.4.1 a program
    is addressed by its header account, which differs per chain and per payer,
    so there is no pin to fall back to; the pinned image id is checked by the
    bootstrap (lez-escrow-deployer verify)."""
    return xmr_escrow_program_id()


def custody_credit_key() -> bytes:
    """The stranger's key: the heartbeat recipient's, from the market root."""
    market_root = next((line.split("=", 1)[1] for line in (RUNTIME / "runtime.env").read_text().splitlines()
                        if line.startswith("LEZ_MARKET_ROOT=")), "")
    path = pathlib.Path(market_root) / "identities" / CUSTODY_CREDIT_WALLET / "lez-signer.key"
    if not market_root or not path.is_file():
        raise Failure(f"no key for the stranger's account {CUSTODY_CREDIT_WALLET} under the market root ({path})")
    return path.read_bytes()


def custody_credit_depositor() -> str:
    """The role whose LEZ the swap's escrow holds: the Taker when it sells LEZ."""
    return "taker" if REVERSE else "maker"


def parse_custody_credit_evidence(returncode: int, stdout: str, units: int) -> dict:
    """The probe's evidence line, checked: the credit landed (custody up by
    exactly `units`, escrow still Funded) and was sent by a non-party."""
    if not stdout.strip():
        raise Failure(f"the custody credit probe gave no evidence: exit {returncode}")
    evidence = json.loads(stdout.strip().splitlines()[-1])
    if evidence.get("schema") != "lez_custody_credit_probe_v2" or evidence.get("test_only") is not True:
        raise Failure(f"the custody credit probe's evidence has another schema: {str(evidence)[:200]}")
    before, after = evidence["before"], evidence["after"]
    if returncode == 3 or not evidence["credit_landed"]:
        raise Failure(f"the stranger's credit did not land: sequencer {evidence['submission']['decision']}, custody "
                      f"{before['custody_balance']} → {after['custody_balance']}, escrow {before['status']} → "
                      f"{after['status']}")
    if returncode != 0:
        raise Failure(f"the custody credit probe failed: exit {returncode}")
    if evidence["credit_amount"] != units or after["custody_balance"] != before["custody_balance"] + units:
        raise Failure(f"the probe credited {evidence['credit_amount']} units, custody "
                      f"{before['custody_balance']} → {after['custody_balance']}; {units} expected")
    if evidence["sender_is_party"]:
        raise Failure("the probe's key is a party of the swap: the credit is not a stranger's")
    if before["custody_balance"] < evidence["escrow_amount"]:
        raise Failure(f"the escrow was not funded when credited: custody {before['custody_balance']}, "
                      f"lot {evidence['escrow_amount']}")
    return evidence


def custody_credit_probe_container() -> list[str]:
    """`docker run` of a throwaway container from the Maker's image in the
    stack sequencer's network namespace (the probe takes only a literal-loopback
    sequencer URL), reading the key on stdin. Not the Maker's own container:
    the refund scenarios stop the Maker Node while the probe waits, and a
    stopped container kills what runs in it."""
    image = subprocess.run(["docker", "inspect", "--format", "{{.Config.Image}}", NODES["maker"][0]],
                           capture_output=True, text=True, check=False, stdin=subprocess.DEVNULL).stdout.strip()
    if not image:
        raise Failure(f"cannot read the image of {NODES['maker'][0]}")
    sequencer = f"{os.environ.get('LEZ_STACK_PREFIX', 'lez')}-sequencer"
    return ["docker", "run", "--rm", "-i", "--name", f"{PREFIX}-custody-credit-probe",
            "--network", f"container:{sequencer}", "--user", "4713:4713", "--entrypoint", "sh", image, "-c",
            f'umask 077 && cat > {CUSTODY_CREDIT_CONTAINER_KEY} && exec "$@"', "probe"]


# The key's path in the throwaway probe container (custody_credit_probe_container).
CUSTODY_CREDIT_CONTAINER_KEY = "/tmp/custody-credit-probe.key"


def run_custody_credit_probe(depositor: str, units: int, timeout: int) -> dict:
    """Runs the probe (it waits until the depositor's new escrow is Funded,
    then credits its custody) with the stranger's key: in a throwaway
    container from the Maker's image, which gets the key on stdin
    (custody_credit_probe_container), or beside a native Maker Node with the
    key written into its run directory and removed again."""
    native = bool(NATIVE_RUN_ROOT)
    key_file = CUSTODY_CREDIT_KEY if native else CUSTODY_CREDIT_CONTAINER_KEY
    argv = [CUSTODY_CREDIT_PROBE, "--sequencer-url", "http://127.0.0.1:3040/",
            "--escrow-program-id", escrow_program_id(), "--depositor", lez_owner_account(depositor),
            "--private-key-file", key_file, "--amount", str(units),
            "--wait-funded-seconds", str(timeout), "--observe-seconds", "60"]
    log(f"  custody credit: waiting for the {depositor}'s escrow to be funded, then {units} unit(s) from "
        f"{CUSTODY_CREDIT_WALLET}: {' '.join(argv)}")
    if not native:
        container = custody_credit_probe_container()
        remove = ["docker", "rm", "-f", f"{PREFIX}-custody-credit-probe"]
        subprocess.run(remove, capture_output=True, check=False, stdin=subprocess.DEVNULL, timeout=60)
        try:
            result = subprocess.run([*container, *argv], input=custody_credit_key().decode(), capture_output=True,
                                    text=True, check=False, timeout=timeout + 300)
        finally:
            # a probe whose client timed out keeps running in its container
            subprocess.run(remove, capture_output=True, check=False, stdin=subprocess.DEVNULL, timeout=60)
    else:
        install = subprocess.run(node_command_stdin("maker", ["sh", "-c", f"umask 077 && cat > {key_file}"]),
                                 input=custody_credit_key(), capture_output=True, check=False, timeout=60)
        if install.returncode != 0:
            raise Failure(f"could not write the stranger's key beside the Maker Node: {install.stderr[-200:]!r}")
        try:
            result = subprocess.run(node_command("maker", argv), capture_output=True, text=True, check=False,
                                    stdin=subprocess.DEVNULL, timeout=timeout + 300)
        finally:
            subprocess.run(node_command("maker", ["rm", "-f", key_file]), capture_output=True, check=False,
                           stdin=subprocess.DEVNULL, timeout=60)
    for line in result.stderr.strip().splitlines():
        log(f"    probe stderr: {line}")
    evidence = parse_custody_credit_evidence(result.returncode, result.stdout, units)
    log(f"  custody credit: {units} unit(s) to {evidence['escrow_account'][:12]}… in block "
        f"{evidence['inclusion']['block_id']}; custody {evidence['before']['custody_balance']} → "
        f"{evidence['after']['custody_balance']} (lot {evidence['escrow_amount']}), escrow {evidence['after']['status']}")
    return evidence


def start_custody_credit(units: int = CUSTODY_CREDIT_UNITS, timeout: int = 3600) -> None:
    """Starts the probe beside the scenario, before its take, so it sees the
    swap's escrow transactions as they come."""
    depositor = custody_credit_depositor()
    CUSTODY_CREDIT.clear()
    CUSTODY_CREDIT.update({"depositor": depositor, "units": units, "evidence": None, "error": None})

    def credit() -> None:
        try:
            CUSTODY_CREDIT["evidence"] = run_custody_credit_probe(depositor, units, timeout)
        except Exception as error:  # reported by custody_credit_evidence
            CUSTODY_CREDIT["error"] = error

    CUSTODY_CREDIT["thread"] = threading.Thread(target=credit, name="custody-credit", daemon=True)
    CUSTODY_CREDIT["thread"].start()


def custody_credit_evidence() -> dict | None:
    """The running credit's evidence once the probe is done; None when no
    scenario credits. A credit that failed fails the scenario."""
    if not CUSTODY_CREDIT:
        return None
    CUSTODY_CREDIT["thread"].join()
    if CUSTODY_CREDIT["error"] is not None:
        raise Failure(f"the stranger's custody credit failed: {CUSTODY_CREDIT['error']}")
    return CUSTODY_CREDIT["evidence"]


def custody_credit_surplus(outcome: str) -> dict:
    """{role: units} a recorded credit adds to a `outcome` swap's LEZ deltas:
    none, on LEZ v0.4.1 (ADR 0221): every ending moves exactly the recorded
    amount, and the credit stays on the escrow account
    (assert_custody_credit_stays)."""
    if outcome not in {"completed", "refunded"}:
        raise ValueError(outcome)
    custody_credit_evidence()  # a credit that failed fails the settlement check
    return {}


def assert_custody_credit_stays(evidence: dict) -> dict:
    """After the ending, the escrow account holds exactly the stranger's
    credit: the lot left, the credit did not (finalized, at the indexer).
    The probe names the escrow account in hex; the indexer takes Base58."""
    account = b58encode(bytes.fromhex(evidence["escrow_account"]))
    tip = lez_rpc_number(STACK_SEQUENCER_URL, "getLastBlockId")
    if isinstance(tip, int):
        wait_lez_final_through(tip, timing_profile(), "the swap's ending")
    held = lez_account_balance(account)
    if held != evidence["credit_amount"]:
        raise Failure(f"the escrow account {account} holds {held} after the ending; the stranger's credit of "
                      f"{evidence['credit_amount']} stays there and nothing else (ADR 0221)")
    log(f"  the escrow account {account[:12]}… still holds the stranger's {held} unit(s) after the ending")
    return {"custody_account": account, "custody_after_ending": held}


def with_custody_credit(scenario, refund: bool):
    """`scenario` with a stranger's credit to the swap's custody once its
    escrow is funded; the swap must still end completed (or, with `refund`,
    refunded), the ending's recipient must get the lot, and the credit must
    stay on the escrow account (ADR 0221)."""
    def run_credited(stamp: str) -> dict:
        if refund and not REVERSE:
            raise Failure("a custody-credit refund scenario refunds the Taker's LEZ: run it with --direction TakerSellsLez")
        before = lez_balances()
        start_custody_credit()
        try:
            result = scenario(stamp)
            evidence = custody_credit_evidence()
            swap_id = result["swap_id"]
            taker_state = taker_view(swap_id).get("state")
            want = "refunded" if refund else "completed"
            if taker_state != want:
                raise Failure(f"the credited swap ended {taker_state} on the Taker, {want} expected")
            lez = assert_lez_settled(before, taker_state, maker_phase(swap_id))
            stays = assert_custody_credit_stays(evidence)
        finally:
            CUSTODY_CREDIT.clear()
        return {**result, "custody_credit": evidence, "custody_credit_lez": lez, "custody_credit_stays": stays}
    return run_credited


CUSTODY_CREDIT_SCENARIOS = {
    "SCENARIOS": {
        "btc-custody-credit": with_custody_credit(scenario_happy, refund=False),
        "btc-custody-credit-refund": with_custody_credit(scenario_taker_refund, refund=True),
    },
    "ZEC_SCENARIOS": {
        "zec-custody-credit": with_custody_credit(scenario_zec_happy, refund=False),
        "zec-custody-credit-refund": with_custody_credit(scenario_zec_taker_refund, refund=True),
    },
    "XMR_SCENARIOS": {
        "xmr-custody-credit": with_custody_credit(scenario_xmr_happy, refund=False),
        "xmr-custody-credit-refund": with_custody_credit(scenario_xmr_taker_refund, refund=True),
    },
}


XMR_SCENARIOS = {
    "xmr-happy": scenario_xmr_happy,
    "xmr-taker-refund": scenario_xmr_taker_refund,
    "xmr-taker-refund-kill": lambda stamp: scenario_xmr_taker_refund(stamp, kill=True),
    "xmr-maker-never-funds": scenario_xmr_maker_never_funds,
    "xmr-punish": scenario_xmr_punish,
    "xmr-concurrent": scenario_xmr_concurrent,
    "xmr-kill-taker": lambda stamp: scenario_xmr_kill_walk(stamp, "taker"),
    "xmr-kill-maker": lambda stamp: scenario_xmr_kill_walk(stamp, "maker"),
    "xmr-monerod-down": scenario_xmr_monerod_down,
    "xmr-wallet-restart": scenario_xmr_wallet_restart,
    "xmr-outage-before-take": scenario_xmr_outage_before_take,
    "xmr-cut-after-lock": scenario_xmr_cut_after_lock,
    "xmr-taker-clock-ahead": scenario_xmr_taker_clock_ahead,
    "xmr-punish-replans": scenario_xmr_punish_replans,
    "xmr-refund-after-punish-time": scenario_xmr_refund_after_punish_time,
    "xmr-maker-never-funds-late-refund": scenario_xmr_maker_never_funds_late_refund,
    "xmr-maker-claim-without-authorization": scenario_xmr_maker_claim_without_authorization,
    "xmr-maker-early-punish": scenario_xmr_maker_early_punish,
    "xmr-unfunded-punish": scenario_xmr_unfunded_punish,
    "xmr-taker-cheats": scenario_xmr_taker_cheats,
    "xmr-shared-address-dust": scenario_xmr_shared_address_dust,
    "mixed-three-pair": scenario_mixed_three_pair,
    "xmr-taker-cli": through_taker_cli(scenario_xmr_happy),
}


ZEC_SCENARIOS = {
    "zec-happy": scenario_zec_happy,
    "zec-slow-funding": scenario_zec_slow_funding,
    "zec-kill-maker-claim": scenario_zec_kill_maker_claim,
    "zec-maker-claim-collision": scenario_zec_maker_claim_collision,
    "zec-activate-after-expiry": scenario_zec_activate_after_expiry,
    "zec-claim-at-one-confirmation": scenario_zec_claim_at_one_confirmation,
    "zec-taker-refund": scenario_zec_taker_refund,
    "zec-maker-refund": scenario_zec_maker_refund,
    "zec-concurrent": scenario_zec_concurrent,
    "zec-concurrent-kill-maker": lambda stamp: scenario_zec_concurrent(stamp, kill=True),
    "zec-corrupt-state": scenario_zec_corrupt_state,
    "zec-concurrent-staggered": scenario_zec_concurrent_staggered,
    "zec-claim-collision": scenario_zec_claim_collision,
    "zec-early-lock": scenario_zec_early_lock,
    "zec-early-refund": scenario_zec_early_refund,
    "zec-offline-after-lock": scenario_zec_offline_after_lock,
    "zec-offline-after-second-lock": lambda stamp: scenario_zec_offline_after_lock(stamp, "both legs locked"),
    "zec-offline-after-claim": lambda stamp: scenario_zec_offline_after_lock(stamp, "claim sent"),
    "zec-taker-refund-offline": lambda stamp: scenario_zec_taker_refund(stamp, cut=True),
    "zec-outage-before-take": scenario_zec_outage_before_take,
    "zec-refund-then-maker-lock": scenario_zec_refund_then_maker_lock,
    "zec-maker-early-claim": scenario_zec_maker_early_claim,
    "zec-replay": scenario_zec_replay,
    "zec-wrong-inputs": scenario_zec_wrong_inputs,
    "zec-restart-taker": lambda stamp: scenario_zec_restart(stamp, "taker"),
    "zec-restart-maker": lambda stamp: scenario_zec_restart(stamp, "maker"),
    "zec-kill-taker": lambda stamp: scenario_zec_kill_walk(stamp, "taker"),
    "zec-kill-maker": lambda stamp: scenario_zec_kill_walk(stamp, "maker"),
    "zec-survivor": scenario_zec_survivor,
    "zec-regenerated-config": scenario_zec_regenerated_config,
    "zec-tampered-config": scenario_zec_tampered_config,
    "zec-balance-refusal": scenario_zec_balance_refusal,
    "zec-bitcoin-down": scenario_zec_bitcoin_down,
    "zec-taker-cli": through_taker_cli(scenario_zec_happy),
    "zec-dynamic-happy": through_taker_cli(scenario_zec_dynamic_happy),
    "zec-taker-cli-refund": zec_refunded_through(through_taker_cli, scenario_zec_taker_refund),
    "zec-maker-cli-refund": scenario_zec_maker_cli_refund,
    "zec-maker-cli-claim": scenario_zec_maker_cli_claim,
    "zec-kill-maker-refund": lambda stamp: scenario_zec_maker_refund(stamp, kill_role="maker"),
    "zec-kill-taker-refund": lambda stamp: scenario_zec_maker_refund(stamp, kill_role="taker"),
}


SCENARIOS = {
    "happy": scenario_happy,
    "replay": scenario_replay,
    "wrong-inputs": scenario_wrong_inputs,
    "restart-taker": lambda stamp: scenario_restart(stamp, "taker"),
    "restart-maker": lambda stamp: scenario_restart(stamp, "maker"),
    "kill-taker": lambda stamp: scenario_kill_walk(stamp, "taker"),
    "kill-maker": lambda stamp: scenario_kill_walk(stamp, "maker"),
    "taker-cli": scenario_taker_cli,
    "taker-cli-refund": through_taker_cli(scenario_taker_refund),
    "survivor": scenario_survivor,
    "late-claim-confirms": scenario_late_claim_confirms,
    "late-claim-unmined": scenario_late_claim_unmined,
    "claim-send-fails": scenario_claim_send_fails,
    "concurrent": scenario_concurrent,
    "concurrent-kill-maker": lambda stamp: scenario_concurrent(stamp, kill=True),
    "mixed-pair": scenario_mixed_pair,
    "early-lock": scenario_early_lock,
    "offline-after-lock": scenario_offline_after_lock,
    "offline-after-second-lock": lambda stamp: scenario_offline_after_lock(stamp, "both legs locked"),
    "offline-after-claim": lambda stamp: scenario_offline_after_lock(stamp, "claim sent"),
    "taker-refund-offline": lambda stamp: scenario_taker_refund(stamp, cut=True),
    "outage-before-take": scenario_outage_before_take,
    "taker-refund": scenario_taker_refund,
    "maker-refund": scenario_maker_refund,
    "refund-then-maker-lock": scenario_refund_admitted_then_maker_lock,
    "regenerated-config": scenario_regenerated_config,
    "tampered-config": scenario_tampered_config,
    "zebra-down": scenario_zebra_down,
    "maker-cli": scenario_maker_cli,
    "maker-price-module": scenario_maker_price_module,
    "maker-price-module-stale": scenario_maker_price_module_stale,
    "maker-cli-refund": scenario_maker_cli_refund,
}

# The custody-credit scenarios (TM-0032), defined with their helpers above.
SCENARIOS.update(CUSTODY_CREDIT_SCENARIOS["SCENARIOS"])
ZEC_SCENARIOS.update(CUSTODY_CREDIT_SCENARIOS["ZEC_SCENARIOS"])
XMR_SCENARIOS.update(CUSTODY_CREDIT_SCENARIOS["XMR_SCENARIOS"])


def heartbeat_status() -> dict | None:
    """The heartbeat's status file when it is present and at most two ticks old
    (the service writes it every tick; LEZ_HEARTBEAT_SECONDS in runtime.env)."""
    status_file = RUNTIME / "heartbeat" / "status.json"
    try:
        status = json.loads(status_file.read_text())
        interval = int(next((line.split("=", 1)[1] for line in (RUNTIME / "runtime.env").read_text().splitlines()
                             if line.startswith("LEZ_HEARTBEAT_SECONDS=")), "20") or 20)
        if interval <= 0 or time.time() - int(status.get("at_unix", 0)) > 2 * interval + 15:
            return None
    except (OSError, ValueError, StopIteration, AttributeError, TypeError):
        return None
    return status


def heartbeat_verdict() -> tuple[bool, int, int] | None:
    """(stalled, seconds since finality moved, finalized height) from a fresh
    heartbeat status (heartbeat_status)."""
    status = heartbeat_status()
    if status is None:
        return None
    return bool(status.get("stalled")), int(status.get("finality_flat_seconds", 0)), int(status.get("finalized") or 0)


def preflight() -> None:
    """The standing LEZ indexer stops serving historical reads once its state
    breakpoints lag (the Maker's sidecar then reports `unavailable` and never
    funds); repair-indexer.sh checks and re-indexes when needed."""
    log("preflight: indexer historical reads")
    # The repair restarts the indexer when its historical reads fail; a run that
    # shares the stack with another suite must only check (and fail honestly).
    check_only = ["--check"] if os.environ.get("LEZ_E2E_INDEXER_CHECK_ONLY") == "1" else []
    result = subprocess.run(["bash", str(DEPLOY_ROOT / "scripts" / "repair-indexer.sh"), *check_only],
                            capture_output=True, text=True, check=False, cwd=DEPLOY_ROOT, stdin=subprocess.DEVNULL)
    if result.returncode != 0:
        raise Failure(f"repair-indexer.sh failed: {result.stdout[-300:]} {result.stderr[-300:]}")
    for line in result.stdout.strip().splitlines()[-2:]:
        log(f"  {line}")
    # LEZ finality must be moving: bedrock has frozen after a restart (its
    # wallet never came back), leaving the sequencer producing blocks nobody
    # finalizes. Every sidecar observation then sees the same clock forever.
    # Finality arrives from bedrock in bursts: a day-old bedrock pauses its
    # finality for minutes and then catches up in one step, so a short sample
    # can show no progress on a chain the swaps still complete on; a frozen
    # chain shows none at all.
    # The burst behaviour above means the sample window is a judgement call, so
    # it is configurable: a chain whose bedrock pauses for longer than the
    # default needs a longer look before it is called frozen.
    # On a chain whose finality only moves while swaps are running, this check
    # gates the very traffic that would satisfy it. The comment above already
    # notes swaps complete on chains that sample as frozen, so the check can be
    # waived deliberately; the scenario then proves the chain for itself.
    if os.environ.get("LEZ_E2E_SKIP_FINALITY_PREFLIGHT") == "1":
        log("preflight: LEZ finality check waived by request")
        return
    # The finality heartbeat (deploy/README.md, Part C) already watches this
    # chain when it runs: its status file says whether finality is flat right
    # now and when it last moved, so a fresh status answers in one read. The
    # sample below stays as the fallback when the service is off or stale.
    verdict = heartbeat_verdict()
    if verdict is not None:
        stalled, flat_seconds, finalized = verdict
        if stalled:
            raise Failure(f"the finality heartbeat declares a stall: finalized {finalized} flat for {flat_seconds} s "
                          "while the sequencer advances; recreate the LEZ chain (see project notes) before running swaps")
        log(f"preflight: the finality heartbeat saw finality move {flat_seconds} s ago (finalized {finalized})")
        return
    window = int(os.environ.get("LEZ_E2E_FINALITY_WINDOW_SECONDS", "300"))
    log(f"preflight: LEZ finality advancing (window {window} s)")
    first = lez_finalized_height()
    started = time.time()
    while time.time() < started + window:
        time.sleep(10)
        second = lez_finalized_height()
        if second > first:
            log(f"  indexer finalized {first} → {second} in {round(time.time() - started)} s")
            return
    raise Failure(f"LEZ finalized height stuck at {first} for {window} s: bedrock or the indexer is not advancing; "
                  "recreate the LEZ chain (see project notes) before running swaps")


def lez_finalized_height() -> int:
    """The indexer's last finalized L2 block, read through the Taker's loopback forwarder."""
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "getLastFinalizedBlockId", "params": []})
    result = subprocess.run(node_command("taker", ["curl", "-sf", "-m", "10",
                             "-H", "content-type: application/json", "--data", body, "http://127.0.0.1:8779/"]),
                            capture_output=True, text=True, check=False)
    try:
        return int(json.loads(result.stdout)["result"])
    except (ValueError, KeyError, TypeError) as error:
        raise Failure(f"indexer height unreadable: {result.stdout[:120]} {result.stderr[:120]}") from error


# ---- a failed test's Node logs (regress.sh: node-e2e.py node-logs --out <dir>) ----------
# The next test's reset or a new chain recreates the Node containers, and with
# them the line that explains a failure; regress.sh calls this before that,
# for a try that did not pass. Logs and the health answer only: no state
# directory, database, cookie, capability file or runtime/ file is read.
NODE_LOG_LINES = 20_000
# Basecamp prints every Delivery message it receives, ~23 KB a line: dropped and counted.
DELIVERY_DUMP = "DeliveryModuleImpl::event_callback message:"
# What the repository's gitleaks rules look for: a private key block, and a
# value assigned to a key-, token-, secret- or password-like name.
SECRET_PATTERNS = (
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\Z)", re.S),
    re.compile(r"(?i)\b(authorization[\"']?\s*[:=]\s*[\"']?(?:basic|bearer)\s+)([A-Za-z0-9+/=._~-]{8,})"),
    re.compile(r"(?i)((?:key|token|secret|passw(?:or)?d|auth|credential|cookie|capability|mnemonic|seed)[\w.-]{0,40}"
               r"[\"']?\s*[:=]\s*[\"']?)([A-Za-z0-9+/=_~-]{16,})"),
)


def redact(text: str) -> tuple[str, int]:
    """The text with every match of SECRET_PATTERNS replaced, and the count."""
    total = 0
    text, n = SECRET_PATTERNS[0].subn("[REDACTED PRIVATE KEY]", text)
    total += n
    for pattern in SECRET_PATTERNS[1:]:
        text, n = pattern.subn(lambda m: m.group(1) + "[REDACTED]", text)
        total += n
    return text, total


def bounded_lines(text: str, limit: int = NODE_LOG_LINES) -> tuple[str, int]:
    """The last `limit` lines of `text` without the Delivery dumps, and how many dumps were dropped."""
    lines = text.splitlines()
    kept = [line for line in lines if DELIVERY_DUMP not in line]
    return "".join(f"{line}\n" for line in kept[-limit:]), len(lines) - len(kept)


def withdraw_open_offers(stamp: str) -> list[str]:
    """Withdraws every active offer on this lane's Maker Node through
    `maker_offer_withdraw`, the owner RPC the Maker desk's Withdraw calls, and
    returns their ids. Offers are not tied to a chain and outlive both
    reset-swaps.sh and up.sh --fresh-lez (they end at their lifetime), so a
    recorded desk journey (ui-e2e.sh --record) starts from none: leftover rows
    pushed the Maker desk's own row out of view (2026-11-20)."""
    withdrawn = []
    for n, record in enumerate(call("maker", "maker_offer_list", {"states": ["active"]}), 1):
        offer_id = record["offer"]["id"]
        call("maker", "maker_offer_withdraw", {"request_id": f"ui-record-withdraw-{stamp}-{n}",
                                               "offer_id": offer_id, "expected_revision": record["revision"]})
        withdrawn.append(offer_id)
    return withdrawn


def keep_node_logs(directory: pathlib.Path) -> list[str]:
    """Saves both Nodes' logs and health answers into `directory`; returns one note per file."""
    directory.mkdir(parents=True, exist_ok=True)
    notes = []

    def save(name: str, text: str) -> None:
        text, dropped = bounded_lines(text)
        text, redacted = redact(text)
        (directory / name).write_text(text)
        notes.append(f"{name}: {text.count(chr(10))} lines, {dropped} Delivery dumps dropped, {redacted} redacted")

    def run_text(argv: list[str]) -> str:
        try:
            done = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False,
                                  stdin=subprocess.DEVNULL, timeout=120)
        except (OSError, subprocess.TimeoutExpired) as error:
            return f"# {argv[:3]}: {error}\n"
        return done.stdout.decode(errors="replace")

    for role in ("maker", "taker"):
        container = NODES[role][0]
        if NATIVE_RUN_ROOT:
            save(f"{role}-node.log", run_text(["tail", "-n", str(NODE_LOG_LINES), NATIVE_FILES[role]["log"]]))
        else:
            # every life of the container (a SIGKILL and start keeps its log), stdout and stderr in order
            save(f"{role}-container.log", run_text(["docker", "logs", "-t", "--tail", str(NODE_LOG_LINES), container]))
            # the Node's own stderr file (the launcher's LEZ_NODE_LOG_FILE): its current life only
            save(f"{role}-node.log", run_text(["docker", "exec", container, "tail", "-n", str(NODE_LOG_LINES),
                                               f"/run/lez/{role}/node.log"]))
            save(f"{role}-basecamp.log", run_text(
                ["docker", "exec", container, "sh", "-c",
                 'f="$(ls -t /var/lez/basecamp-*-user/logs/basecamp_*.log 2>/dev/null | head -1)"; '
                 '[ -n "$f" ] && echo "# $f" && cat "$f"']))
        method, params = HEALTH[role]
        save(f"{role}-health.json", json.dumps(rpc(role, method, params, timeout=20), indent=2))
    return notes


def run(name: str) -> bool:
    stamp = str(int(time.time()))
    # Ids made from the stamp reach the one LEZ chain the lanes share
    # (zec_take_time_offers does the same): no two lanes may make the same one.
    if os.environ.get("LEZ_LANE", "1") != "1":
        stamp += f"{int(os.environ['LEZ_LANE']):02d}"
    log(f"=== {name} (stamp {stamp})")
    started = time.time()
    summary = {"scenario": name, "pair": ROUTE["pair"], "direction": ROUTE["direction"], "stamp": stamp,
               "timing": timing_profile()}
    if NATIVE_RUN_ROOT:
        summary["nodes"] = {"native_run_root": NATIVE_RUN_ROOT}
    try:
        if NATIVE_RUN_ROOT and name in NATIVE_REFUSED:
            raise Failure(f"{name} cuts a loopback forward or the Chat socket inside a Node container; "
                          f"native Nodes (LEZ_E2E_NATIVE_RUN_ROOT) have none: not run")
        pair = {"Bitcoin": "btc", "Zcash": "zec", "Monero": "xmr"}[ROUTE["pair"]]
        why = release_unavailable(f"node:{pair}:{name}:{ROUTE['direction']}") if RELEASE_BUNDLE else None
        if why:
            raise Failure(f"{name} {ROUTE['direction']} is not run on release images: it {why} "
                          "(deploy/README.md, \"Prebuilt images\"; a devnet from from-scratch.sh runs it)")
        if NATIVE_RUN_ROOT:
            LOG_CLOCK.start()
        for role in ("maker", "taker"):
            wait_healthy(role, timeout=60)
        preflight()
        summary.update({**SCENARIOS, **ZEC_SCENARIOS, **XMR_SCENARIOS}[name](stamp))
        summary["result"] = "passed"
    except Failure as failure:
        summary["result"] = "not_exercised" if isinstance(failure, NotExercised) else "failed"
        summary["error"] = str(failure)
        if isinstance(failure, NotExercised):
            NOT_EXERCISED.append(name)
        log(f"FAILED: {failure}")
    summary["seconds"] = round(time.time() - started)
    out = LANE_RUNTIME / "e2e"
    out.mkdir(parents=True, exist_ok=True)
    suffix = ("" if REVERSE else "-foreign") if ROUTE["pair"] == "Zcash" else ("-lez" if REVERSE else "")
    (out / f"{name}{suffix}.json").write_text(json.dumps(summary, indent=2) + "\n")
    log(f"=== {name}: {summary['result']} in {summary['seconds']}s")
    return summary["result"] == "passed"


def main() -> int:
    global MANUAL_DRIVE
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("scenario", choices=[*SCENARIOS, *ZEC_SCENARIOS, *XMR_SCENARIOS, "zec-wait", "zec-drive", "zec-export", "zec-refund-tail", "zec-step", "zec-publish", "zec-fund", "xmr-fund", "node-logs", "withdraw-offers", "release-unavailable", "all"])
    parser.add_argument("--out", help="node-logs: the directory both Nodes' logs and health answers are saved in")
    parser.add_argument("--swap-id", action="append", default=[],
                        help="zec-drive / zec-export / zec-refund-tail: the swap to act on (zec-drive --until takes several)")
    parser.add_argument("--mine-pending-only", action="store_true",
                        help="zec-drive: mine zebra only for what waits in the mempool, never for depth (refund journeys)")
    parser.add_argument("--until", help="zec-drive: Taker state(s) to reach, '|'-separated")
    parser.add_argument("--until-phase", help="zec-drive: Taker actor phase(s) to reach instead, '|'-separated")
    parser.add_argument("--timeout", type=int, default=2400, help="zec-drive / zec-step: seconds")
    parser.add_argument("--step", choices=ZEC_STEPS, help="zec-step: the host step of a ZEC desk journey")
    parser.add_argument("--swaps", type=int, default=1, help="zec-publish: how many take-time offers")
    parser.add_argument("--add", action="store_true", help="zec-publish: beside the live ones")
    parser.add_argument("--direction", choices=["TakerSellsForeign", "TakerSellsLez"], default=None,
                        help="which side the Taker sells; TakerSellsLez locks LEZ first and claims the foreign coin "
                             "(Bitcoin defaults to TakerSellsForeign, Zcash to TakerSellsLez)")
    parser.add_argument("--pair", choices=["Bitcoin", "Zcash", "Monero"], default="Bitcoin",
                        help="Zcash runs the zec-* scenarios (swaps agreed at take time), in either direction; "
                             "Monero the xmr-* scenarios, the Taker selling LEZ")
    args = parser.parse_args()
    global REVERSE, FOREIGN_UNITS, LEZ_UNITS
    if args.scenario == "release-unavailable":
        # What a release bundle cannot run (regress.sh leaves it out there):
        # one "<test id pattern>\t<why>" per line.
        for pattern, why in RELEASE_UNAVAILABLE:
            print(f"{pattern}\t{why}")
        return 0
    if args.scenario == "node-logs":
        if not args.out:
            parser.error("node-logs needs --out")
        for note in keep_node_logs(pathlib.Path(args.out)):
            log(f"  kept {note}")
        return 0
    if args.scenario == "withdraw-offers":
        try:
            withdrawn = withdraw_open_offers(time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()))
        except Failure as failure:
            log(f"FAILED: {failure}")
            return 1
        log(f"  withdrew {len(withdrawn)} open offer(s) on the Maker Node{': ' + ' '.join(withdrawn) if withdrawn else ''}")
        return 0
    if args.pair == "Monero":
        if (args.direction or "TakerSellsLez") != "TakerSellsLez":
            parser.error("Monero swaps have the Taker sell LEZ only (--direction TakerSellsLez)")
        use_route("Monero", "TakerSellsLez")
        if args.scenario == "xmr-fund":
            # A desk journey's Monero wallets (ui-e2e.sh xmr-happy): the Maker funds the lot.
            try:
                xmr_fund()
            except Failure as failure:
                log(f"FAILED: {failure}")
                return 1
            return 0
        names = list(XMR_SCENARIOS) if args.scenario == "all" else [args.scenario]
        if any(n not in XMR_SCENARIOS for n in names):
            parser.error(f"with --pair Monero choose from {sorted(XMR_SCENARIOS)}")
    elif args.pair == "Zcash":
        ROUTE.update({"pair": "Zcash", "direction": args.direction or "TakerSellsLez"})
        REVERSE = ROUTE["direction"] == "TakerSellsLez"
        FOREIGN_UNITS, LEZ_UNITS = ZEC_FOREIGN_UNITS, ZEC_LEZ_UNITS
        if args.scenario in {"zec-wait", "zec-drive"}:
            # zec-wait polls the Nodes (the Taker Node drives its actor); zec-drive
            # is the same wait with a hand drive per poll, for diagnosis only.
            if args.scenario == "zec-drive":
                MANUAL_DRIVE = True
                log("  zec-drive: a hand drive per poll (ZEC_MANUAL_DRIVE); the Taker Node's supervisor drives too")
            if len(args.swap_id) > 1:
                if not args.until or args.until_phase or args.mine_pending_only:
                    parser.error(f"{args.scenario} with several --swap-id takes --until only")
                return 0 if zec_drive_many_tool(args.swap_id, args.until, args.timeout) else 1
            swap_id = args.swap_id[0] if args.swap_id else None
            if not (swap_id and (args.until or args.until_phase)):
                parser.error(f"{args.scenario} needs --swap-id and --until or --until-phase")
            return 0 if zec_drive_tool(swap_id, args.until or "", args.timeout, args.mine_pending_only, args.until_phase) else 1
        args.swap_id = args.swap_id[0] if args.swap_id else None
        if args.scenario == "zec-fund":
            try:
                zec_fund()
            except Failure as failure:
                log(f"FAILED: {failure}")
                return 1
            return 0
        if args.scenario == "zec-publish":
            # A desk journey's take-time corridor: the offers its desk takes.
            try:
                zec_take_time_offers(args.swaps, args.add)
                # the desk journey's offer ids, in order (ui-e2e.sh zec_offer_ids)
                listed = LANE_RUNTIME / "zec" / "take-time-offers"
                listed.parent.mkdir(parents=True, exist_ok=True)
                kept = listed.read_text().splitlines() if args.add and listed.exists() else []
                listed.write_text("".join(f"{o}\n" for o in kept + [c["offer_id"] for c in ZEC_CORRIDORS]))
            except Failure as failure:
                log(f"FAILED: {failure}")
                return 1
            return 0
        if args.scenario == "zec-refund-tail":
            if not args.swap_id:
                parser.error("zec-refund-tail needs --swap-id")
            return 0 if zec_refund_tail_tool(args.swap_id) else 1
        if args.scenario == "zec-step":
            if not (args.swap_id and args.step):
                parser.error("zec-step needs --swap-id and --step")
            return 0 if zec_step_tool(args.swap_id, args.step, args.timeout) else 1
        if args.scenario == "zec-export":
            if not args.swap_id:
                parser.error("zec-export needs --swap-id")
            return 0 if zec_export_tool(args.swap_id) else 1
        names = list(ZEC_SCENARIOS) if args.scenario == "all" else [args.scenario]
        unknown = [n for n in names if n not in ZEC_SCENARIOS]
        if unknown:
            parser.error(f"{unknown[0]} is a Bitcoin scenario; with --pair Zcash choose from {sorted(ZEC_SCENARIOS)}")
    else:
        ROUTE["direction"] = args.direction or "TakerSellsForeign"
        REVERSE = ROUTE["direction"] == "TakerSellsLez"
        names = list(SCENARIOS) if args.scenario == "all" else [args.scenario]
        if any(n in ZEC_SCENARIOS for n in names):
            parser.error("zec-* scenarios need --pair Zcash")
        if any(n in XMR_SCENARIOS for n in names):
            parser.error("xmr-* scenarios need --pair Monero")
    for name in names:
        if not run(name):
            return NOT_EXERCISED_EXIT if name in NOT_EXERCISED else 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
