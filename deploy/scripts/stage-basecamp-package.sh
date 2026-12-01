#!/usr/bin/env bash
# stage-basecamp-package.sh — install one Logos package into the basecamp-ui
# image context, laid out as Basecamp's package manager installs it.
#
#   scripts/stage-basecamp-package.sh <package.lgx> <maker|taker|network|zcash> [variant]
#   scripts/stage-basecamp-package.sh <package.lgx> module [variant]
#
# A desk (maker, taker: the role desks; network: the LEZ Network desk; zcash:
# the Zcash Node desk) lands in
# its user directory's plugins/<name>/, a runtime module (lez_core,
# lez_swap_node, chat_module, ...) in the bundle's modules/<name>/, laid out
# as Basecamp 0.4.0's package manager installs it (logos-package-manager
# extractLgxPackage): the variant's files, the package's assets/ beside them,
# its manifest.json (and manifest.sig, when signed) exactly as the package
# carries them, and a `variant` file naming the variant. The package is
# staged as it is: these are the release packages (pin-package-dependencies.sh),
# the same files a user installs with logosctl. Basecamp 0.4.0 checks every
# installed app against its manifest's hashes before it loads anything
# (app/utils/InstalledIntegrity.cpp, lgx_verify_installed_tree): a rewritten
# manifest, or a tree without the assets/ the manifest hashes, is refused as
# "modified or damaged since it was installed" (ADR 0228).
#
# The variant must match the host the bundle will run on. Basecamp refuses a
# foreign one ("installed for variant 'linux-arm64' which is not supported on
# this platform") and then starts without the role modules, so the desks never
# appear and every UI suite fails on a launcher it cannot find. A package that
# carries only the module builder's development variant (`<platform>-dev`) is
# refused: build its lgx-portable output.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

source="${1:?package .lgx}"
kind="${2:?maker, taker, network, zcash or module}"
case "$(uname -m)" in
  x86_64 | amd64) host_variant=linux-amd64 ;;
  *) host_variant=linux-arm64 ;;
esac
variant="${3:-$host_variant}"
command -v jq >/dev/null || { echo "jq is required" >&2; exit 66; }
[[ -f "$source" ]] || { echo "$source is not a package file (.lgx)" >&2; exit 65; }

unpacked="$(mktemp -d)"
trap 'rm -rf "$unpacked"' EXIT
tar -xzf "$source" -C "$unpacked"
manifest="$unpacked/manifest.json"
name="$(jq -r .name "$manifest")"
if ! jq -e --arg v "$variant" '.main[$v] != null and .hashes["variants/" + $v] != null' "$manifest" >/dev/null; then
  echo "$source ($name) has no $variant variant (it provides: $(jq -r '.main | keys | join(", ")' "$manifest"))" >&2
  if jq -e --arg v "$variant" '.main | has($v + "-dev")' "$manifest" >/dev/null; then
    echo "  that is the module builder's development package; build its lgx-portable output" >&2
  fi
  exit 65
fi

case "$kind" in
  maker|taker|network|zcash)
    plugin="lez_atomic_swap_${kind}"
    [[ "$kind" == network ]] && plugin=lez_network
    [[ "$kind" == zcash ]] && plugin=lez_zcash_node
    [[ "$name" == "$plugin" ]] || { echo "$source is $name, not the $kind desk ($plugin)" >&2; exit 65; }
    [[ "$(jq -r .type "$manifest")" == ui_qml ]] || { echo "$source ($name) is not a ui_qml package" >&2; exit 65; }
    user="images/basecamp-ui/assets/${kind}-user"
    rm -rf "$user"
    mkdir -p "$user/modules" "$user/plugins"
    dest="$user/plugins/$name"
    ;;
  module)
    dest="images/basecamp-ui/assets/bundle/modules/$name"
    ;;
  *) echo "kind must be maker, taker, network, zcash or module" >&2; exit 64 ;;
esac
rm -rf "$dest"
mkdir -p "$dest"
cp -R "$unpacked/variants/$variant"/. "$dest"/
[[ ! -d "$unpacked/assets" ]] || { mkdir -p "$dest/assets"; cp -R "$unpacked/assets/." "$dest/assets/"; }
cp "$manifest" "$dest/manifest.json"
[[ ! -f "$unpacked/manifest.sig" ]] || cp "$unpacked/manifest.sig" "$dest/manifest.sig"
printf '%s\n' "$variant" > "$dest/variant"
chmod -R u+w "$dest"
echo "staged $name $(jq -r .version "$manifest") ($variant) -> $dest"
