//! End-to-end integration tests over the stdio transport: a real python3 MCP
//! fixture through `McpHost::connect` and `McpHost::launch`, the tool call
//! cancel and timeout paths, and the tools-changed supervisor refetch.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::McpHost;
use crate::host::AbortHandle;

use super::TempDir;
use super::TestHost;
use super::it_support::{stdio_spec, wait_until, wait_within};
use super::{python_program, python_server_command, write_python_server};

/// A stdio server whose initialize reply waits until its peer's marker
/// exists, so two servers only complete their handshakes when dialled
/// concurrently.
pub const BARRIER_STDIO_SERVER: &str = r#"import json
import os
import sys
import time

marker = os.environ["MCP_TEST_BARRIER_MARKER"]
peer = os.environ["MCP_TEST_BARRIER_PEER"]

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        with open(marker, "w") as handle:
            handle.write("ready")
        deadline = time.time() + 6
        while not os.path.exists(peer) and time.time() < deadline:
            time.sleep(0.01)
        sys.stdout.write(
            json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "barrier", "version": "1.0.0"},
                    },
                }
            )
            + "\n"
        )
        sys.stdout.flush()
    elif request_id is not None and method == "tools/list":
        sys.stdout.write(
            json.dumps({"jsonrpc": "2.0", "id": request_id, "result": {"tools": []}}) + "\n"
        )
        sys.stdout.flush()
    elif request_id is not None:
        sys.stdout.write(
            json.dumps({"jsonrpc": "2.0", "id": request_id, "result": {}}) + "\n"
        )
        sys.stdout.flush()
"#;

/// A stdio MCP server whose initialize reply waits until
/// `MCP_TEST_RELEASE_FILE` exists or `MCP_TEST_RELEASE_TIMEOUT_MS` elapses,
/// so a test can hold one dial open while another server settles.
pub const GATED_INITIALIZE_STDIO_SERVER: &str = r#"import json
import os
import sys
import time


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


release = os.environ.get("MCP_TEST_RELEASE_FILE", "")
wait_ms = float(os.environ.get("MCP_TEST_RELEASE_TIMEOUT_MS", "3000"))

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        if release:
            deadline = time.time() + wait_ms / 1000.0
            while not os.path.exists(release) and time.time() < deadline:
                time.sleep(0.01)
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "gated", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": []}})
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A JSON-RPC stdio MCP server (python3) answering the handshake, the tool,
/// prompt and resource lists, and `tools/call` with per-tool behaviour: `fail`
/// returns an `isError` result, `slow` sleeps for `MCP_TEST_DELAY_MS`, and
/// every other tool echoes its arguments as text plus `structuredContent`.
pub const STDIO_SERVER_IT: &str = r#"import json
import os
import re
import sys
import time


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


tools = json.loads(os.environ.get("MCP_TEST_TOOLS", "[]"))
prompts = json.loads(os.environ.get("MCP_TEST_PROMPTS", "[]"))
resources = json.loads(os.environ.get("MCP_TEST_RESOURCES", "[]"))
capabilities = json.loads(
    os.environ.get(
        "MCP_TEST_CAPABILITIES",
        '{"tools": {}, "prompts": {}, "resources": {}}',
    )
)
resource_text = os.environ.get("MCP_TEST_RESOURCE_TEXT", "")
delay_ms = float(os.environ.get("MCP_TEST_DELAY_MS", "0"))
deep_notification = os.environ.get("MCP_TEST_DEEP_NOTIFICATION")

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    if len(line) > 4000:
        # A deep-arguments request would blow Python's recursion limit in
        # json.loads, so match the method on the stable request prefix and the
        # id anywhere in the line instead of parsing the whole frame.
        prefix = line[:400]
        method_match = re.search(r'"method"\s*:\s*"tools/call"', prefix)
        id_match = re.search(r'"id"\s*:\s*(\d+)', line)
        if method_match and id_match:
            brackets = line.count("[")
            send(
                {
                    "jsonrpc": "2.0",
                    "id": int(id_match.group(1)),
                    "result": {
                        "content": [
                            {"type": "text", "text": "deep-ok:{}".format(brackets)}
                        ]
                    },
                }
            )
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": os.environ.get(
                        "MCP_TEST_PROTOCOL_VERSION", "2024-11-05"
                    ),
                    "capabilities": capabilities,
                    "serverInfo": {
                        "name": os.environ.get("MCP_TEST_SERVER_NAME", "mock"),
                        "version": "1.0.0",
                    },
                },
            }
        )
        if deep_notification:
            for _ in range(2):
                sys.stdout.write(
                    '{"jsonrpc":"2.0","method":"notifications/message","params":{"deep":'
                    + "[" * 600
                    + "0"
                    + "]" * 600
                    + "}}\n"
                )
            sys.stdout.flush()
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": tools}})
    elif method == "tools/call":
        params = message.get("params") or {}
        name = params.get("name")
        arguments = params.get("arguments")
        if name == "ack":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {"content": [{"type": "text", "text": "ok"}]},
                }
            )
        elif name == "fail":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "content": [{"type": "text", "text": "boom"}],
                        "isError": True,
                    },
                }
            )
        elif name == "slow":
            if delay_ms > 0:
                try:
                    time.sleep(delay_ms / 1000.0)
                except KeyboardInterrupt:
                    sys.exit(0)
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "content": [{"type": "text", "text": "slow done"}],
                        "structuredContent": arguments or {},
                    },
                }
            )
        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": json.dumps(arguments, sort_keys=True),
                            }
                        ],
                        "structuredContent": arguments,
                    },
                }
            )
    elif method == "prompts/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {"prompts": prompts},
            }
        )
    elif method == "prompts/get":
        params = message.get("params") or {}
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "messages": [
                        {
                            "role": "user",
                            "content": {
                                "type": "text",
                                "text": json.dumps(
                                    params.get("arguments") or {}, sort_keys=True
                                ),
                            },
                        }
                    ]
                },
            }
        )
    elif method == "resources/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {"resources": resources},
            }
        )
    elif method == "resources/read":
        params = message.get("params") or {}
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "contents": [
                        {
                            "uri": params.get("uri", ""),
                            "mimeType": "text/plain",
                            "text": resource_text,
                        }
                    ]
                },
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server whose `tools/call` records a marker line and sleeps for
/// `MCP_TEST_DELAY_MS` before answering, for the cancel and timeout tests.
/// A stdio MCP server that answers the handshake and the connect-time
/// `tools/list`, then ignores later `tools/list` requests while still
/// serving other requests, so a timed-out refresh can prove the client lock
/// was released.
pub const STDIO_HANG_REFRESH_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


tools = [
    {"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}},
]
tools_listed = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "hangmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        if tools_listed:
            continue
        tools_listed = True
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": tools}})
    elif method == "tools/call":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {"content": [{"type": "text", "text": "echoed"}]},
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server advertising resources that answers the handshake and
/// every request except `resources/read`, which it drops without answering.
pub const STDIO_HANG_RESOURCE_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}, "resources": {}},
                    "serverInfo": {"name": "slowresource", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "resources/read":
        continue
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": []}})
    elif method == "resources/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"resources": []}})
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server advertising resources whose connect-time
/// `resources/list` fails with a terminal JSON-RPC error, leaving no memo,
/// and whose later `resources/list` requests are ignored without an answer;
/// `tools/call` still echoes.
pub const STDIO_RESOURCE_LIST_HANG_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


listed_once = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}, "resources": {}},
                    "serverInfo": {"name": "resourcehang", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "tools": [
                        {
                            "name": "echo",
                            "description": "Echo",
                            "inputSchema": {"type": "object"},
                        }
                    ]
                },
            }
        )
    elif method == "resources/list":
        if not listed_once:
            listed_once = True
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "error": {"code": -32601, "message": "Method not found"},
                }
            )
    elif method == "tools/call":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {"content": [{"type": "text", "text": "echoed"}]},
            }
        )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A minimal stdio MCP server that writes its pid to `MCP_TEST_PID_FILE` and
/// answers the handshake and `tools/list`, for host-teardown cleanup checks.
pub const STDIO_PID_SERVER: &str = r#"import json
import os
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


with open(os.environ["MCP_TEST_PID_FILE"], "w") as handle:
    handle.write(str(os.getpid()))

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "pidmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": []}})
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio fixture that records its pid, sends one server-initiated `ping`
/// carrying a megabyte id so the reply overflows the pipe buffer, and then
/// sleeps without reading stdin so the reply write stalls.
pub const STDIO_HUGE_PING_SERVER: &str = r#"import json
import os
import sys
import time

with open(os.environ["MCP_TEST_PID_FILE"], "w") as handle:
    handle.write(str(os.getpid()))

request = {
    "jsonrpc": "2.0",
    "id": "x" * (1024 * 1024),
    "method": "ping",
    "params": {},
}
sys.stdout.write(json.dumps(request) + "\n")
sys.stdout.flush()
time.sleep(60)
"#;

pub const STDIO_SLOW_SERVER: &str = r#"import json
import os
import sys
import time


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


marker = os.environ.get("MCP_TEST_MARKER", "")
delay_ms = float(os.environ.get("MCP_TEST_DELAY_MS", "2000"))

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "slowmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "tools": [
                        {
                            "name": "slow",
                            "description": "Slow tool",
                            "inputSchema": {"type": "object"},
                        }
                    ]
                },
            }
        )
    elif method == "tools/call":
        if marker:
            with open(marker, "a") as handle:
                handle.write("called\n")
        if delay_ms > 0:
            try:
                time.sleep(delay_ms / 1000.0)
            except KeyboardInterrupt:
                sys.exit(0)
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "content": [{"type": "text", "text": "slow done"}],
                },
            }
        )
    elif method == "notifications/cancelled":
        continue
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

/// A stdio MCP server advertising `capabilities.tools.listChanged` whose
/// `tools/list` gains `beta` once the `trigger` tool has run; `trigger` also
/// sends `notifications/tools/list_changed` after its response.
pub const STDIO_TOOLS_CHANGED_SERVER: &str = r#"import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


changed = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {"listChanged": True}},
                    "serverInfo": {"name": "changedmock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        tools = [
            {
                "name": "trigger",
                "description": "Trigger change",
                "inputSchema": {"type": "object"},
            }
        ]
        if changed:
            tools.append(
                {
                    "name": "beta",
                    "description": "Added later",
                    "inputSchema": {"type": "object"},
                }
            )
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": tools}})
    elif method == "tools/call":
        params = message.get("params") or {}
        name = params.get("name")
        if name == "trigger":
            changed = True
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "content": [{"type": "text", "text": "triggered"}]
                    },
                }
            )
            send(
                {
                    "jsonrpc": "2.0",
                    "method": "notifications/tools/list_changed",
                }
            )
        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "content": [{"type": "text", "text": "ok"}]
                    },
                }
            )
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})
"#;

async fn connected_stdio_fixture(label: &str, test: &TestHost) -> (TempDir, McpHost) {
    let temp = TempDir::new(label);
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = json!([
        {
            "name": "echo",
            "description": "Echo tool",
            "inputSchema": {
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"],
            },
            "annotations": {"title": "  Echo   Tool ", "readOnlyHint": true},
        },
        {"name": "fail", "description": "Fail tool", "inputSchema": {"type": "object"}},
    ])
    .to_string();
    let prompts =
        json!([{"name": "greet", "description": "Greet prompt", "arguments": [{"name": "who", "required": true}]}])
            .to_string();
    let resources = json!([
        {
            "name": "notes",
            "uri": "file:///notes.txt",
            "description": "Notes",
            "mimeType": "text/plain",
        }
    ])
    .to_string();
    let capabilities = json!({"tools": {}, "prompts": {}, "resources": {}}).to_string();
    let spec = stdio_spec(
        "srv",
        "project",
        &script,
        &[
            ("MCP_TEST_TOOLS", tools.as_str()),
            ("MCP_TEST_PROMPTS", prompts.as_str()),
            ("MCP_TEST_RESOURCES", resources.as_str()),
            ("MCP_TEST_CAPABILITIES", capabilities.as_str()),
            ("MCP_TEST_RESOURCE_TEXT", "hello resource"),
            ("MCP_TEST_SERVER_NAME", "mock"),
        ],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    (temp, host)
}

#[tokio::test]
async fn stdio_connect_lists_tools_and_calls_tools() {
    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("stdio-tools-it", &test).await;

    let live = host.status_rows_live();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["name"], json!("srv"));
    assert_eq!(live[0]["status"], json!("connected"));
    assert_eq!(live[0]["source"], json!("project"));
    assert_eq!(live[0]["scope"], json!("project"));
    assert_eq!(live[0]["serverInfo"]["name"], json!("mock"));
    assert_eq!(live[0]["serverInfo"]["version"], json!("1.0.0"));
    let row_tools: Vec<&str> = live[0]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(row_tools, vec!["echo", "fail"]);
    assert_eq!(host.status_rows_all(true), live);

    assert_eq!(host.tool_names(), vec!["mcp__srv__echo".to_owned(), "mcp__srv__fail".to_owned()]);
    assert_eq!(host.init_tool_names(), host.tool_names());
    assert_eq!(host.declared_tool_names(), host.tool_names());
    assert!(host.has_tool("mcp__srv__echo"));
    assert!(!host.has_tool("mcp__srv__missing"));

    let display = host.tool_display("mcp__srv__echo").expect("the tool resolves");
    assert_eq!(display.title.as_deref(), Some("Echo Tool"));
    assert_eq!(display.server_display_name, Some(json!("mock")));
    assert_eq!(display.icon_url, None);

    let (eager, deferred) = host.tool_schemas_for_search();
    assert!(eager.is_empty(), "a non-alwaysLoad server defers its tools");
    assert_eq!(deferred.len(), 2);
    assert_eq!(deferred[0]["name"], json!("mcp__srv__echo"));
    assert_eq!(deferred[0]["description"], json!("Echo tool"));
    assert_eq!(
        deferred[0]["input_schema"],
        json!({
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"],
        })
    );
    assert_eq!(deferred[1]["name"], json!("mcp__srv__fail"));
    let schemas = host.tool_schemas();
    assert_eq!(schemas.len(), 2);
    assert_eq!(schemas[0]["name"], json!("mcp__srv__echo"));
    assert_eq!(schemas[1]["name"], json!("mcp__srv__fail"));

    let echoed =
        host.call("srv", "echo", &json!({"text": "hi"}), "toolu-1").await.expect("echo call");
    assert_eq!(echoed["content"][0]["type"], json!("text"));
    let echoed_args: Value =
        serde_json::from_str(echoed["content"][0]["text"].as_str().expect("echo text block"))
            .expect("echo args json");
    assert_eq!(echoed_args, json!({"text": "hi"}));
    assert_eq!(echoed["structuredContent"], json!({"text": "hi"}));

    let failed = host
        .call("srv", "fail", &json!({}), "toolu-2")
        .await
        .expect("an isError result is still a returned result");
    assert_eq!(failed["isError"], json!(true));
    assert_eq!(failed["content"][0]["text"], json!("boom"));
    assert_eq!(crate::support::mcp_error_text(&failed), "boom");
}

#[tokio::test]
async fn stdio_connect_lists_prompts_and_resources() {
    let test = TestHost::new();
    let (temp, host) = connected_stdio_fixture("stdio-prompts-it", &test).await;

    let commands = host.prompt_commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["name"], json!("mcp__srv__greet"));
    assert_eq!(commands[0]["description"], json!("Greet prompt"));
    assert_eq!(commands[0]["argNames"], json!(["who"]));
    assert_eq!(host.prompt_command_names(), vec!["mcp__srv__greet".to_owned()]);
    let resolved = host.prompt_command("mcp__srv__greet").expect("prompt command");
    assert_eq!(resolved.server, "srv");
    assert_eq!(resolved.prompt, "greet");
    assert!(!resolved.is_skill);
    let messages = host.get_prompt("srv", "greet", json!({"who": "Ved"})).await.expect("prompt");
    assert_eq!(messages.len(), 1);
    let prompt_args: Value =
        serde_json::from_str(messages[0]["content"]["text"].as_str().expect("prompt text block"))
            .expect("prompt args json");
    assert_eq!(prompt_args, json!({"who": "Ved"}));

    assert!(host.resources_available());
    assert_eq!(
        host.resource_tool_names(),
        vec![
            "ListMcpResourcesTool".to_owned(),
            "ReadMcpResourceDirTool".to_owned(),
            "ReadMcpResourceTool".to_owned(),
        ]
    );
    let listed = host.list_resources_value(None).await.expect("list resources");
    assert_eq!(
        listed,
        json!([{
            "name": "notes",
            "uri": "file:///notes.txt",
            "description": "Notes",
            "mimeType": "text/plain",
            "server": "srv",
        }])
    );
    assert_eq!(host.list_resources_value(Some("srv")).await.expect("named list"), listed);
    let missing = host.list_resources_value(Some("missing")).await.expect_err("not found");
    assert!(missing.contains("Server \"missing\" not found"), "{missing}");

    let cwd = temp.path();
    let read = host
        .read_resource_value("srv", "file:///notes.txt", cwd, "sess-1")
        .await
        .expect("read resource");
    assert_eq!(
        read,
        json!({
            "contents": [{
                "uri": "file:///notes.txt",
                "mimeType": "text/plain",
                "text": "hello resource",
            }]
        })
    );
    let directory = host.read_resource_dir_value("srv").expect("dir result");
    assert_eq!(
        directory,
        json!({"resources": [], "error": crate::resources::RESOURCE_DIR_DISABLED})
    );
    let directory_missing = host.read_resource_dir_value("ghost").expect_err("not found");
    assert_eq!(directory_missing, "Server \"ghost\" not found. Available servers: srv");
}

#[tokio::test]
async fn launch_gates_ready_refresh_reconnect_and_set_servers() {
    let temp = TempDir::new("stdio-launch-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = json!([{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}])
        .to_string();
    let ready = Arc::new(AtomicBool::new(false));
    let ready_flag = Arc::clone(&ready);
    let test = TestHost::new();
    let spec = stdio_spec(
        "fresh",
        "user",
        &script,
        &[("MCP_TEST_TOOLS", tools.as_str()), ("MCP_TEST_CAPABILITIES", "{\"tools\": {}}")],
    );
    let host = McpHost::launch(test.host(), vec![spec], "ua", Vec::new(), move || {
        ready_flag.store(true, Ordering::SeqCst);
    });
    assert_eq!(host.status_of("fresh"), Some("pending"));
    assert!(!ready.load(Ordering::SeqCst));
    host.begin_startup_connects();
    let pending_wait = wait_within(
        "wait_for_mcp_servers pending",
        host.wait_for_mcp_servers(&json!({"servers": ["fresh"]})),
    )
    .await;
    assert_eq!(pending_wait["ready"], json!(true));
    assert_eq!(pending_wait["connected"], json!(["fresh"]));
    wait_within("launch wait_ready", host.wait_ready()).await;
    assert_eq!(host.status_of("fresh"), Some("connected"));
    assert!(ready.load(Ordering::SeqCst));
    assert_eq!(host.tool_names(), vec!["mcp__fresh__echo".to_owned()]);

    let status = host.wait_for_mcp_servers(&json!({"servers": ["fresh", "ghost"]})).await;
    assert_eq!(status["ready"], json!(false));
    assert_eq!(status["connected"], json!(["fresh"]));
    assert_eq!(status["unknown"], json!(["ghost"]));
    let status = host.wait_for_mcp_servers(&json!({"servers": ["fresh"]})).await;
    assert_eq!(status["ready"], json!(true));
    assert_eq!(status["connected"], json!(["fresh"]));

    let report = host.refresh_mcp_tools(&json!({})).await.expect("refresh tools");
    assert_eq!(
        report,
        json!([{
            "server": "fresh",
            "status": "refreshed",
            "toolCount": 1,
            "added": [],
            "removed": [],
        }])
    );
    let missing =
        host.refresh_mcp_tools(&json!({"server": "ghost"})).await.expect_err("missing server");
    assert_eq!(missing, "Server \"ghost\" not found. Available servers: fresh");

    host.reconnect("fresh", "ua").await.expect("reconnect");
    assert_eq!(host.status_of("fresh"), Some("connected"));
    let echoed = host
        .call("fresh", "echo", &json!({"text": "again"}), "toolu-reconnect")
        .await
        .expect("call after reconnect");
    assert_eq!(echoed["structuredContent"], json!({"text": "again"}));
    assert_eq!(host.reconnect("ghost", "ua").await, Err("Server not found: ghost".to_owned()));

    let dyn_script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let dyn_config = json!({
        "type": "stdio",
        "command": python_program(),
        "args": ["-u", dyn_script.to_string_lossy().into_owned()],
        "env": {
            "MCP_TEST_TOOLS": tools,
            "MCP_TEST_CAPABILITIES": "{\"tools\": {}}",
        },
    });
    let mut configs = serde_json::Map::new();
    configs.insert("dyn".to_owned(), dyn_config);
    let (added, removed, errors) = host.set_servers(&configs, "ua").await;
    assert_eq!(added, vec!["dyn".to_owned()]);
    assert!(removed.is_empty());
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(host.status_of("dyn"), Some("connected"));
    assert!(host.has_tool("mcp__dyn__echo"));

    let (added, removed, errors) = host.set_servers(&configs, "ua").await;
    assert!(added.is_empty());
    assert!(removed.is_empty());
    assert!(errors.is_empty());
    assert_eq!(host.status_of("dyn"), Some("connected"));

    let empty = serde_json::Map::new();
    let (added, removed, errors) = host.set_servers(&empty, "ua").await;
    assert!(added.is_empty());
    assert_eq!(removed, vec!["dyn".to_owned()]);
    assert!(errors.is_empty());
    assert_eq!(host.status_of("dyn"), None);
    assert_eq!(host.status_of("fresh"), Some("connected"));
}

#[tokio::test]
async fn set_servers_dials_dynamic_servers_concurrently() {
    let temp = TempDir::new("set-servers-concurrent");
    let script = write_python_server(temp.path(), BARRIER_STDIO_SERVER);
    let (command, args) = python_server_command(&script);
    let marker_alpha = temp.join("alpha.ready");
    let marker_beta = temp.join("beta.ready");
    let config = |marker: &std::path::Path, peer: &std::path::Path| {
        json!({
            "type": "stdio",
            "command": command.clone(),
            "args": args.clone(),
            "env": {
                "MCP_TEST_BARRIER_MARKER": marker.to_string_lossy(),
                "MCP_TEST_BARRIER_PEER": peer.to_string_lossy(),
            },
        })
    };
    let mut configs = serde_json::Map::new();
    configs.insert("alpha".to_owned(), config(&marker_alpha, &marker_beta));
    configs.insert("beta".to_owned(), config(&marker_beta, &marker_alpha));
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    let started = std::time::Instant::now();
    let (added, removed, errors) =
        Box::pin(wait_within("concurrent set_servers", host.set_servers(&configs, "ua"))).await;
    let elapsed = started.elapsed();
    assert_eq!(added, vec!["alpha".to_owned(), "beta".to_owned()]);
    assert!(removed.is_empty());
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(host.status_of("alpha"), Some("connected"));
    assert_eq!(host.status_of("beta"), Some("connected"));
    assert!(
        elapsed < Duration::from_secs(4),
        "the barrier servers must dial concurrently, took {elapsed:?}"
    );
}

#[tokio::test]
async fn set_servers_lands_each_row_as_its_dial_settles() {
    let temp = TempDir::new("set-servers-incremental");
    let slow_script = write_python_server(temp.path(), GATED_INITIALIZE_STDIO_SERVER);
    let fast_script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let (slow_command, slow_args) = python_server_command(&slow_script);
    let (fast_command, fast_args) = python_server_command(&fast_script);
    let release = temp.join("release-slow");
    let tools = json!([{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}])
        .to_string();
    let mut configs = serde_json::Map::new();
    configs.insert(
        "a-slow".to_owned(),
        json!({
            "type": "stdio",
            "command": slow_command,
            "args": slow_args,
            "env": {
                "MCP_TEST_RELEASE_FILE": release.to_string_lossy(),
                "MCP_TEST_RELEASE_TIMEOUT_MS": "10000",
            },
        }),
    );
    configs.insert(
        "b-fast".to_owned(),
        json!({
            "type": "stdio",
            "command": fast_command,
            "args": fast_args,
            "env": {
                "MCP_TEST_TOOLS": tools,
                "MCP_TEST_CAPABILITIES": "{\"tools\": {}}",
            },
        }),
    );
    let test = TestHost::new();
    let host = McpHost::new(test.host());
    let (result, ()) = tokio::join!(host.set_servers(&configs, "ua"), async {
        wait_until("the later server row before the earlier slow dial settles", || {
            host.status_of("b-fast") == Some("connected")
        })
        .await;
        assert_eq!(host.status_of("a-slow"), None, "the slow row waits for its dial");
        assert!(host.has_tool("mcp__b-fast__echo"), "the fast tools are advertised already");
        assert!(host.is_connecting("a-slow"), "the slow dial is still in flight");
        assert!(!host.is_connecting("b-fast"), "the fast connect mark drops with its row");
        std::fs::write(&release, "go").expect("release the slow dial");
    },);
    let (added, removed, errors) = result;
    assert_eq!(added, vec!["a-slow".to_owned(), "b-fast".to_owned()]);
    assert!(removed.is_empty());
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(host.status_of("a-slow"), Some("connected"));
    assert_eq!(host.status_of("b-fast"), Some("connected"));
    let names: Vec<String> = host.read_servers().iter().map(|server| server.name.clone()).collect();
    assert_eq!(names, vec!["a-slow".to_owned(), "b-fast".to_owned()]);
}

#[tokio::test]
async fn control_call_cancel_answers_the_cancelled_sentence() {
    let temp = TempDir::new("stdio-cancel-it");
    let script = write_python_server(temp.path(), STDIO_SLOW_SERVER);
    let marker = temp.join("called.marker");
    let marker_text = marker.to_string_lossy().into_owned();
    let test = TestHost::new();
    let spec = stdio_spec(
        "slow",
        "user",
        &script,
        &[("MCP_TEST_MARKER", marker_text.as_str()), ("MCP_TEST_DELAY_MS", "2000")],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("slow"), Some("connected"));

    let (setter, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let arguments = json!({});
    let call = host.control_call("slow", "slow", &arguments, abort, deadline);
    let cancel = async {
        wait_until("the server to receive the tool call", || marker.exists()).await;
        setter.cancel();
    };
    let (result, ()) =
        Box::pin(wait_within("cancelled control call", async { tokio::join!(call, cancel) })).await;
    let error = result.expect_err("the in-flight call is cancelled");
    assert_eq!(error.message(), "mcp_call cancelled by client: slow");
    assert_eq!(error.code(), None);
    assert!(!error.is_url_elicitation());
    let calls_before = std::fs::read_to_string(&marker).expect("marker file").lines().count();
    assert_eq!(calls_before, 1);

    let (pre_setter, pre_abort) = AbortHandle::pair();
    pre_setter.cancel();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let error = host
        .control_call("slow", "slow", &json!({}), pre_abort, deadline)
        .await
        .expect_err("a pre-cancelled call answers the cancelled sentence");
    assert_eq!(error.message(), "mcp_call cancelled by client: slow");
    let calls_after = std::fs::read_to_string(&marker).expect("marker file").lines().count();
    assert_eq!(calls_after, calls_before, "a pre-cancelled call never reaches the server");
}

#[tokio::test]
async fn tool_call_timeout_answers_the_timeout_sentence() {
    let temp = TempDir::new("stdio-timeout-it");
    let script = write_python_server(temp.path(), STDIO_SLOW_SERVER);
    let test = TestHost::new();
    let mut spec = stdio_spec("slow", "user", &script, &[("MCP_TEST_DELAY_MS", "10000")]);
    spec.timeout = Some(1000.0);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("slow"), Some("connected"));
    let error = Box::pin(wait_within(
        "timed-out tool call",
        host.call("slow", "slow", &json!({}), "toolu-timeout"),
    ))
    .await
    .expect_err("the delayed call times out");
    assert_eq!(error, "MCP server \"slow\" tool \"slow\" timed out after 1s");
}

#[tokio::test]
async fn launch_tools_changed_supervisor_refetches_the_tool_list() {
    let temp = TempDir::new("stdio-changed-it");
    let script = write_python_server(temp.path(), STDIO_TOOLS_CHANGED_SERVER);
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[]);
    let host = McpHost::launch(test.host(), vec![spec], "ua", Vec::new(), || {});
    host.begin_startup_connects();
    wait_within("launch wait_ready", host.wait_ready()).await;
    assert_eq!(host.tool_names(), vec!["mcp__srv__trigger".to_owned()]);

    let result =
        host.call("srv", "trigger", &json!({}), "toolu-trigger").await.expect("trigger call");
    assert_eq!(result["content"][0]["text"], json!("triggered"));
    wait_until("the tools-changed refetch to add beta", || {
        host.tool_names().iter().any(|name| name == "mcp__srv__beta")
    })
    .await;
    assert_eq!(
        host.tool_names(),
        vec!["mcp__srv__beta".to_owned(), "mcp__srv__trigger".to_owned()]
    );
    let report = host.refresh_mcp_tools(&json!({"server": "srv"})).await.expect("refresh");
    assert_eq!(
        report,
        json!([{
            "server": "srv",
            "status": "refreshed",
            "toolCount": 2,
            "added": [],
            "removed": [],
        }])
    );
}

#[tokio::test]
async fn refresh_mcp_tools_bounds_a_silent_tools_list_and_releases_the_client() {
    let temp = TempDir::new("refresh-timeout-it");
    let script = write_python_server(temp.path(), STDIO_HANG_REFRESH_SERVER);
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    assert_eq!(host.tool_names(), vec!["mcp__srv__echo".to_owned()]);
    test.env("MCP_TIMEOUT", "300");
    let report = tokio::time::timeout(
        Duration::from_secs(3),
        host.refresh_mcp_tools(&json!({"server": "srv"})),
    )
    .await
    .expect("the silent tools/list refresh is bounded")
    .expect("refresh result");
    assert_eq!(
        report,
        json!([{
            "server": "srv",
            "status": "error",
            "error": "MCP server timed out",
        }])
    );
    assert_eq!(
        host.tool_names(),
        vec!["mcp__srv__echo".to_owned()],
        "the previous tool set is kept"
    );
    let echoed = host
        .call("srv", "echo", &json!({}), "toolu-after-refresh-timeout")
        .await
        .expect("another request runs after the timed-out refresh released the client lock");
    assert_eq!(echoed["content"][0]["text"], json!("echoed"));
}

#[tokio::test]
async fn a_control_request_round_times_out_and_releases_the_client_lock() {
    use crate::client::{InputRequiredError, request_full_with_input_required};

    let temp = TempDir::new("resource-round-timeout-it");
    let script = write_python_server(temp.path(), STDIO_HANG_RESOURCE_SERVER);
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        request_full_with_input_required(
            host.host(),
            &client,
            "srv",
            "resources/read",
            Some(json!({"uri": "file:///silent"})),
            Duration::from_millis(150),
        ),
    )
    .await
    .expect("the request round settles within the outer timeout");
    assert!(
        matches!(&result, Err(InputRequiredError::Timeout)),
        "the request round times out: {result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2), "the round settles promptly");
    assert!(client.try_lock().is_ok(), "the client lock is released after the round times out");
}

#[tokio::test]
async fn read_resource_value_times_out_and_releases_the_client_lock() {
    let temp = TempDir::new("resource-value-timeout-it");
    let script = write_python_server(temp.path(), STDIO_HANG_RESOURCE_SERVER);
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    // The prompt round timeout is 60 s; pause after the real connect so the
    // silent server's deadline settles deterministically in virtual time.
    tokio::time::pause();
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        host.read_resource_value("srv", "file:///silent", temp.path(), "sess-1"),
    )
    .await
    .expect("the resource read round settles within the outer timeout");
    assert_eq!(
        result,
        Err("Request timed out".to_owned()),
        "the resource read maps its round timeout to the reference SDK sentence"
    );
    assert!(client.try_lock().is_ok(), "the client lock is released after the round times out");
}

#[tokio::test]
async fn list_resources_cache_miss_is_bounded_when_resources_list_is_ignored() {
    let temp = TempDir::new("resource-list-timeout-it");
    let script = write_python_server(temp.path(), STDIO_RESOURCE_LIST_HANG_SERVER);
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    test.env("MCP_TIMEOUT", "300");
    let started = std::time::Instant::now();
    let listed = tokio::time::timeout(Duration::from_secs(3), host.list_resources_value(None))
        .await
        .expect("the silent resources/list is bounded")
        .expect("list result");
    assert_eq!(listed, json!([]));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the cache-miss listing settles at the connect budget"
    );
    assert!(client.try_lock().is_ok(), "the client lock is released after the list times out");
    let echoed = host
        .call("srv", "echo", &json!({}), "toolu-after-list-timeout")
        .await
        .expect("later requests run after the timed-out listing released the lock");
    assert_eq!(echoed["content"][0]["text"], json!("echoed"));
}

#[tokio::test]
async fn a_held_client_lock_bounds_a_control_request_round() {
    use crate::client::{InputRequiredError, request_full_with_input_required};

    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("held-lock-resource-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let guard = client.lock().await;
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        request_full_with_input_required(
            host.host(),
            &client,
            "srv",
            "resources/read",
            Some(json!({"uri": "file:///notes.txt"})),
            Duration::from_millis(150),
        ),
    )
    .await
    .expect("the lock wait is bounded by the round timeout");
    assert!(
        matches!(result, Err(InputRequiredError::Timeout)),
        "the lock wait maps to the round timeout: {result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(1), "the round settles promptly");
    drop(guard);
    assert!(client.try_lock().is_ok(), "the client lock is free afterwards");
}

#[tokio::test]
async fn a_held_client_lock_bounds_a_prompt_by_the_round_timeout() {
    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("held-lock-prompt-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let guard = client.lock().await;
    // The prompt round timeout is 60 s; pause after the real connect so the
    // held lock wait settles deterministically in virtual time.
    tokio::time::pause();
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        host.get_prompt("srv", "greet", json!({"who": "Ved"})),
    )
    .await
    .expect("the prompt lock wait settles within the outer timeout");
    assert_eq!(
        result,
        Err("SdkError: Request timed out".to_owned()),
        "the prompt lock wait maps to the round timeout"
    );
    assert!(client.try_lock().is_err(), "the held lock stays with its owner");
    drop(guard);
    assert!(client.try_lock().is_ok(), "the client lock is free afterwards");
}

#[tokio::test]
async fn a_held_client_lock_bounds_a_resource_read_by_the_round_timeout() {
    let test = TestHost::new();
    let (temp, host) = connected_stdio_fixture("held-lock-resource-value-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let guard = client.lock().await;
    // The round timeout is 60 s; pause after the real connect so the held
    // lock wait settles deterministically in virtual time.
    tokio::time::pause();
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        host.read_resource_value("srv", "file:///notes.txt", temp.path(), "sess-1"),
    )
    .await
    .expect("the resource read lock wait settles within the outer timeout");
    assert_eq!(
        result,
        Err("Request timed out".to_owned()),
        "the resource read lock wait maps to the round timeout"
    );
    assert!(client.try_lock().is_err(), "the held lock stays with its owner");
    drop(guard);
    assert!(client.try_lock().is_ok(), "the client lock is free afterwards");
}

#[tokio::test]
async fn a_held_client_lock_bounds_a_tool_call_by_the_tool_timeout() {
    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("held-lock-call-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let guard = client.lock().await;
    test.env("MCP_TOOL_TIMEOUT", "1000");
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        host.call("srv", "echo", &json!({"text": "hi"}), "toolu-held-lock"),
    )
    .await
    .expect("the tool call lock wait is bounded");
    drop(guard);
    assert_eq!(result, Err("MCP server \"srv\" tool \"echo\" timed out after 1s".to_owned()));
    assert!(started.elapsed() < Duration::from_secs(2), "the call settles at its timeout");
}

#[tokio::test]
async fn a_held_client_lock_bounds_a_control_call_by_the_tool_timeout() {
    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("held-lock-control-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let guard = client.lock().await;
    test.env("MCP_TOOL_TIMEOUT", "1000");
    let (_, abort) = AbortHandle::pair();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        host.control_call("srv", "echo", &json!({}), abort, deadline),
    )
    .await
    .expect("the control call lock wait is bounded");
    drop(guard);
    let error = result.expect_err("the held lock expires the call timeout");
    assert_eq!(error.message(), "MCP server \"srv\" tool \"echo\" timed out after 1s");
    assert!(started.elapsed() < Duration::from_secs(2), "the call settles at its timeout");
}

#[tokio::test]
async fn a_closed_activity_stdio_cancel_writes_nothing() {
    use crate::call::ConnectionActivity;
    use crate::client::stdio_cancel_handle;

    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().expect("stdin")));
    let activity = Arc::new(ConnectionActivity::default());
    activity.close();
    let handle = stdio_cancel_handle(Arc::clone(&stdin), None, Arc::clone(&activity), None);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        handle.send(1, "SdkError: Request timed out", deadline),
    )
    .await
    .expect("the closed cancel settles at once");
    assert_eq!(result, Err("Connection closed".to_owned()));
    assert!(stdin.try_lock().is_ok(), "the closed cancel never touches the stdin writer");
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[tokio::test]
async fn a_stalled_stdio_cancel_write_timeout_tears_the_connection_down_and_releases_the_writer() {
    use std::collections::BTreeMap;

    use crate::config::MCP_TIMEOUT_SENTENCE;
    use crate::transport::stdio::StdioClient;

    let temp = TempDir::new("stdio-cancel-stall-it");
    let pid_file = temp.join("pid");
    let test = TestHost::new();
    let host = test.host();
    let mut env = BTreeMap::new();
    env.insert("MCP_TEST_PID_FILE".to_owned(), pid_file.to_string_lossy().into_owned());
    let args = vec!["-c".to_owned(), "echo $$ > \"$MCP_TEST_PID_FILE\"; exec sleep 60".to_owned()];
    let mut client = StdioClient::spawn(&host, "srv", "/bin/sh", &args, &env, None)
        .await
        .expect("the stdio client spawns");
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the server runs before the stalled cancellation write"
    );
    let stdin = client.test_stdin();
    let handle = client.test_cancel_handle();
    let reason: &'static str = Box::leak("x".repeat(1024 * 1024).into_boxed_str());
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(2), handle.send(1, reason, deadline))
        .await
        .expect("the stalled cancellation write is bounded");
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the cancellation write settles at its deadline"
    );
    assert!(client.activity.is_closed(), "a stalled cancellation write tears the connection down");
    let released = tokio::time::Instant::now() + Duration::from_secs(2);
    while stdin.try_lock().is_err() && tokio::time::Instant::now() < released {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(stdin.try_lock().is_ok(), "the timed-out cancellation write releases the stdin guard");
    let pending = tokio::time::Instant::now() + Duration::from_secs(1);
    let response =
        tokio::time::timeout(Duration::from_secs(1), client.read_response(1, Some(pending)))
            .await
            .expect("the closed router answers at once");
    assert_eq!(
        response,
        Err("Connection closed".to_owned()),
        "the cancellation timeout closes the router"
    );
    wait_until("the reader to stop", || client.reader_is_stopped()).await;
    wait_until("the killed server is reaped", || rustix::process::test_kill_process(pid).is_err())
        .await;
}

#[tokio::test]
async fn a_stalled_stdio_write_timeout_tears_the_connection_down() {
    use std::collections::BTreeMap;

    use crate::config::MCP_TIMEOUT_SENTENCE;
    use crate::transport::stdio::StdioClient;

    let temp = TempDir::new("stdio-write-timeout-teardown-it");
    let pid_file = temp.join("pid");
    let test = TestHost::new();
    let host = test.host();
    let mut env = BTreeMap::new();
    env.insert("MCP_TEST_PID_FILE".to_owned(), pid_file.to_string_lossy().into_owned());
    let args = vec!["-c".to_owned(), "echo $$ > \"$MCP_TEST_PID_FILE\"; exec sleep 60".to_owned()];
    let mut client = StdioClient::spawn(&host, "srv", "/bin/sh", &args, &env, None)
        .await
        .expect("the stdio client spawns");
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the server runs before the stalled write"
    );
    let padding = "x".repeat(1024 * 1024);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        client.request_full("tools/call", Some(json!({"padding": padding})), Some(deadline)),
    )
    .await
    .expect("the stalled write is bounded");
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(started.elapsed() < Duration::from_secs(1), "the write settles at its deadline");
    assert!(client.activity.is_closed(), "the write timeout closes the connection activity");
    let pending = tokio::time::Instant::now() + Duration::from_secs(1);
    let response =
        tokio::time::timeout(Duration::from_secs(1), client.read_response(1, Some(pending)))
            .await
            .expect("the closed router answers at once");
    assert_eq!(
        response,
        Err("Connection closed".to_owned()),
        "a pending request fails with the transport close sentence"
    );
    wait_until("the killed server is reaped", || rustix::process::test_kill_process(pid).is_err())
        .await;
    assert!(client.reader_is_stopped(), "the reader is aborted with the connection");
}

#[tokio::test]
async fn a_connected_stdio_write_timeout_teardown_runs_the_close_ladder() {
    use crate::config::MCP_TIMEOUT_SENTENCE;

    const LADDER_SERVER: &str = r#"import json
import os
import signal
import sys
import time

signals = os.environ["MCP_TEST_SIGNALS"]


def record(name):
    with open(signals, "a") as handle:
        handle.write(name + "\n")
        handle.flush()


signal.signal(signal.SIGINT, lambda signum, frame: record("INT"))
signal.signal(signal.SIGTERM, lambda signum, frame: record("TERM"))

with open(os.environ["MCP_TEST_PID_FILE"], "w") as handle:
    handle.write(str(os.getpid()))


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        message = json.loads(line)
    except Exception:
        continue
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send(
            {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "laddermock", "version": "1.0.0"},
                },
            }
        )
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": request_id, "result": {"tools": []}})
        break
    elif request_id is not None:
        send({"jsonrpc": "2.0", "id": request_id, "result": {}})

while True:
    time.sleep(1)
"#;
    let temp = TempDir::new("stdio-connected-ladder-it");
    let script = write_python_server(temp.path(), LADDER_SERVER);
    let signals = temp.join("signals");
    let pid_file = temp.join("pid");
    let signals_text = signals.to_string_lossy().into_owned();
    let pid_text = pid_file.to_string_lossy().into_owned();
    let test = TestHost::new();
    let spec = stdio_spec(
        "srv",
        "user",
        &script,
        &[("MCP_TEST_SIGNALS", signals_text.as_str()), ("MCP_TEST_PID_FILE", pid_text.as_str())],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the server runs before the stalled write"
    );
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let padding = "x".repeat(1024 * 1024);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        let mut guard = client.lock().await;
        guard.request_full("tools/call", Some(json!({"padding": padding})), Some(deadline)).await
    })
    .await
    .expect("the stalled write is bounded");
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    wait_until("the close ladder's first rung", || {
        std::fs::read_to_string(&signals).is_ok_and(|text| text.lines().any(|line| line == "INT"))
    })
    .await;
    wait_until("the SIGKILLed server to be reaped", || {
        rustix::process::test_kill_process(pid).is_err()
    })
    .await;
    assert!(
        started.elapsed() >= Duration::from_millis(450),
        "the close ladder waits out the SIGINT and SIGTERM windows instead of killing at once, took {:?}",
        started.elapsed()
    );
    let record = std::fs::read_to_string(&signals).expect("signal record");
    let lines: Vec<&str> = record.lines().collect();
    assert!(lines.contains(&"INT"), "the ladder starts with SIGINT: {record:?}");
    assert!(lines.contains(&"TERM"), "the ladder escalates to SIGTERM: {record:?}");
}

#[tokio::test]
async fn a_never_connected_stdio_write_timeout_kills_the_group_without_the_ladder() {
    use std::collections::BTreeMap;

    use crate::config::MCP_TIMEOUT_SENTENCE;
    use crate::transport::stdio::StdioClient;

    const UNCONNECTED_SERVER: &str = r#"import os
import signal
import time


def record(name):
    with open(os.environ["MCP_TEST_SIGNALS"], "a") as handle:
        handle.write(name + "\n")
        handle.flush()


signal.signal(signal.SIGINT, lambda signum, frame: record("INT"))
signal.signal(signal.SIGTERM, lambda signum, frame: record("TERM"))

with open(os.environ["MCP_TEST_PID_FILE"], "w") as handle:
    handle.write(str(os.getpid()))

time.sleep(60)
"#;
    let temp = TempDir::new("stdio-unconnected-kill-it");
    let script = write_python_server(temp.path(), UNCONNECTED_SERVER);
    let (command, args) = python_server_command(&script);
    let pid_file = temp.join("pid");
    let signals = temp.join("signals");
    let mut env = BTreeMap::new();
    env.insert("MCP_TEST_PID_FILE".to_owned(), pid_file.to_string_lossy().into_owned());
    env.insert("MCP_TEST_SIGNALS".to_owned(), signals.to_string_lossy().into_owned());
    let test = TestHost::new();
    let host = test.host();
    let mut client = StdioClient::spawn(&host, "srv", &command, &args, &env, None)
        .await
        .expect("the stdio client spawns");
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the server runs before the stalled write"
    );
    let padding = "x".repeat(1024 * 1024);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        client.request_full("tools/call", Some(json!({"padding": padding})), Some(deadline)),
    )
    .await
    .expect("the stalled write is bounded");
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(client.activity.is_closed(), "the write timeout closes the connection");
    wait_until("the group-killed server to be reaped", || {
        rustix::process::test_kill_process(pid).is_err()
    })
    .await;
    let recorded = std::fs::read_to_string(&signals).unwrap_or_default().trim().to_owned();
    assert!(
        recorded.is_empty(),
        "a never-connected guard kills the group silently, not through the signal ladder: {recorded:?}"
    );
}

#[tokio::test]
async fn an_expired_deadline_on_a_stdio_request_leaves_the_connection_open() {
    use crate::config::MCP_TIMEOUT_SENTENCE;

    let temp = TempDir::new("stdio-expired-deadline-it");
    let script = write_python_server(temp.path(), STDIO_PID_SERVER);
    let pid_file = temp.join("pid");
    let pid_text = pid_file.to_string_lossy().into_owned();
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_PID_FILE", pid_text.as_str())]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let expired = tokio::time::Instant::now() - Duration::from_secs(1);
    let result = {
        let mut guard = client.lock().await;
        guard.request_full("tools/list", None, Some(expired)).await
    };
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    let activity = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    assert!(!activity.is_closed(), "an expired deadline leaves the connection open");
    assert!(rustix::process::test_kill_process(pid).is_ok(), "the child stays alive");
    let listed = {
        let mut guard = client.lock().await;
        guard.request_full("tools/list", None, None).await
    };
    let listed = listed.expect("a later request succeeds on the open connection");
    assert_eq!(listed["result"]["tools"], json!([]));
    assert!(!activity.is_closed(), "the connection stays open after the later request");
    drop(client);
    drop(host);
    wait_until("the server to stop after host drop", || {
        rustix::process::test_kill_process(pid).is_err()
    })
    .await;
}

#[tokio::test]
async fn an_expired_deadline_on_write_stdin_line_leaves_the_connection_open() {
    use crate::call::ConnectionActivity;
    use crate::config::MCP_TIMEOUT_SENTENCE;
    use crate::transport::stdio::write_stdin_line;

    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().expect("stdin")));
    let activity = Arc::new(ConnectionActivity::default());
    let expired = tokio::time::Instant::now() - Duration::from_secs(1);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        write_stdin_line(&stdin, "x", Some(expired), &activity, None, None),
    )
    .await
    .expect("the expired-deadline write answers at once");
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(!activity.is_closed(), "an expired deadline leaves the connection open");
    assert!(stdin.try_lock().is_ok(), "an expired deadline never touches the stdin writer");
    let later = write_stdin_line(&stdin, "later", None, &activity, None, None).await;
    assert_eq!(later, Ok(()), "a later write succeeds on the open connection");
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[tokio::test]
async fn a_held_stdin_mutex_times_out_without_closing_the_connection() {
    use crate::call::ConnectionActivity;
    use crate::config::MCP_TIMEOUT_SENTENCE;
    use crate::transport::stdio::write_stdin_line;

    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().expect("stdin")));
    let activity = Arc::new(ConnectionActivity::default());
    let guard = stdin.lock().await;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        write_stdin_line(&stdin, "x", Some(deadline), &activity, None, None),
    )
    .await
    .expect("the lock wait is bounded");
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(started.elapsed() < Duration::from_secs(1), "the lock wait settles at its deadline");
    assert!(
        !activity.is_closed(),
        "an expired lock wait leaves the connection open because nothing was written"
    );
    drop(guard);
    let later = write_stdin_line(&stdin, "later", None, &activity, None, None).await;
    assert_eq!(later, Ok(()), "the connection stays usable after the expired lock wait");
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[tokio::test]
async fn an_aborted_reply_waits_for_the_writer_and_never_reaches_it() {
    use std::task::Poll;

    use tokio::io::{AsyncBufReadExt, BufReader};

    use crate::call::ConnectionActivity;
    use crate::transport::stdio::write_stdin_line;

    let mut child = tokio::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn cat");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().expect("stdin")));
    let activity = Arc::new(ConnectionActivity::default());
    let claim = activity.begin_server_request("900");
    let guard = stdin.lock().await;
    let mut write =
        Box::pin(write_stdin_line(&stdin, "aborted", None, &activity, None, Some(&claim)));
    futures_util::future::poll_fn(|cx| {
        assert!(write.as_mut().poll(cx).is_pending(), "the write parks on the held writer");
        Poll::Ready(())
    })
    .await;
    activity.cancel_server_request("900");
    drop(guard);
    let aborted = tokio::time::timeout(Duration::from_secs(2), write)
        .await
        .expect("the aborted write settles");
    assert_eq!(aborted, Ok(()), "the aborted reply reports success without writing");
    let later = write_stdin_line(&stdin, "later", None, &activity, None, None).await;
    assert_eq!(later, Ok(()), "the later line writes on the open connection");
    let mut line = String::new();
    let read = tokio::time::timeout(Duration::from_secs(2), stdout.read_line(&mut line))
        .await
        .expect("cat echoes the later line");
    assert_eq!(read.expect("the echoed line reads"), 6);
    assert_eq!(line, "later\n", "the aborted line never reached the writer");
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[tokio::test(flavor = "current_thread")]
async fn dropping_an_unpolled_stdio_write_leaves_the_connection_open() {
    use std::future::Future;
    use std::task::Poll;

    use crate::client::Client;

    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("stdio-unpolled-write-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let mut guard = client.lock().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut write = match &mut *guard {
        Client::Stdio(stdio) => Box::pin(stdio.write_line(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            Some(deadline),
        )),
        _ => panic!("the fixture is a stdio client"),
    };
    futures_util::future::poll_fn(|cx| {
        assert!(write.as_mut().poll(cx).is_pending(), "the write suspends on the spawned task");
        Poll::Ready(())
    })
    .await;
    // Dropping here aborts the spawned task before the runtime ever polls it,
    // so nothing was written and the connection stays healthy.
    drop(write);
    assert!(
        !guard.connection_activity().is_closed(),
        "aborting a write before its task is polled leaves the connection open"
    );
    let listed = guard
        .request_full("tools/list", None, None)
        .await
        .expect("a later request succeeds on the open connection");
    assert_eq!(listed["result"]["tools"].as_array().map(Vec::len), Some(2));
    drop(guard);
}

#[tokio::test]
async fn dropping_a_completed_stdio_write_leaves_the_connection_open_and_cancel_writable() {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::task::Poll;

    use crate::call::TIMEOUT_CANCEL_REASON;
    use crate::client::stdio_cancelled_line;
    use crate::transport::stdio::StdioClient;

    let temp = TempDir::new("stdio-completed-write-drop-it");
    let marker = temp.join("marker");
    let mut env = BTreeMap::new();
    env.insert("MCP_MARKER".to_owned(), marker.to_string_lossy().into_owned());
    let args = vec![
        "-c".to_owned(),
        "IFS= read -r line; printf got > \"$MCP_MARKER\"; exec sleep 60".to_owned(),
    ];
    let test = TestHost::new();
    let host = test.host();
    let mut client = StdioClient::spawn(&host, "srv", "/bin/sh", &args, &env, None)
        .await
        .expect("the stdio client spawns");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut write =
        Box::pin(client.write_line(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            Some(deadline),
        ));
    futures_util::future::poll_fn(|cx| {
        assert!(write.as_mut().poll(cx).is_pending(), "the write suspends on the spawned task");
        Poll::Ready(())
    })
    .await;
    wait_until("the server to receive the completed line", || marker.exists()).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    // The spawned task flushed the whole frame before the outer drop; the
    // connection stays open and can still carry a cancellation notification.
    drop(write);
    assert!(
        !client.activity.is_closed(),
        "a completed write dropped at the caller deadline leaves the connection open"
    );
    let cancel = stdio_cancelled_line(1, TIMEOUT_CANCEL_REASON, None);
    let sent = tokio::time::timeout(Duration::from_secs(2), client.write_line(&cancel, None))
        .await
        .expect("the cancellation write is bounded");
    assert_eq!(
        sent,
        Ok(()),
        "a cancellation notification is still writable on the open connection"
    );
}

#[tokio::test]
async fn dropping_a_bounded_stdin_write_aborts_its_task_and_releases_the_writer() {
    use crate::call::ConnectionActivity;
    use crate::transport::stdio::write_stdin_line;

    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().expect("stdin")));
    let activity = Arc::new(ConnectionActivity::default());
    let huge = "x".repeat(1024 * 1024);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let result = tokio::time::timeout(
        Duration::from_millis(150),
        write_stdin_line(&stdin, &huge, Some(deadline), &activity, None, None),
    )
    .await;
    assert!(result.is_err(), "the caller times out and drops the write future");
    let released = tokio::time::Instant::now() + Duration::from_secs(2);
    while stdin.try_lock().is_err() && tokio::time::Instant::now() < released {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(stdin.try_lock().is_ok(), "the dropped write aborts its task and releases the guard");
    assert!(
        activity.is_closed(),
        "a started write dropped before completion tears the connection down"
    );
    let second = write_stdin_line(&stdin, "x", None, &activity, None, None).await;
    assert_eq!(
        second,
        Err("Connection closed".to_owned()),
        "no later frame appends onto the torn connection"
    );
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[tokio::test]
async fn dropping_a_started_stdio_write_tears_the_connection_down() {
    use std::collections::BTreeMap;

    use crate::transport::stdio::StdioClient;

    let temp = TempDir::new("stdio-dropped-write-teardown-it");
    let pid_file = temp.join("pid");
    let test = TestHost::new();
    let host = test.host();
    let mut env = BTreeMap::new();
    env.insert("MCP_TEST_PID_FILE".to_owned(), pid_file.to_string_lossy().into_owned());
    let args = vec!["-c".to_owned(), "echo $$ > \"$MCP_TEST_PID_FILE\"; exec sleep 60".to_owned()];
    let mut client = StdioClient::spawn(&host, "srv", "/bin/sh", &args, &env, None)
        .await
        .expect("the stdio client spawns");
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the server runs before the dropped write"
    );
    let padding = "x".repeat(1024 * 1024);
    let line = json!({"method": "tools/call", "params": {"padding": padding}}).to_string();
    let result =
        tokio::time::timeout(Duration::from_millis(150), client.write_line(&line, None)).await;
    assert!(result.is_err(), "the caller times out and drops the write future");
    assert!(client.activity.is_closed(), "the dropped write closes the connection activity");
    let pending = tokio::time::Instant::now() + Duration::from_secs(1);
    let response =
        tokio::time::timeout(Duration::from_secs(1), client.read_response(1, Some(pending)))
            .await
            .expect("the closed router answers at once");
    assert_eq!(
        response,
        Err("Connection closed".to_owned()),
        "the dropped write closes the router"
    );
    wait_until("the reader to stop", || client.reader_is_stopped()).await;
    wait_until("the killed server is reaped", || rustix::process::test_kill_process(pid).is_err())
        .await;
}

#[tokio::test]
async fn a_held_client_lock_bounds_a_control_call_round() {
    use crate::call::CallActivity;
    use crate::client::Client;
    use crate::config::MCP_TIMEOUT_SENTENCE;

    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("held-lock-control-round-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let connection = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    let activity = CallActivity::new(connection);
    activity.set_deadline(tokio::time::Instant::now() + Duration::from_millis(150));
    let guard = client.lock().await;
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        Client::call_tool_control(
            host.host().clone(),
            &client,
            "srv",
            "echo",
            &json!({}),
            activity,
        ),
    )
    .await
    .expect("the control round lock wait is bounded");
    drop(guard);
    let error = result.expect_err("the activity deadline expires the lock wait");
    assert_eq!(error.into_message(), MCP_TIMEOUT_SENTENCE);
    assert!(started.elapsed() < Duration::from_secs(1), "the lock wait settles at its deadline");
}

#[tokio::test]
async fn a_round_error_leaves_the_cancel_handle_for_the_stop_result() {
    use crate::call::{CallActivity, send_cancelled_notification};
    use crate::client::{CancelHandle, run_input_required_loop};
    use crate::control::STAGED_TIMEOUT_CANCEL_REASON;
    use crate::transport::stdio::ToolCallError;

    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("staged-round-error-cancel-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let connection = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    let activity = CallActivity::new(connection);
    activity.set_request_id(41);
    let (sent_tx, mut sent_rx) = tokio::sync::mpsc::unbounded_channel::<(u64, &'static str)>();
    activity.set_cancel_handle(CancelHandle::new(move |id, reason, _deadline| async move {
        let _ = sent_tx.send((id, reason));
        Ok(())
    }));
    let error = wait_within(
        "a round returning an error",
        run_input_required_loop(
            host.host(),
            "srv",
            "tools/call",
            &client,
            &activity,
            |_replay| async { Err::<Value, _>(ToolCallError::staged_timeout()) },
        ),
    )
    .await
    .expect_err("the round error is returned");
    assert!(error.timeout, "the staged deadline error is returned unchanged");
    send_cancelled_notification(&activity, STAGED_TIMEOUT_CANCEL_REASON);
    let sent = wait_within("the staged cancellation", sent_rx.recv())
        .await
        .expect("the handle stays live for the stop result");
    assert_eq!(
        sent,
        (41, STAGED_TIMEOUT_CANCEL_REASON),
        "the stop result names the round's request id and staged reason"
    );
}

#[tokio::test]
async fn an_answered_round_error_takes_the_cancel_handle() {
    use crate::call::{CallActivity, send_cancelled_notification};
    use crate::client::{CancelHandle, run_input_required_loop};
    use crate::control::STAGED_TIMEOUT_CANCEL_REASON;
    use crate::transport::stdio::ToolCallError;

    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("staged-answered-error-cancel-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let connection = {
        let guard = client.lock().await;
        guard.connection_activity()
    };
    let activity = CallActivity::new(connection);
    activity.set_request_id(43);
    let (sent_tx, mut sent_rx) = tokio::sync::mpsc::unbounded_channel::<(u64, &'static str)>();
    activity.set_cancel_handle(CancelHandle::new(move |id, reason, _deadline| async move {
        let _ = sent_tx.send((id, reason));
        Ok(())
    }));
    let error = wait_within(
        "a round answering a JSON-RPC error",
        run_input_required_loop(
            host.host(),
            "srv",
            "tools/call",
            &client,
            &activity,
            |_replay| async {
                Err::<Value, _>(ToolCallError::from_rpc_error(
                    &json!({"code": -32020, "message": "Header mismatch"}),
                ))
            },
        ),
    )
    .await
    .expect_err("the answered error is returned");
    assert_eq!(error.code, Some(-32020), "the answered error keeps its JSON-RPC code");
    assert_eq!(activity.request_id(), None, "the answered round's request id is cleared");
    assert!(activity.take_cancel_handle().is_none(), "the answered round's cancel handle is taken");
    send_cancelled_notification(&activity, STAGED_TIMEOUT_CANCEL_REASON);
    assert!(sent_rx.try_recv().is_err(), "a stop after an answered round posts no cancellation");
}

#[tokio::test]
async fn a_held_client_lock_bounds_a_stopless_staged_call() {
    use crate::client::Client;
    use crate::config::MCP_TIMEOUT_SENTENCE;

    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("held-lock-staged-stopless-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    test.env("MCP_TOOL_TIMEOUT", "1000");
    let arguments = json!({"text": "hi"});
    let guard = client.lock().await;
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(4),
        Client::call_tool_staged(
            host.host().clone(),
            &client,
            "srv",
            "echo",
            &arguments,
            None,
            None,
        ),
    )
    .await
    .expect("the stopless staged lock wait is bounded");
    drop(guard);
    let error = result.expect_err("the held lock expires the tool timeout");
    assert_eq!(error.into_message(), MCP_TIMEOUT_SENTENCE);
    assert!(started.elapsed() < Duration::from_secs(2), "the stopless lock wait settles promptly");
}

#[tokio::test]
async fn write_stdin_line_stalled_pipe_closes_the_connection_and_releases_the_writer() {
    use crate::call::ConnectionActivity;
    use crate::config::MCP_TIMEOUT_SENTENCE;
    use crate::transport::stdio::write_stdin_line;

    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("60")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take().expect("stdin")));
    let activity = Arc::new(ConnectionActivity::default());
    let huge = "x".repeat(1024 * 1024);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        write_stdin_line(&stdin, &huge, Some(deadline), &activity, None, None),
    )
    .await
    .expect("the stalled line write is bounded");
    assert_eq!(result, Err(MCP_TIMEOUT_SENTENCE.to_owned()));
    assert!(started.elapsed() < Duration::from_secs(1), "the write settles at its deadline");
    assert!(activity.is_closed(), "a stalled write closes the connection");
    let released = tokio::time::Instant::now() + Duration::from_secs(2);
    while stdin.try_lock().is_err() && tokio::time::Instant::now() < released {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(stdin.try_lock().is_ok(), "the aborted write task releases the stdin guard");
    let second = write_stdin_line(&stdin, "x", None, &activity, None, None).await;
    assert_eq!(second, Err("Connection closed".to_owned()));
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[tokio::test]
async fn dropping_a_host_joins_its_stdio_close_thread() {
    let temp = TempDir::new("host-teardown-close-it");
    let script = write_python_server(temp.path(), STDIO_PID_SERVER);
    let pid_file = temp.join("pid");
    let pid_text = pid_file.to_string_lossy().into_owned();
    let test = TestHost::new();
    let spec = stdio_spec("srv", "user", &script, &[("MCP_TEST_PID_FILE", pid_text.as_str())]);
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    wait_until("the stdio server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(rustix::process::test_kill_process(pid).is_ok(), "the server runs before teardown");
    drop(host);
    assert!(
        rustix::process::test_kill_process(pid).is_err(),
        "host teardown joined the close thread and reaped the server"
    );
}

#[tokio::test]
async fn a_call_whose_frame_nests_past_the_default_recursion_limit_round_trips() {
    let temp = TempDir::new("stdio-deep-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = json!([{"name": "echo", "description": "Echo", "inputSchema": {"type": "object"}}])
        .to_string();
    let capabilities = json!({"tools": {}}).to_string();
    let test = TestHost::new();
    let spec = stdio_spec(
        "srv",
        "project",
        &script,
        &[("MCP_TEST_TOOLS", tools.as_str()), ("MCP_TEST_CAPABILITIES", capabilities.as_str())],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    let mut nested = json!(0);
    for _ in 0..300 {
        nested = Value::Array(vec![nested]);
    }
    let arguments = json!({"nested": nested});
    let result =
        host.call("srv", "echo", &arguments, "toolu-deep").await.expect("the deep call returns");
    assert_eq!(crate::support::value_depth(&result["structuredContent"]["nested"]), 301);
    crate::support::drop_deep(result);
    crate::support::drop_deep(arguments);
}

fn deep_arguments(depth: usize) -> Value {
    let mut nested = json!(0);
    for _ in 0..depth {
        nested = Value::Array(vec![nested]);
    }
    let mut map = serde_json::Map::new();
    map.insert("nested".to_owned(), nested);
    Value::Object(map)
}

#[tokio::test]
async fn a_too_deep_stdio_line_is_reported_and_skipped() {
    let temp = TempDir::new("stdio-too-deep-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let tools = json!([{"name": "ack", "description": "Ack", "inputSchema": {"type": "object"}}])
        .to_string();
    let capabilities = json!({"tools": {}}).to_string();
    let test = TestHost::new();
    let spec = stdio_spec(
        "srv",
        "project",
        &script,
        &[
            ("MCP_TEST_TOOLS", tools.as_str()),
            ("MCP_TEST_CAPABILITIES", capabilities.as_str()),
            ("MCP_TEST_DEEP_NOTIFICATION", "1"),
        ],
    );
    let host = McpHost::connect(test.host(), vec![spec], "ua").await;
    assert_eq!(host.status_of("srv"), Some("connected"));
    wait_until("the too-deep line sentence", || !test.stderr_lines().is_empty()).await;
    assert_eq!(
        test.stderr_lines(),
        vec![format!(
            "MCP server srv: dropped a JSON payload nested deeper than {} levels",
            crate::support::JSON_MAX_DEPTH
        )]
    );
}

#[test]
fn deep_arguments_flow_through_the_call_paths_on_a_default_stack_thread() {
    std::thread::spawn(|| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the current-thread runtime builds");
        runtime.block_on(async {
            let temp = TempDir::new("stdio-deep-args-it");
            let script = write_python_server(temp.path(), STDIO_SERVER_IT);
            let tools = json!([
                {"name": "ack", "description": "Ack", "inputSchema": {"type": "object"}}
            ])
            .to_string();
            let capabilities = json!({"tools": {}}).to_string();
            let test = TestHost::new();
            let spec = stdio_spec(
                "srv",
                "project",
                &script,
                &[
                    ("MCP_TEST_TOOLS", tools.as_str()),
                    ("MCP_TEST_CAPABILITIES", capabilities.as_str()),
                ],
            );
            let host = McpHost::connect(test.host(), vec![spec], "ua").await;
            assert_eq!(host.status_of("srv"), Some("connected"));

            let depth = 19_998;
            let within = deep_arguments(depth);
            assert_eq!(crate::support::value_depth(&within), 20_000);
            let model = crate::control::call_arguments(&within, true, true);
            assert_eq!(crate::support::value_depth(model.value()), 20_000);
            drop(model);
            let stripped = crate::control::strip_trailing_xml_tags(&within, true);
            assert_eq!(crate::support::value_depth(stripped.value()), 20_000);
            drop(stripped);
            let expected = json!(format!("deep-ok:{depth}"));
            let called = Box::pin(wait_within(
                "the 20,000-deep call",
                host.call("srv", "ack", &within, "toolu-deep-ok"),
            ))
            .await
            .expect("the 20,000-deep call returns");
            assert_eq!(
                called["content"][0]["text"], expected,
                "the server saw every nested array on the call path"
            );
            drop(called);
            let (_, abort) = AbortHandle::pair();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            let control = Box::pin(wait_within(
                "the 20,000-deep control call",
                host.control_call("srv", "ack", &within, abort, deadline),
            ))
            .await
            .expect("the control call accepts 20,000 deep");
            assert_eq!(
                control["content"][0]["text"], expected,
                "the server saw every nested array on the control path"
            );
            drop(control);
            crate::support::drop_deep(within);

            let over = deep_arguments(39_998);
            assert_eq!(crate::support::value_depth(&over), 40_000);
            let refused = Box::pin(wait_within(
                "the over-limit call",
                host.call("srv", "ack", &over, "toolu-deep-over"),
            ))
            .await;
            assert_eq!(refused, Err("Maximum call stack size exceeded.".to_owned()));
            let (_, abort) = AbortHandle::pair();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            let control_refused = Box::pin(wait_within(
                "the over-limit control call",
                host.control_call("srv", "ack", &over, abort, deadline),
            ))
            .await;
            assert_eq!(
                control_refused.err().map(|error| error.message().to_owned()),
                Some("Maximum call stack size exceeded.".to_owned())
            );
            crate::support::drop_deep(over);
        });
    })
    .join()
    .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
}

#[tokio::test]
async fn dropping_a_stdio_client_aborts_its_tracked_tasks() {
    use std::collections::BTreeMap;

    use crate::transport::stdio::StdioClient;

    let temp = TempDir::new("stdio-drop-it");
    let script = write_python_server(temp.path(), STDIO_SERVER_IT);
    let (command, args) = python_server_command(&script);
    let test = TestHost::new();
    let host = test.host();
    let client = StdioClient::spawn(&host, "srv", &command, &args, &BTreeMap::new(), None)
        .await
        .expect("the stdio client spawns");
    let activity = Arc::clone(&client.activity);
    let dropped = super::remote_it::track_parked_task(&activity).await;
    assert!(!activity.is_closed(), "the connection stays live while the client is held");
    drop(client);
    assert!(activity.is_closed(), "dropping the stdio client closes its connection activity");
    tokio::time::timeout(Duration::from_secs(2), dropped)
        .await
        .expect("the tracked task is aborted by the drop")
        .expect("the drop latch fires");
}

#[tokio::test]
async fn a_stdio_server_reply_write_timeout_tears_the_connection_down() {
    use std::collections::BTreeMap;

    use crate::transport::stdio::StdioClient;

    let temp = TempDir::new("stdio-reply-timeout-teardown-it");
    let script = write_python_server(temp.path(), STDIO_HUGE_PING_SERVER);
    let (command, args) = python_server_command(&script);
    let pid_file = temp.join("pid");
    let test = TestHost::new().env("MCP_TIMEOUT", "150");
    let host = test.host();
    let mut env = BTreeMap::new();
    env.insert("MCP_TEST_PID_FILE".to_owned(), pid_file.to_string_lossy().into_owned());
    let mut client = StdioClient::spawn(&host, "srv", &command, &args, &env, None)
        .await
        .expect("the stdio client spawns");
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the server runs before the stalled reply write"
    );
    let started = std::time::Instant::now();
    wait_until("the stalled reply write tears the connection down", || client.activity.is_closed())
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the handler's reply write settles at the connection budget, took {:?}",
        started.elapsed()
    );
    let pending = tokio::time::Instant::now() + Duration::from_secs(1);
    let response =
        tokio::time::timeout(Duration::from_secs(1), client.read_response(1, Some(pending)))
            .await
            .expect("the closed router answers at once");
    assert_eq!(
        response,
        Err("Connection closed".to_owned()),
        "the reply timeout closes the router"
    );
    wait_until("the reader to stop", || client.reader_is_stopped()).await;
    wait_until("the killed server is reaped", || rustix::process::test_kill_process(pid).is_err())
        .await;
}

#[tokio::test]
async fn a_stdio_request_on_a_closed_activity_tears_the_connection_down() {
    use std::collections::BTreeMap;

    use crate::transport::stdio::StdioClient;

    let temp = TempDir::new("stdio-closed-activity-teardown-it");
    let pid_file = temp.join("pid");
    let test = TestHost::new();
    let host = test.host();
    let mut env = BTreeMap::new();
    env.insert("MCP_TEST_PID_FILE".to_owned(), pid_file.to_string_lossy().into_owned());
    let args = vec!["-c".to_owned(), "echo $$ > \"$MCP_TEST_PID_FILE\"; exec sleep 60".to_owned()];
    let mut client = StdioClient::spawn(&host, "srv", "/bin/sh", &args, &env, None)
        .await
        .expect("the stdio client spawns");
    wait_until("the server pid file", || pid_file.exists()).await;
    let pid = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse::<u32>()
        .expect("server pid");
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).expect("pid fits in i32"))
        .expect("valid pid");
    assert!(
        rustix::process::test_kill_process(pid).is_ok(),
        "the server runs before the closed-activity request"
    );
    // Pins the defensive closed-activity invariant via a direct activity
    // close: a path that closed only the shared activity leaves the rest of
    // the connection live until a request runs, and the request must then
    // tear the rest of the connection down.
    client.activity.close();
    let result = client.request_full("tools/list", None, None).await;
    assert_eq!(result, Err("Connection closed".to_owned()));
    let pending = tokio::time::Instant::now() + Duration::from_secs(1);
    let response =
        tokio::time::timeout(Duration::from_secs(1), client.read_response(1, Some(pending)))
            .await
            .expect("the closed router answers at once");
    assert_eq!(
        response,
        Err("Connection closed".to_owned()),
        "the closed-activity request closes the router"
    );
    wait_until("the reader to stop", || client.reader_is_stopped()).await;
    wait_until("the killed server is reaped", || rustix::process::test_kill_process(pid).is_err())
        .await;
}

#[tokio::test]
async fn refresh_mcp_tools_bounds_a_held_client_lock_by_the_connect_budget() {
    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("refresh-held-lock-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let guard = client.lock().await;
    test.env("MCP_TIMEOUT", "150");
    let started = std::time::Instant::now();
    let report = tokio::time::timeout(
        Duration::from_secs(2),
        host.refresh_mcp_tools(&json!({"server": "srv"})),
    )
    .await
    .expect("the refresh lock wait is bounded by the connect budget")
    .expect("refresh result");
    assert_eq!(
        report,
        json!([{
            "server": "srv",
            "status": "error",
            "error": "MCP server timed out",
        }])
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the refresh returns at the connect budget instead of blocking"
    );
    assert!(client.try_lock().is_err(), "the held lock stays held by its owner");
    drop(guard);
    assert!(client.try_lock().is_ok(), "the timed-out refresh did not touch the held lock");
}

#[tokio::test]
async fn refresh_tools_after_connect_bounds_a_held_client_lock() {
    use crate::tools::{ToolsChanged, ToolsChangedNotice};

    let test = TestHost::new();
    let (_temp, host) = connected_stdio_fixture("refresh-after-connect-held-lock-it", &test).await;
    let client = host
        .read_servers()
        .iter()
        .find(|server| server.name == "srv")
        .and_then(|server| server.client.clone())
        .expect("the connected client");
    let guard = client.lock().await;
    test.env("MCP_TIMEOUT", "150");
    let (notice_tx, _notice_rx) = tokio::sync::mpsc::unbounded_channel();
    let tools_changed = ToolsChanged::new(notice_tx);
    let notice =
        ToolsChangedNotice { server: "srv".to_owned(), gate: tools_changed.gate(), owner: None };
    let started = std::time::Instant::now();
    let matched =
        tokio::time::timeout(Duration::from_secs(2), host.refresh_tools_after_connect(notice))
            .await
            .expect("the gate lock wait is bounded by the connect budget");
    assert!(!matched, "the held lock expires the gate check");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the gate wait returns at the connect budget instead of blocking"
    );
    drop(guard);
    assert!(client.try_lock().is_ok(), "the timed-out gate check leaves the lock to its owner");
}

#[tokio::test(start_paused = true)]
async fn refresh_tools_after_connect_loop_ends_at_the_connect_budget_while_connecting() {
    use crate::tools::{ToolsChanged, ToolsChangedNotice};

    let test = TestHost::new().env("MCP_TIMEOUT", "100");
    let host = McpHost::new(test.host());
    let _connecting = host.mark_connecting("ghost");
    let (notice_tx, _notice_rx) = tokio::sync::mpsc::unbounded_channel();
    let tools_changed = ToolsChanged::new(notice_tx);
    let notice =
        ToolsChangedNotice { server: "ghost".to_owned(), gate: tools_changed.gate(), owner: None };
    let started = tokio::time::Instant::now();
    let matched =
        tokio::time::timeout(Duration::from_secs(1), host.refresh_tools_after_connect(notice))
            .await
            .expect("the wait loop returns at its connect budget");
    assert!(!matched, "a connect that never lands settles false at the budget");
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "the wait loop ran to its deadline instead of returning early"
    );
}
