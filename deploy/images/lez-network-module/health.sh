#!/bin/bash
# Healthy when the Bedrock node's HTTP API on ${1:-18080} answers
# GET /cryptarchia/info with 200: the node has no health route, and its
# consensus state answering is the sign that it runs (LEZ's own Bedrock
# container is probed the same way). The Host header is the name the stack
# calls the node by; the node refuses any other (gen-config.sh, allowed_hosts).
exec 3<>"/dev/tcp/127.0.0.1/${1:-18080}" || exit 1
printf 'GET /cryptarchia/info HTTP/1.1\r\nHost: bedrock\r\nConnection: close\r\n\r\n' >&3
timeout 4 head -n 1 <&3 | grep -q '^HTTP/1\.[01] 200'
