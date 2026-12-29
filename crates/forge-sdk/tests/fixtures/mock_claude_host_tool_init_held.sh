#!/usr/bin/env bash
# Mock: sends a held `host_tool_call` control_request BEFORE answering the
# initialize control_request, then answers initialize immediately. The
# provider stays parked until the test opens its gate; the test then reads
# the control_response the client writes back through
# FORGE_TEST_RESPONSE_LOG. Used by the host_tools_dispatch integration test
# to prove the handshake guard disarms on a successful handshake instead of
# aborting a dispatch that started during init.

set -euo pipefail

IFS= read -r init_req
init_id=$(printf '%s' "$init_req" | python3 -c 'import sys, json; print(json.load(sys.stdin).get("request_id",""))' 2>/dev/null || echo "")

printf '%s\n' '{"type":"control_request","request_id":"req_init_held","request":{"subtype":"host_tool_call","name":"slow__held","input":{},"tool_use_id":"toolu_init_held"}}'
printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$init_id\",\"response\":{}}}"

# Log the client's control_response for the held call once the provider's
# gate opens, then keep the transport open until the client closes stdin.
IFS= read -r held_resp || true
if [[ -n "${FORGE_TEST_RESPONSE_LOG:-}" && -n "${held_resp:-}" ]]; then
    printf '%s\n' "$held_resp" >> "$FORGE_TEST_RESPONSE_LOG"
fi

IFS= read -r _keep_open || true
