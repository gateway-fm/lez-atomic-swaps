#!/bin/bash
# lez-network-run: the Bedrock node as the Logos blockchain_module in a
# headless logoscore. The daemon loads the module, the module's start() runs the
# node with LEZ_NETWORK_NODE_CONFIG and LEZ_NETWORK_NODE_DEPLOYMENT (its chain in
# ./state under the working directory), and the daemon is this container's
# main process. On SIGINT or SIGTERM the module's stop() shuts the node down
# before the daemon goes.
set -euo pipefail
L=/opt/logoscore/AppRun
config="${LEZ_NETWORK_NODE_CONFIG:?LEZ_NETWORK_NODE_CONFIG names the node settings}"
deployment="${LEZ_NETWORK_NODE_DEPLOYMENT:?LEZ_NETWORK_NODE_DEPLOYMENT names the deployment settings}"

"$L" daemon --modules-dir /opt/lez-modules --persistence-path "${TMPDIR:-/tmp}/logoscore" &
daemon=$!
stop() {
  echo "lez-network: stopping the node" >&2
  "$L" call blockchain_module stop >/dev/null 2>&1 || true
  kill -INT "$daemon" 2>/dev/null || true
  wait "$daemon" 2>/dev/null || true
  exit 0
}
trap stop INT TERM

out=""
for _ in $(seq 1 60); do
  out="$("$L" load-module blockchain_module 2>&1 || true)"
  [[ "$out" == *'"status":"ok"'* ]] && break
  sleep 1
done
[[ "$out" == *'"status":"ok"'* ]] || { echo "lez-network: blockchain_module did not load: $out" >&2; exit 2; }
echo "lez-network: blockchain_module $(jq -r '.version // "?"' <<<"$out" 2>/dev/null) loaded" >&2
out="$("$L" call blockchain_module start "str:$config" "str:$deployment" 2>&1 || true)"
jq -e '.status == "ok" and .result.success == true' <<<"$out" >/dev/null 2>&1 ||
  { echo "lez-network: the node did not start: $out" >&2; kill -INT "$daemon"; exit 2; }
echo "lez-network: node started (settings $config, deployment $deployment)" >&2
wait "$daemon"
