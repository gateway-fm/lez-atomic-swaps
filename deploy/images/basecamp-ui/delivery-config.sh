# shellcheck shell=bash
# delivery-config.sh — sourced by entrypoint.sh. chat_module v0.4.0 creates its
# Delivery node from the JSON file LOGOS_CHAT_DELIVERY_CONFIG_PATH names,
# passed to delivery_module's createNode as it is, in place of the config its
# delivery_preset builds. The stack gives that JSON as LEZ_LOGOS_DELIVERY_CONFIG
# (compose.logos.yaml: the two parties' own Delivery network); this writes it
# to <dir>/delivery-config.json, owner-only, and exports the path for the
# Basecamp it starts, whose modules inherit its environment. Without it,
# nothing is written and chat_module uses its preset.
lez_delivery_config() { # lez_delivery_config <dir>
  [[ -n "${LEZ_LOGOS_DELIVERY_CONFIG:-}" ]] || return 0
  local file="$1/delivery-config.json"
  mkdir -p "$1"
  (umask 077; printf '%s\n' "$LEZ_LOGOS_DELIVERY_CONFIG" > "$file")
  export LOGOS_CHAT_DELIVERY_CONFIG_PATH="$file"
}
