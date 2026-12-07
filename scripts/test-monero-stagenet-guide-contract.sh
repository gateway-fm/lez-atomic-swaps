#!/usr/bin/env bash
# The Monero Stagenet guide can be followed as written on either route: what
# the routes and the coins section use is made before the route choice, the
# coins commands reach the chosen route's wallet-rpc, both architectures'
# archive paths are shown, the verifier's inputs and tools are named, and the
# removal names every Docker object the guide creates. No network calls.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

readonly guide="docs/monero-stagenet-guide.md"
readonly verifier="scripts/verify-monero-release.sh"

fail() {
  echo "Monero Stagenet guide contract failed: $*" >&2
  exit 1
}

[[ -s "$guide" ]] || fail "missing non-empty $guide"
[[ -s "$verifier" ]] || fail "missing non-empty $verifier"

python3 -I - "$guide" "$verifier" <<'PY' || fail "see the lines above"
import re
import sys

guide_path, verifier_path = sys.argv[1], sys.argv[2]
guide = open(guide_path, encoding="utf-8").read()
verifier = open(verifier_path, encoding="utf-8").read()
errors = []


def section(title):
    """The text of the `## title` section, up to the next `## ` heading."""
    match = re.search(r"^## " + re.escape(title) + r"\n(.*?)(?=^## |\Z)", guide, re.S | re.M)
    if match is None:
        errors.append(f"missing section '## {title}'")
        return ""
    return match.group(1)


def shell(text):
    """The commands of the ```sh blocks of a text."""
    return "\n".join(re.findall(r"```sh\n(.*?)```", text, re.S))


def offset(title):
    match = re.search(r"^## " + re.escape(title) + r"\n", guide, re.M)
    return match.start() if match else -1


shared = shell(section("Shared setup"))
route1 = section("Route 1: a self-hosted monerod")
route2 = section("Route 2: a public node")
coins = section("Stagenet coins")
routes = {"route 1": route1, "route 2": route2}
route_offsets = [o for o in (offset("Route 1: a self-hosted monerod"), offset("Route 2: a public node")) if o >= 0]
if not route_offsets or not 0 <= offset("Shared setup") < min(route_offsets):
    errors.append("the shared setup must come before the route choice")

# 1, 2: what both routes and the coins section read is made once, before them.
shared_files = ("wallet-rpc.pass", "wallet.pass", "wallet.login", "wallet.curlrc")
for name in shared_files:
    if not re.search(r">\s*" + re.escape(name) + r"\b", shared):
        errors.append(f"the shared setup does not create {name}")
network = re.search(r"docker network create (\S+)", shared)
if network is None:
    errors.append("the shared setup does not create the Docker network")
for label, text in list(routes.items()) + [("the coins section", coins)]:
    commands = shell(text)
    for name in shared_files:
        if re.search(r">\s*" + re.escape(name) + r"\b", commands):
            errors.append(f"{label} creates {name}, which the shared setup makes for either route")
    if "docker network create" in commands:
        errors.append(f"{label} creates the Docker network, which the shared setup makes")
    if network is not None:
        for used in re.findall(r"--network (\S+)", commands):
            if used != network.group(1):
                errors.append(f"{label} uses network {used}, the shared setup creates {network.group(1)}")
    for read in set(re.findall(r"\$\(cat ([\w.-]+)\)", commands)) | set(re.findall(r"-K ([\w.-]+)", commands)):
        made_here = re.search(r"(>\s*|tee )" + re.escape(read) + r"\b", commands)
        if read not in shared_files and not made_here:
            errors.append(f"{label} reads {read}, which neither it nor the shared setup creates")
section_text = section("Shared setup")
for name in ("wallet-rpc.pass", "wallet.pass"):
    if f"`{name}`" not in section_text:
        errors.append(f"the shared setup does not say what {name} is for")
if "authenticates RPC" not in section_text or "protects the wallet file" not in section_text:
    errors.append("the shared setup does not say which password authenticates RPC and which protects the wallet file")

# 3: the coins commands reach the chosen route's wallet-rpc.
for label, text in routes.items():
    commands = shell(text)
    port = re.search(r"^WALLET_PORT=(\d+)$", commands, re.M)
    if port is None:
        errors.append(f"{label} does not set WALLET_PORT")
        continue
    mapped = re.findall(r"-p 127\.0\.0\.1:(\d+):38083\b", commands)
    if mapped[:1] != [port.group(1)]:
        errors.append(f"{label} sets WALLET_PORT={port.group(1)} but maps its wallet-rpc to {mapped}")
coin_commands = shell(coins)
if "$WALLET_PORT" not in coin_commands:
    errors.append("the coins commands do not use WALLET_PORT")
for hard in re.findall(r"127\.0\.0\.1:\d+/json_rpc", coin_commands):
    errors.append(f"the coins commands hard-code a wallet port: {hard}")
if "create_wallet" not in coin_commands or "wallet.pass" not in coin_commands:
    errors.append("the coins section no longer creates the funding wallet with wallet.pass")
# A wallet-rpc answers only after a few seconds; each route waits for it.
for label, text in routes.items():
    if not re.search(r"until curl [^\n]*get_version", shell(text)):
        errors.append(f"{label} does not wait for its wallet-rpc before using it")

# 4: both architectures' archive and its directory.
for literal in (
    "monero-linux-x64-v0.18.5.1.tar.bz2",
    "monero-linux-armv8-v0.18.5.1.tar.bz2",
    "monero-x86_64-linux-gnu-v0.18.5.1/monerod",
    "monero-x86_64-linux-gnu-v0.18.5.1/monero-wallet-rpc",
    "monero-aarch64-linux-gnu-v0.18.5.1/monerod",
):
    if literal not in guide:
        errors.append(f"the guide does not show {literal}")
image = shell(section("The image"))
for line in image.splitlines():
    if line.startswith("cp ") and re.search(r"monero-(aarch64|x86_64)-linux-gnu", line):
        errors.append(f"the image's copy command names one architecture only: {line}")

# 5: the verifier's inputs, runtime, tools and an invocation.
release = section("The pinned release")
for variable in sorted(set(re.findall(r'^: "\$\{(\w+):\?', verifier, re.M))):
    if variable not in release:
        errors.append(f"the guide does not name the verifier's required {variable}")
    if not re.search(variable + r'=\S+ \\\n', shell(release)):
        errors.append(f"the guide's verifier invocation does not set {variable}")
if not re.search(r"scripts/verify-monero-release\.sh", shell(release)):
    errors.append("the guide shows no invocation of the verifier")
if "absolute" not in release or "must not exist yet" not in release:
    errors.append("the guide does not say the verifier's paths are absolute and new")
if "Linux" not in release or "stat -c" not in release:
    errors.append("the guide does not state the verifier's Linux runtime")
tools = re.search(r"^required_commands=\((.*?)\)$", verifier, re.M)
if tools is None:
    errors.append("the verifier no longer lists its tools in required_commands")
else:
    for tool in tools.group(1).split():
        if f"`{tool}`" not in release:
            errors.append(f"the guide does not name the verifier's tool {tool}")

# The removal names every container, volume and network the guide creates.
removal = shell(section("Stopping and removing"))
everything = shell(guide)
created = set(re.findall(r"--name (lez-m4-stagenet-[\w-]+)", everything))
created |= {v for v in re.findall(r"-v (lez-m4-stagenet[\w-]*):", everything)}
created |= set(re.findall(r"docker network create (\S+)", everything))
created |= set(re.findall(r"docker volume create (\S+)", everything))
for name in sorted(created):
    if not re.search(r"(?<![\w-])" + re.escape(name) + r"(?![\w-])", removal):
        errors.append(f"the removal does not name {name}")

for error in errors:
    print(error, file=sys.stderr)
sys.exit(1 if errors else 0)
PY

rg -Fq "./scripts/test-monero-stagenet-guide-contract.sh" scripts/run-ci-quality-gates.sh \
  || fail "CI quality gates do not run the Monero Stagenet guide contract"

echo "Monero Stagenet guide contract passed without public network calls"
