#!/usr/bin/env bash
# Mock: emits a pre-init `control_cancel_request` with no request_id, then
# answers the initialize control_request. Used by the host_tools_dispatch
# integration test to prove the init loop logs its debug record on the SDK
# reader target with its event_name.

set -euo pipefail

printf '%s\n' '{"type":"control_cancel_request"}'

IFS= read -r init_req
init_id=$(printf '%s' "$init_req" | python3 -c 'import sys, json; print(json.load(sys.stdin).get("request_id",""))' 2>/dev/null || echo "")
printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$init_id\",\"response\":{}}}"

# Keep the transport open until the client closes stdin.
IFS= read -r _keep_open || true
