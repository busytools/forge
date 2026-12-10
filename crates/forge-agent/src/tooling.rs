//! Tool-call construction. 1:1 port of the front-of-tool helpers in
//! upstream's `agent-sdk/src/bridge/tooling.ts`.
//!
//! Two groups of helpers:
//! 1. Front-of-tool: `create_tool_call`, `tool_title`, `normalize_tool_kind`.
//! 2. Initial diff content: `edit_diff_content`.

use serde_json::{Value, json};

use forge_primitives::{ToolCall, ToolCallContent, ToolCallLocation};

/// Mirrors `normalizeToolKind`. Maps tool name to the typed
/// `ToolKind` consumed by a view's tool-card renderer.
fn normalize_tool_kind(name: &str) -> forge_primitives::ToolKind {
    use forge_primitives::ToolKind;
    match name {
        "Bash" => ToolKind::Execute,
        "Read" | "ReadMcpResource" => ToolKind::Read,
        "Write" | "Edit" => ToolKind::Edit,
        "Delete" => ToolKind::Delete,
        "Move" => ToolKind::Move,
        "Glob" | "Grep" => ToolKind::Search,
        "WebFetch" => ToolKind::Fetch,
        "ExitPlanMode" => ToolKind::SwitchMode,
        // "Task" / "Agent" fall through to the "think" default.
        _ => ToolKind::Think,
    }
}

/// Mirrors `toolTitle(name, input)`. Produces the human-friendly
/// title shown on the tool card header (e.g. Bash → command, Glob →
/// pattern + path, etc.).
fn tool_title(name: &str, input: &Value) -> String {
    let record = input.as_object();
    let s =
        |k: &str| -> &str { record.and_then(|r| r.get(k)).and_then(Value::as_str).unwrap_or("") };

    match name {
        "Bash" => {
            let command = s("command");
            if command.is_empty() { "Terminal".to_owned() } else { command.to_owned() }
        }
        "Glob" => {
            let pattern = s("pattern");
            let path = s("path");
            match (pattern.is_empty(), path.is_empty()) {
                (false, false) => format!("Glob {pattern} in {path}"),
                (false, true) => format!("Glob {pattern}"),
                (true, false) => format!("Glob {path}"),
                (true, true) => name.to_owned(),
            }
        }
        "WebFetch" => {
            let url = s("url");
            if url.is_empty() { name.to_owned() } else { format!("WebFetch {url}") }
        }
        "WebSearch" => {
            let query = s("query");
            if query.is_empty() { name.to_owned() } else { format!("WebSearch {query}") }
        }
        "Read" | "Write" | "Edit" | "Delete" => {
            let file_path = s("file_path");
            if file_path.is_empty() { name.to_owned() } else { format!("{name} {file_path}") }
        }
        "Move" => {
            let from = s("from_path");
            let to = s("to_path");
            match (from.is_empty(), to.is_empty()) {
                (false, false) => format!("Move {from} -> {to}"),
                (false, true) => format!("Move {from}"),
                (true, false) => format!("Move {to}"),
                (true, true) => name.to_owned(),
            }
        }
        "LSP" => {
            let operation = s("operation");
            let file_path = s("filePath");
            match (operation.is_empty(), file_path.is_empty()) {
                (false, false) => format!("LSP {operation} {file_path}"),
                (false, true) => format!("LSP {operation}"),
                (true, false) => format!("LSP {file_path}"),
                (true, true) => name.to_owned(),
            }
        }
        "PushNotification" => {
            let message = s("message");
            if message.is_empty() { name.to_owned() } else { format!("PushNotification {message}") }
        }
        "ReadMcpResource" => {
            let uri = s("uri");
            let server = s("server");
            match (server.is_empty(), uri.is_empty()) {
                (false, false) => format!("ReadMcpResource {server} {uri}"),
                (true, false) => format!("ReadMcpResource {uri}"),
                _ => name.to_owned(),
            }
        }
        // ToolSearch surfaces with two wire shapes that both render
        // as the same card: the server `ServerToolUse` discriminator
        // (`tool_search_tool_regex` / `_bm25`) AND the CLIENT tool_use
        // a forge agent calls via deferred tools (wire name literal
        // `"ToolSearch"`, input `{query, max_results}`). Pair them in
        // one arm so the title carries the query regardless of which
        // side of the wire the call comes from. Mirror of
        // `theme::tool_name_label`'s `"ToolSearch" |
        // "tool_search_tool_regex" | "tool_search_tool_bm25"` pairing.
        "ToolSearch" | "tool_search_tool_regex" | "tool_search_tool_bm25" => {
            let query = s("query");
            if query.is_empty() { "ToolSearch".to_owned() } else { format!("ToolSearch {query}") }
        }
        "web_search" => {
            let query = s("query");
            if query.is_empty() { "WebSearch".to_owned() } else { format!("WebSearch {query}") }
        }
        // Wire shape: `{skill: "<name>", args?: "<free text>"}`. The
        // args ride the title like Bash's command; the render clips.
        "Skill" => {
            let skill = s("skill");
            if skill.is_empty() {
                name.to_owned()
            } else {
                let args = s("args");
                if args.is_empty() {
                    format!("Skill {skill}")
                } else {
                    format!("Skill {skill} {args}")
                }
            }
        }
        "web_fetch" => {
            let url = s("url");
            if url.is_empty() { "WebFetch".to_owned() } else { format!("WebFetch {url}") }
        }
        "advisor" => {
            let query = s("query");
            if query.is_empty() { "Advisor".to_owned() } else { format!("Advisor {query}") }
        }
        _ => name.to_owned(),
    }
}

/// Mirrors `editDiffContent(name, input)` - initial diff content for
/// Edit / Write tool cards (before the result lands). Empty Vec for
/// other tools.
fn edit_diff_content(name: &str, input: &Value) -> Vec<ToolCallContent> {
    let Some(record) = input.as_object() else {
        return Vec::new();
    };
    let s = |k: &str| record.get(k).and_then(Value::as_str).unwrap_or("");
    let file_path = s("file_path");
    if file_path.is_empty() {
        return Vec::new();
    }

    if name == "Edit" {
        let old_text = s("old_string");
        let new_text = s("new_string");
        if old_text.is_empty() && new_text.is_empty() {
            return Vec::new();
        }
        return vec![ToolCallContent::Diff {
            new_path: file_path.to_owned(),
            old: old_text.to_owned(),
            new: new_text.to_owned(),
            repository: None,
        }];
    }
    if name == "Write" {
        let new_text = s("content");
        if new_text.is_empty() {
            return Vec::new();
        }
        return vec![ToolCallContent::Diff {
            new_path: file_path.to_owned(),
            old: String::new(),
            new: new_text.to_owned(),
            repository: None,
        }];
    }
    Vec::new()
}

/// Mirrors `createToolCall(toolUseId, name, input, parentToolUseId)`.
/// Builds the rich `ToolCall` envelope upstream emits when the
/// assistant first invokes a tool.
pub fn create_tool_call(
    tool_use_id: &str,
    name: &str,
    input: &Value,
    parent_tool_use_id: Option<&str>,
) -> ToolCall {
    let file_path = input.as_object().and_then(|r| r.get("file_path")).and_then(Value::as_str);
    let locations = file_path.map(|p| vec![ToolCallLocation::new(p)]).unwrap_or_default();
    let meta = json!({
        "claudeCode": {
            "toolName": name,
            "parentToolUseId": parent_tool_use_id,
        }
    });

    ToolCall {
        tool_call_id: tool_use_id.to_owned(),
        title: tool_title(name, input),
        kind: normalize_tool_kind(name),
        status: forge_primitives::ToolCallStatus::Pending,
        content: edit_diff_content(name, input),
        raw_input: Some(input.clone()),
        raw_output: None,
        output_metadata: None,
        task_metadata: None,
        locations,
        meta: Some(meta),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn create_tool_call_titles_per_tool() {
        use forge_primitives::ToolKind;
        let bash = create_tool_call("tu1", "Bash", &json!({"command": "ls"}), None);
        assert_eq!(bash.title, "ls");
        assert_eq!(bash.kind, ToolKind::Execute);

        let read = create_tool_call("tu2", "Read", &json!({"file_path": "/x"}), None);
        assert_eq!(read.title, "Read /x");
        assert_eq!(read.kind, ToolKind::Read);

        let glob =
            create_tool_call("tu3", "Glob", &json!({"pattern": "*.rs", "path": "src"}), None);
        assert_eq!(glob.title, "Glob *.rs in src");
        assert_eq!(glob.kind, ToolKind::Search);

        let task = create_tool_call("tu4", "Task", &json!({}), None);
        assert_eq!(task.kind, ToolKind::Think);
    }

    /// Server-side tools (`ServerToolUse` wire blocks) - the wire `name`
    /// is the discriminator literal (e.g. `tool_search_tool_regex`,
    /// `web_search`). Without a tool_title arm the title falls back to
    /// the raw wire name and the card body is empty - the LLM's query
    /// is invisible. Pull the relevant input field (query / url) so the
    /// card carries it.
    #[test]
    fn create_tool_call_titles_server_tools_carry_query_or_url() {
        let regex = create_tool_call(
            "stu1",
            "tool_search_tool_regex",
            &json!({"query": "select:CronList"}),
            None,
        );
        assert_eq!(regex.title, "ToolSearch select:CronList");

        let bm25 = create_tool_call(
            "stu2",
            "tool_search_tool_bm25",
            &json!({"query": "notebook jupyter"}),
            None,
        );
        assert_eq!(bm25.title, "ToolSearch notebook jupyter");

        let web_search =
            create_tool_call("stu3", "web_search", &json!({"query": "rust async"}), None);
        assert_eq!(web_search.title, "WebSearch rust async");

        let web_fetch =
            create_tool_call("stu4", "web_fetch", &json!({"url": "https://example.com"}), None);
        assert_eq!(web_fetch.title, "WebFetch https://example.com");

        let advisor =
            create_tool_call("stu5", "advisor", &json!({"query": "how to handle X"}), None);
        assert_eq!(advisor.title, "Advisor how to handle X");
    }

    /// The CLI's Skill tool_use input is a `skill` name plus optional
    /// free-text `args` (live shape, reference-captures/skill.jsonl and
    /// the maintainer's own transcripts). Without an arm the title fell back to
    /// the bare "Skill", so the L1 card header and the L2 group child
    /// row carried no argument information.
    #[test]
    fn create_tool_call_titles_skill_carries_skill_name_and_args() {
        let with_args = create_tool_call(
            "tu_s1",
            "Skill",
            &json!({"skill": "review-loop", "args": "661"}),
            None,
        );
        assert_eq!(with_args.title, "Skill review-loop 661");

        let name_only = create_tool_call("tu_s2", "Skill", &json!({"skill": "code-review"}), None);
        assert_eq!(name_only.title, "Skill code-review");

        let empty = create_tool_call("tu_s3", "Skill", &json!({}), None);
        assert_eq!(empty.title, "Skill");
        assert!(
            !empty.title.ends_with(' '),
            "empty-input title must not end with whitespace; got {:?}",
            empty.title,
        );
    }

    /// Delete and Move arms per issue #848. UNVERIFIED wire shapes:
    /// zero live traffic, no reference capture, and no tool definition
    /// in the CLI bundle - the field names follow the issue's spec, and
    /// a mismatch renders the bare name exactly as the missing arm did.
    #[test]
    fn create_tool_call_titles_delete_and_move_carry_paths() {
        let delete = create_tool_call("tu_d1", "Delete", &json!({"file_path": "/x/f.rs"}), None);
        assert_eq!(delete.title, "Delete /x/f.rs");
        assert_eq!(create_tool_call("tu_d2", "Delete", &json!({}), None).title, "Delete");

        let move_both = create_tool_call(
            "tu_m1",
            "Move",
            &json!({"from_path": "/a/old.rs", "to_path": "/b/new.rs"}),
            None,
        );
        assert_eq!(move_both.title, "Move /a/old.rs -> /b/new.rs");
        assert_eq!(create_tool_call("tu_m2", "Move", &json!({}), None).title, "Move",);
    }

    /// LSP and PushNotification shapes from the reference captures
    /// (lsp.jsonl: operation + filePath + line/character;
    /// push_notification.jsonl: message + status). The title carries
    /// the discriminative fields and drops the positional ones.
    #[test]
    fn create_tool_call_titles_lsp_and_push_notification_carry_payload() {
        let lsp = create_tool_call(
            "tu_l1",
            "LSP",
            &json!({
                "operation": "documentSymbol",
                "filePath": "crates/forge-primitives/src/messages.rs",
                "line": 1,
                "character": 1,
            }),
            None,
        );
        assert_eq!(lsp.title, "LSP documentSymbol crates/forge-primitives/src/messages.rs");

        let push = create_tool_call(
            "tu_p1",
            "PushNotification",
            &json!({"message": "reference capture: forge wire shape probe", "status": "proactive"}),
            None,
        );
        assert_eq!(push.title, "PushNotification reference capture: forge wire shape probe");

        assert_eq!(create_tool_call("tu_l2", "LSP", &json!({}), None).title, "LSP");
        assert_eq!(
            create_tool_call("tu_p2", "PushNotification", &json!({}), None).title,
            "PushNotification",
        );
    }

    /// CLIENT-side `ToolSearch` (deferred-tools tool a forge agent
    /// calls itself; wire name is the literal `"ToolSearch"`, not
    /// the server `tool_search_tool_*` discriminator). Locks the
    /// client-name -> query-arm pairing - without it the card
    /// renders `\u{2316} ToolSearch ToolSearch` (duplicated label,
    /// since the generic fallback returns the bare name) and the
    /// user can't see the query the LLM searched for.
    #[test]
    fn create_tool_call_titles_client_tool_search_carries_query() {
        let with_query = create_tool_call(
            "tu_client_ts",
            "ToolSearch",
            &json!({"query": "schedule cron recurring"}),
            None,
        );
        assert_eq!(with_query.title, "ToolSearch schedule cron recurring");

        // Empty-query: stable title, no trailing space.
        let empty = create_tool_call("tu_client_ts2", "ToolSearch", &json!({}), None);
        assert_eq!(empty.title, "ToolSearch");
        assert!(
            !empty.title.ends_with(' '),
            "empty-query title must not end with whitespace; got {:?}",
            empty.title,
        );
    }

    #[test]
    fn create_tool_call_locations_from_file_path() {
        let r = create_tool_call("tu", "Edit", &json!({"file_path": "/foo"}), None);
        assert_eq!(r.locations.len(), 1);
        assert_eq!(r.locations[0].path, std::path::PathBuf::from("/foo"));
    }

    #[test]
    fn edit_initial_content_is_diff() {
        let r = create_tool_call(
            "tu",
            "Edit",
            &json!({"file_path": "/f", "old_string": "a", "new_string": "b"}),
            None,
        );
        assert_eq!(r.content.len(), 1);
        let ToolCallContent::Diff { old, new, .. } = &r.content[0] else { panic!("expected diff") };
        assert_eq!(old, "a");
        assert_eq!(new, "b");
    }

    #[test]
    fn write_initial_content_is_full_diff() {
        let r =
            create_tool_call("tu", "Write", &json!({"file_path": "/f", "content": "hello"}), None);
        assert_eq!(r.content.len(), 1);
        let ToolCallContent::Diff { old, new, .. } = &r.content[0] else { panic!() };
        assert_eq!(old, "");
        assert_eq!(new, "hello");
    }
}
