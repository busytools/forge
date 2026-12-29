#!/usr/bin/env bash
# Mock: sends a `host_tool_call` control_request BEFORE answering the
# initialize control_request, waits for the provider's start marker, cancels
# that call during init, and only then answers initialize. Used by the
# host_tools_dispatch integration test to prove the init handshake does not
# block on an interleaved control_request and that a cancel during init
# aborts its dispatch task.

set -euo pipefail

IFS= read -r init_req
init_id=$(printf '%s' "$init_req" | python3 -c 'import sys, json; print(json.load(sys.stdin).get("request_id",""))' 2>/dev/null || echo "")

printf '%s\n' '{"type":"control_request","request_id":"req_init_slow","request":{"subtype":"host_tool_call","name":"slow__wait","input":{},"tool_use_id":"toolu_init_1"}}'

if [[ -n "${FORGE_TEST_PROVIDER_STARTED:-}" ]]; then
    for _ in {1..500}; do
        [[ -f "$FORGE_TEST_PROVIDER_STARTED" ]] && break
        sleep 0.01
    done
fi

printf '%s\n' '{"type":"control_cancel_request","request_id":"req_init_slow"}'
printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$init_id\",\"response\":{}}}"

# Keep the transport open until the client closes stdin.
IFS= read -r _keep_open || true
