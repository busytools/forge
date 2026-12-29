#!/usr/bin/env bash
# Mock: captures the initialize request (so a test can assert its `hostTools`
# declaration), then drives four sequential `host_tool_call` control requests
# and logs each control_response the client writes back. Used by the
# host_tools_dispatch integration test.

set -euo pipefail

printf '%s\n' '{"type":"system","subtype":"init","session_id":"mock-host-tool-001","cwd":"/tmp","tools":["Edit","echo__text","echo__image"],"mcp_servers":[],"model":"claude-opus-4-5","permissionMode":"default","apiKeySource":"ANTHROPIC_API_KEY"}'

IFS= read -r init_req
if [[ -n "${FORGE_TEST_INIT_CAPTURE:-}" ]]; then
    printf '%s' "$init_req" > "$FORGE_TEST_INIT_CAPTURE"
fi
init_id=$(printf '%s' "$init_req" | python3 -c 'import sys, json; print(json.load(sys.stdin).get("request_id",""))' 2>/dev/null || echo "")
printf '%s\n' "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$init_id\",\"response\":{}}}"

IFS= read -r _user

send_call() {
    local request_id="$1"
    local request_json="$2"
    printf '%s\n' "{\"type\":\"control_request\",\"request_id\":\"$request_id\",\"request\":$request_json}"
    IFS= read -r ctrl_resp
    if [[ -n "${FORGE_TEST_RESPONSE_LOG:-}" ]]; then
        printf '%s\n' "$ctrl_resp" >> "$FORGE_TEST_RESPONSE_LOG"
    fi
}

send_call "req_host_text" '{"subtype":"host_tool_call","name":"echo__text","input":{"message":"hi"},"tool_use_id":"toolu_host_1"}'
send_call "req_host_image" '{"subtype":"host_tool_call","name":"echo__image","input":{"mime":"image/png"},"tool_use_id":"toolu_host_2"}'
send_call "req_host_unknown" '{"subtype":"host_tool_call","name":"not__declared","input":{},"tool_use_id":"toolu_host_3"}'
send_call "req_host_error" '{"subtype":"host_tool_call","name":"fails__always","input":{"reason":"boom"},"tool_use_id":"toolu_host_4"}'

printf '%s\n' '{"type":"assistant","message":{"id":"msg_host_ok","role":"assistant","model":"claude-opus-4-5","content":[{"type":"text","text":"host tool calls done"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":5,"output_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}},"session_id":"mock-host-tool-001","parent_tool_use_id":null}'
printf '%s\n' '{"type":"result","subtype":"success","duration_ms":50,"duration_api_ms":40,"is_error":false,"num_turns":1,"session_id":"mock-host-tool-001","total_cost_usd":0.0001,"usage":{"input_tokens":5,"output_tokens":3,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}'
