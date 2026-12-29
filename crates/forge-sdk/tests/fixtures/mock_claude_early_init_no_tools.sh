#!/usr/bin/env bash
# Mock: emits a `system/init` with no `tools` array BEFORE answering the
# initialize control_request, so `Client::spawn` caches the frame instead of
# forwarding it on the event stream, and emits a second `system/init` (still
# without `tools`) after a user message, the way the engine emits init per
# user message. Used by forge-agent's spawn test to prove the host-tool
# surface check reports the early init once and the seeded latch suppresses
# the later init frame.

set -euo pipefail

# 1. Early init message, no `tools` array.
printf '%s\n' '{"type":"system","subtype":"init","session_id":"mock-early-init-001","cwd":"/tmp","mcp_servers":[],"model":"claude-opus-4-5","permissionMode":"default","apiKeySource":"ANTHROPIC_API_KEY"}'

# 2. Read initialize control_request and respond.
IFS= read -r init_req
req_id=$(printf '%s' "$init_req" | python3 -c 'import sys, json; d=json.load(sys.stdin); print(d.get("request_id",""))' 2>/dev/null || echo "")
printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$req_id\",\"response\":{}}}"

# 3. Wait for a user message, then emit a second init frame with no `tools`
#    array (the engine emits init per user message).
IFS= read -r _user || true
printf '%s\n' '{"type":"system","subtype":"init","session_id":"mock-early-init-001","cwd":"/tmp","mcp_servers":[],"model":"claude-opus-4-5","permissionMode":"default","apiKeySource":"ANTHROPIC_API_KEY"}'

# Keep the transport open until the client closes stdin.
IFS= read -r _keep_open || true
