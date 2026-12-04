#!/usr/bin/env bash
# fetch-chat-module.sh — Logos's released chat_module, the Chat the desks are
# built against, for the release set the catalog's packages are pinned in.
#
#   scripts/fetch-chat-module.sh --out <file.lgx> [--from <chat_module-0.4.0.lgx>]
#   scripts/fetch-chat-module.sh --print <version|source-sha256>
#
# The desks are built against the Chat release apps/basecamp/flake.lock pins
# (logos-chat-module v0.4.0). Its released package declares its Delivery with
# a version (`delivery_module >=0.4.0`), so an installer plans one Delivery
# for Chat and the desks together: the bare `delivery_module` of chat_module
# 0.2.2 that planned two (issue #147) is gone, and with it the catalog's own
# cut of Chat. The catalog publishes no Chat: an install takes Chat and
# Delivery from the official catalog at the versions the desks require.
#
# This takes the official release asset (or --from, a copy of it), checks it
# against its pinned sha256 and its manifest (chat_module at the version the
# flake pins, its delivery_module required with a version), and writes it
# unchanged. pin-package-dependencies.sh reads the desks' requirements from it:
# `~<version>` of Chat, and of Delivery the requirement Chat declares.
set -euo pipefail

readonly CHAT_MODULE_VERSION=0.4.0
readonly CHAT_MODULE_SHA256=d572864f7640792ccda4feb46d11f5e166bc39bfdc8c3301014478ebdea54241
readonly CHAT_MODULE_URL="https://github.com/logos-co/logos-modules-release/releases/download/chat_module-v$CHAT_MODULE_VERSION/chat_module-$CHAT_MODULE_VERSION.lgx"
FLAKE_LOCK="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)/apps/basecamp/flake.lock"
readonly FLAKE_LOCK

out="" from=""
while (($#)); do
  case "$1" in
    --out) out="${2:?}"; shift 2 ;;
    --from) from="${2:?}"; shift 2 ;;
    --print)
      case "${2:-}" in
        version) echo "$CHAT_MODULE_VERSION" ;;
        source-sha256) echo "$CHAT_MODULE_SHA256" ;;
        *) echo "--print takes version or source-sha256" >&2; exit 64 ;;
      esac
      exit 0 ;;
    -h|--help) sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 64 ;;
  esac
done
[[ -n "$out" ]] || { echo "usage: $0 --out <file.lgx> [--from <chat_module-$CHAT_MODULE_VERSION.lgx>]" >&2; exit 64; }
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 66; }

sha256() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -c1-64; }

# the Chat the desks are built against
pinned="$(python3 -I -c 'import json, sys; l = json.load(open(sys.argv[1])); print(l["nodes"][l["nodes"][l["root"]]["inputs"]["chat_module"]]["original"].get("ref", ""))' "$FLAKE_LOCK")"
[[ "$pinned" == "v$CHAT_MODULE_VERSION" ]] \
  || { echo "apps/basecamp/flake.lock pins Chat ${pinned:-by no tag}, not v$CHAT_MODULE_VERSION: move CHAT_MODULE_* to that release" >&2; exit 65; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
if [[ -z "$from" ]]; then
  from="$work/chat_module-$CHAT_MODULE_VERSION.lgx"
  curl -fsSL --retry 3 -o "$from" "$CHAT_MODULE_URL"
fi
[[ -f "$from" ]] || { echo "$from is not a file" >&2; exit 65; }
actual="$(sha256 "$from")"
[[ "$actual" == "$CHAT_MODULE_SHA256" ]] \
  || { echo "$from: sha256 $actual, not the chat_module $CHAT_MODULE_VERSION release ($CHAT_MODULE_SHA256)" >&2; exit 65; }

python3 -I - "$from" "$CHAT_MODULE_VERSION" <<'PY'
import json, sys, tarfile

src, version = sys.argv[1:3]
with tarfile.open(src, "r:gz") as t:
    manifest = json.load(t.extractfile("manifest.json"))
deps = manifest.get("dependencies") or []
delivery = [d for d in deps if (d if isinstance(d, str) else d.get("name")) == "delivery_module"]
if manifest.get("name") != "chat_module" or manifest.get("version") != version \
        or len(delivery) != 1 or not isinstance(delivery[0], dict) or not delivery[0].get("version"):
    sys.exit(f"{src}: not chat_module {version} with a versioned delivery_module "
             f"({manifest.get('name')} {manifest.get('version')}, dependencies {deps})")
print(f"chat_module {version} ({', '.join(sorted(manifest['main']))}; "
      f"delivery_module {delivery[0]['version']}; root {manifest['hashes']['root']})")
PY
mkdir -p "$(dirname "$out")"
install -m 0644 "$from" "$out.part"
mv -f "$out.part" "$out"
echo "sha256 $(sha256 "$out") -> $out"
