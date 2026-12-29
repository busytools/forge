//! The frontmatter YAML reader the skill loaders use: the reference's
//! measured parsing rules, adapted from the code that carries them today.
//!
//! It parses a `---` frontmatter block into a JSON value, a strict parse
//! first and the reference's quote-lossy rewrite when the strict parse fails,
//! so the edge shapes the reference accepts and rejects stay identical.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

/// The reference's hook event list (`Kf`), including the events the port's
/// hook engine parses but never fires.
const HOOK_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PostToolBatch",
    "Notification",
    "UserPromptSubmit",
    "UserPromptExpansion",
    "SessionStart",
    "SessionEnd",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "PreModelSwitch",
    "PostModelSwitch",
    "PermissionRequest",
    "PermissionDenied",
    "Setup",
    "TeammateIdle",
    "TaskCreated",
    "TaskCompleted",
    "Elicitation",
    "ElicitationResult",
    "ConfigChange",
    "WorktreeCreate",
    "WorktreeRemove",
    "InstructionsLoaded",
    "CwdChanged",
    "FileChanged",
    "DirectoryAdded",
    "MessageDisplay",
];

const GUARD_EVENTS: &[&str] = &["PreToolUse", "PermissionRequest"];
const TOP_LEVEL_UNSCANNED: &[&str] = &["metadata", "mcpServers", "lspServers"];
const HOOK_TYPES: &[&str] = &["command", "prompt", "agent", "http", "mcp_tool"];
const SHELLS: &[&str] = &["bash", "powershell"];

/// The validated hooks a skill frontmatter declares.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillHooks {
    /// The normalized hooks map, `None` when the frontmatter declares none or
    /// the hooks failed validation.
    pub hooks: Option<Value>,
    /// True when the validator rejects the hooks or guard: a truthy
    /// non-object `hooks` value (including an array, even an empty one), a
    /// matcher object in the event slot, an invalid
    /// `PreToolUse`/`PermissionRequest` guard-event shape, or a
    /// `PreToolUse`/`PermissionRequest` guard anywhere outside a valid
    /// guard-event matcher list (including nested under another event or at
    /// the top level as a non-empty top-level key). Under a listed
    /// non-guard event, a malformed matcher entry carrying a guard is
    /// dropped with the entry rather than setting this flag. Falsy `hooks`
    /// values (`false`, `0`, `""`, null) and an empty top-level guard
    /// (`PreToolUse: []`) are absent, not unloadable. When true the hooks
    /// are dropped and the skill's `allowed-tools` are cleared too, so a
    /// caller carrying this flag must drop both.
    pub unloadable: bool,
}

impl SkillHooks {
    fn absent() -> Self {
        Self { hooks: None, unloadable: false }
    }

    fn unloadable() -> Self {
        Self { hooks: None, unloadable: true }
    }
}

/// The reference's skill loader validation: returns the `SkillHooks` with
/// the normalized hooks map (`None` when absent or dropped) and the
/// `unloadable` flag; see `SkillHooks::unloadable` for what sets the flag
/// and what a caller carrying it must drop.
pub fn parse_skill_hooks_frontmatter(text: &str) -> SkillHooks {
    let Some(block) = super::frontmatter::frontmatter_block(text) else {
        return SkillHooks::absent();
    };
    let Some(root) = parse_document_with_rewrite(&block) else {
        return SkillHooks::absent();
    };
    let Some(map) = root.as_object() else {
        return SkillHooks::absent();
    };
    validate_skill_hooks(map)
}

/// `sAr`: validates a frontmatter map's `hooks` value.
fn validate_skill_hooks(frontmatter: &Map<String, Value>) -> SkillHooks {
    if top_level_guard(frontmatter) {
        return SkillHooks::unloadable();
    }
    let Some(hooks_value) = frontmatter.get("hooks") else {
        return SkillHooks::absent();
    };
    // The reference tests `!e.hooks` first: false, 0, "", null are absent.
    if !js_truthy(hooks_value) {
        return SkillHooks::absent();
    }
    // `YJ`: a matcher object in the event slot is an unloadable guard.
    if is_matcher_object(hooks_value)
        || hooks_value.as_array().is_some_and(|entries| entries.iter().any(is_matcher_object))
    {
        return SkillHooks::unloadable();
    }
    let Some(events) = hooks_value.as_object() else {
        // H3 rejects a non-object hooks value.
        return SkillHooks::unloadable();
    };
    let mut normalized = Map::new();
    for (event, entries_value) in events {
        let guard_event = GUARD_EVENTS.contains(&event.as_str());
        if !HOOK_EVENTS.contains(&event.as_str()) {
            if spe_has_guard(entries_value, 3, entries_value.as_array().is_none(), false) {
                return SkillHooks::unloadable();
            }
            continue;
        }
        let Some(entries) = entries_value.as_array() else {
            if guard_event && !entries_value.is_null() {
                return SkillHooks::unloadable();
            }
            if spe_has_guard(entries_value, 3, false, false) {
                return SkillHooks::unloadable();
            }
            continue;
        };
        let mut matchers = Vec::new();
        for entry in entries {
            if spe_has_guard(entry, 3, false, false) {
                if guard_event {
                    return SkillHooks::unloadable();
                }
                continue;
            }
            let Some(matcher) = entry.as_object() else {
                if guard_event {
                    return SkillHooks::unloadable();
                }
                continue;
            };
            if matcher.get("matcher").is_some_and(|value| !value.is_string()) {
                if guard_event {
                    return SkillHooks::unloadable();
                }
                continue;
            }
            let Some(hooks) = matcher.get("hooks").and_then(Value::as_array) else {
                if guard_event {
                    return SkillHooks::unloadable();
                }
                continue;
            };
            let mut normalized_hooks = Vec::new();
            for hook in hooks {
                match validate_hook_entry(hook) {
                    Ok(entry) => normalized_hooks.push(entry),
                    Err(()) => {
                        if guard_event {
                            return SkillHooks::unloadable();
                        }
                    }
                }
            }
            let mut normalized_matcher = Map::new();
            if let Some(value) = matcher.get("matcher") {
                normalized_matcher.insert("matcher".to_owned(), value.clone());
            }
            normalized_matcher.insert("hooks".to_owned(), Value::Array(normalized_hooks));
            matchers.push(Value::Object(normalized_matcher));
        }
        normalized.insert(event.clone(), Value::Array(matchers));
    }
    SkillHooks { hooks: Some(Value::Object(normalized)), unloadable: false }
}

/// `k6`: a `PreToolUse`/`PermissionRequest` hook declared outside `hooks` (or
/// under an unknown nested key) makes the whole skill's hooks unloadable.
fn top_level_guard(frontmatter: &Map<String, Value>) -> bool {
    if has_guard_key(frontmatter) {
        return true;
    }
    frontmatter.iter().any(|(key, value)| {
        if key == "hooks" || TOP_LEVEL_UNSCANNED.contains(&key.as_str()) {
            return false;
        }
        spe_has_guard(value, 3, !HOOK_EVENTS.contains(&key.as_str()), false)
    })
}

fn has_guard_key(map: &Map<String, Value>) -> bool {
    map.iter().any(|(key, value)| GUARD_EVENTS.contains(&key.as_str()) && !guard_value_empty(value))
}

fn guard_value_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `qJ`: a hook matcher object, which must not sit where an event's matcher
/// array belongs.
fn is_matcher_object(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    if !map.contains_key("matcher") && map.keys().any(|key| HOOK_EVENTS.contains(&key.as_str())) {
        return false;
    }
    match map.get("hooks") {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(hooks)) => {
            map.contains_key("matcher") || hooks.get("type").is_some_and(Value::is_string)
        }
        _ => false,
    }
}

/// `Spe`: whether a value holds a `PreToolUse`/`PermissionRequest` hook in the
/// shape the reference's unloadable guard looks for.
fn spe_has_guard(value: &Value, depth: u8, matchers_count: bool, in_hooks_list: bool) -> bool {
    if let Some(map) = value.as_object()
        && has_guard_key(map)
    {
        return true;
    }
    if matchers_count && is_matcher_object(value) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    match value {
        Value::Array(items) => {
            items.iter().any(|item| spe_has_guard(item, depth - 1, matchers_count, in_hooks_list))
        }
        Value::Object(map) => {
            if in_hooks_list && map.get("type").is_some_and(Value::is_string) {
                return false;
            }
            map.iter().any(|(key, child)| {
                if TOP_LEVEL_UNSCANNED.contains(&key.as_str()) {
                    return false;
                }
                let child_matchers = matchers_count && !HOOK_EVENTS.contains(&key.as_str());
                let child_in_hooks = key == "hooks" && child.is_array();
                spe_has_guard(child, depth - 1, child_matchers, child_in_hooks)
            })
        }
        _ => false,
    }
}

/// `rd`/`tEe`: one hook entry against the command/prompt/agent/http/mcp_tool
/// schema, returning the normalized entry (unknown keys stripped).
fn validate_hook_entry(value: &Value) -> Result<Value, ()> {
    let Some(map) = value.as_object() else {
        return Err(());
    };
    let Some(kind) = map.get("type").and_then(Value::as_str) else {
        return Err(());
    };
    if !HOOK_TYPES.contains(&kind) {
        return Err(());
    }
    let mut out = Map::new();
    out.insert("type".to_owned(), Value::String(kind.to_owned()));
    for key in ["if", "statusMessage"] {
        if let Some(value) = map.get(key) {
            if !value.is_string() {
                return Err(());
            }
            out.insert(key.to_owned(), value.clone());
        }
    }
    if let Some(value) = map.get("timeout") {
        let Some(seconds) = value.as_f64() else {
            return Err(());
        };
        if seconds <= 0.0 {
            return Err(());
        }
        out.insert("timeout".to_owned(), value.clone());
    }
    if let Some(value) = map.get("once") {
        if !value.is_boolean() {
            return Err(());
        }
        out.insert("once".to_owned(), value.clone());
    }
    match kind {
        "command" => {
            let Some(command) = map.get("command").filter(|value| value.is_string()) else {
                return Err(());
            };
            out.insert("command".to_owned(), command.clone());
            if let Some(value) = map.get("args") {
                let Some(items) = value.as_array() else {
                    return Err(());
                };
                if !items.iter().all(Value::is_string) {
                    return Err(());
                }
                out.insert("args".to_owned(), value.clone());
            }
            if let Some(value) = map.get("shell") {
                let Some(shell) = value.as_str() else {
                    return Err(());
                };
                if !SHELLS.contains(&shell) {
                    return Err(());
                }
                out.insert("shell".to_owned(), value.clone());
            }
            for key in ["async", "asyncRewake"] {
                if let Some(value) = map.get(key) {
                    if !value.is_boolean() {
                        return Err(());
                    }
                    out.insert(key.to_owned(), value.clone());
                }
            }
            for key in ["rewakeMessage", "rewakeSummary"] {
                if let Some(value) = map.get(key) {
                    let Some(text) = value.as_str() else {
                        return Err(());
                    };
                    if text.is_empty() {
                        return Err(());
                    }
                    out.insert(key.to_owned(), value.clone());
                }
            }
        }
        "prompt" | "agent" => {
            let Some(prompt) = map.get("prompt").filter(|value| value.is_string()) else {
                return Err(());
            };
            out.insert("prompt".to_owned(), prompt.clone());
            if let Some(value) = map.get("model") {
                if !value.is_string() {
                    return Err(());
                }
                out.insert("model".to_owned(), value.clone());
            }
            if kind == "prompt"
                && let Some(value) = map.get("continueOnBlock")
            {
                if !value.is_boolean() {
                    return Err(());
                }
                out.insert("continueOnBlock".to_owned(), value.clone());
            }
        }
        "http" => {
            let Some(url) = map.get("url").filter(|value| value.is_string()) else {
                return Err(());
            };
            out.insert("url".to_owned(), url.clone());
            if let Some(value) = map.get("headers") {
                let Some(headers) = value.as_object() else {
                    return Err(());
                };
                if !headers.values().all(Value::is_string) {
                    return Err(());
                }
                out.insert("headers".to_owned(), value.clone());
            }
            if let Some(value) = map.get("allowedEnvVars") {
                let Some(items) = value.as_array() else {
                    return Err(());
                };
                if !items.iter().all(Value::is_string) {
                    return Err(());
                }
                out.insert("allowedEnvVars".to_owned(), value.clone());
            }
        }
        "mcp_tool" => {
            let Some(server) = map.get("server").filter(|value| value.is_string()) else {
                return Err(());
            };
            let Some(tool) = map.get("tool").filter(|value| value.is_string()) else {
                return Err(());
            };
            out.insert("server".to_owned(), server.clone());
            out.insert("tool".to_owned(), tool.clone());
            if let Some(value) = map.get("input") {
                if !value.is_object() {
                    return Err(());
                }
                out.insert("input".to_owned(), value.clone());
            }
        }
        _ => return Err(()),
    }
    Ok(Value::Object(out))
}

/// Nesting bound for the reader and its flow parser: crafted frontmatter
/// must not recurse the stack to death.
const MAX_YAML_DEPTH: usize = 64;

/// Cumulative limit on the nodes and string bytes anchor storage and alias
/// expansion may copy: a small frontmatter whose aliases double repeatedly
/// must not blow memory.
const MAX_YAML_EXPANSION: usize = 262_144;

/// The longest a single flow collection or quoted scalar may grow while it
/// collects continuation lines.
const MAX_YAML_EXTENSION_BYTES: usize = 256 * 1024;

/// The most characters one flow collection or quoted scalar may rescan while
/// re-checking whether it is complete; without it the per-line rescan is
/// quadratic in the input size.
const MAX_YAML_SCAN_WORK: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
struct Line {
    indent: usize,
    text: String,
}

#[derive(Clone, Debug, Default)]
struct Properties {
    anchor: Option<String>,
    tag: Option<String>,
}

/// YAML's own surrounding whitespace for a plain scalar: space and tab only.
/// Every other character, including NEL, NBSP, U+202F, U+3000, VT and the
/// BOM, is scalar content and stays verbatim (measured 2026-12-21).
fn yaml_trim(text: &str) -> &str {
    text.trim_matches(is_yaml_space)
}

fn yaml_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_yaml_space)
}

fn yaml_trim_end(text: &str) -> &str {
    text.trim_end_matches(is_yaml_space)
}

fn is_yaml_space(character: char) -> bool {
    matches!(character, ' ' | '\t')
}

struct Yaml<'a> {
    lines: Vec<Line>,
    pos: usize,
    raw: Vec<&'a str>,
    anchors: HashMap<String, Value>,
    expansion_budget: usize,
}

impl<'a> Yaml<'a> {
    fn new(block: &'a str) -> Self {
        let mut lines = Vec::new();
        let mut raw = Vec::new();
        for source in block.lines() {
            let source = source.trim_end_matches('\r');
            raw.push(source);
            let mut indent = 0;
            let mut first = source.len();
            for (index, character) in source.char_indices() {
                match character {
                    ' ' => indent += 1,
                    '\t' => indent += 2,
                    _ => {
                        first = index;
                        break;
                    }
                }
            }
            let text = yaml_trim_end(&source[first..]).to_owned();
            lines.push(Line { indent, text });
        }
        Self { lines, pos: 0, raw, anchors: HashMap::new(), expansion_budget: MAX_YAML_EXPANSION }
    }

    fn ignorable(line: &Line) -> bool {
        let trimmed = yaml_trim(&line.text);
        trimmed.is_empty() || trimmed.starts_with('#')
    }

    fn skip_ignorable(&mut self) {
        while self.lines.get(self.pos).is_some_and(Self::ignorable) {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<Line> {
        self.skip_ignorable();
        self.lines.get(self.pos).cloned()
    }

    fn parse_document(&mut self) -> Option<Value> {
        self.skip_ignorable();
        if self.pos >= self.lines.len() {
            return Some(Value::Null);
        }
        let indent = self.lines[self.pos].indent;
        let value = self.parse_node(indent, 0)?;
        self.skip_ignorable();
        if self.pos < self.lines.len() {
            return None;
        }
        Some(value)
    }

    fn parse_node(&mut self, indent: usize, depth: usize) -> Option<Value> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        let line = self.peek()?;
        if line.indent < indent {
            return None;
        }
        let indent = line.indent;
        let (props, rest) = take_properties(&line.text)?;
        let has_props = props.anchor.is_some() || props.tag.is_some();
        if rest.starts_with('{') || rest.starts_with('[') {
            self.pos += 1;
            let value = self.parse_flow_from_lines(rest, depth)?;
            return self.finish_props(props, value);
        }
        if is_sequence_line(&line.text) {
            return self.parse_sequence(indent, depth);
        }
        if !has_props && (is_explicit_key_line(&line.text) || split_key(&line.text).is_some()) {
            return self.parse_mapping(indent, depth);
        }
        self.pos += 1;
        self.parse_node_value(&line, props, rest, indent, depth)
    }

    fn parse_node_value(
        &mut self,
        _line: &Line,
        props: Properties,
        rest: &str,
        indent: usize,
        depth: usize,
    ) -> Option<Value> {
        if rest.is_empty() {
            let value = self.parse_nested_value(indent, depth)?;
            return self.finish_props(props, value);
        }
        if let Some(after) = rest.strip_prefix('*') {
            let value = self.resolve_alias_block(after)?;
            return self.finish_props(props, value);
        }
        if let Some(quote) = rest.chars().next().filter(|character| matches!(character, '"' | '\''))
        {
            let folded = self.fold_quoted_scalar(rest, quote, indent, false)?;
            let value = Value::String(parse_quoted_text(&folded, quote)?);
            return self.finish_props(props, value);
        }
        if matches!(rest.chars().next(), Some('|' | '>')) {
            let text = self.parse_block_scalar(indent, rest)?;
            return self.finish_props(props, Value::String(text));
        }
        let uncommented = strip_plain_comment(rest);
        if yaml_trim(uncommented).is_empty() {
            let value = self.parse_nested_value(indent, depth)?;
            return self.finish_props(props, value);
        }
        let folded = self.fold_plain_scalar(yaml_trim_end(uncommented), indent, false);
        if !validate_block_plain(&folded) {
            return None;
        }
        let value = plain_scalar_value(yaml_trim(&folded), props.tag.as_deref())?;
        if !self.store_anchor(props.anchor, &value) {
            return None;
        }
        Some(value)
    }

    fn parse_mapping(&mut self, indent: usize, depth: usize) -> Option<Value> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        let map = self.parse_mapping_entries(indent, depth, None)?;
        Some(Value::Object(map))
    }

    fn parse_mapping_entries(
        &mut self,
        indent: usize,
        depth: usize,
        first: Option<FirstEntry>,
    ) -> Option<Map<String, Value>> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        let mut map = Map::new();
        let mut explicit = HashSet::new();
        let mut pending = first;
        loop {
            let entry = if let Some(first) = pending.take() {
                first
            } else {
                let Some(line) = self.peek() else {
                    break;
                };
                if line.indent < indent {
                    break;
                }
                if line.indent > indent || is_sequence_line(&line.text) {
                    return None;
                }
                if is_explicit_key_line(&line.text) {
                    self.pos += 1;
                    let key = parse_explicit_key(&line.text)?;
                    let value = if let Some(next) = self.peek() {
                        if next.indent == indent && is_explicit_value_line(&next.text) {
                            self.pos += 1;
                            let raw_after = &next.text[1..];
                            let value_text = yaml_trim_start(raw_after);
                            let offset = next.text.len() - value_text.len();
                            let value_column = indent + offset;
                            self.parse_entry_value(
                                value_text,
                                indent,
                                value_column,
                                depth + 1,
                                true,
                            )?
                        } else {
                            Value::Null
                        }
                    } else {
                        Value::Null
                    };
                    insert_entry(&mut map, &mut explicit, key, value);
                    continue;
                }
                let (key, value_text, offset) = split_key_with_offset(&line.text)?;
                self.pos += 1;
                FirstEntry { key, value_text, value_column: indent + offset }
            };
            let value = self.parse_entry_value(
                &entry.value_text,
                indent,
                entry.value_column,
                depth + 1,
                false,
            )?;
            insert_entry(&mut map, &mut explicit, entry.key, value);
        }
        Some(map)
    }

    fn parse_entry_value(
        &mut self,
        value_text: &str,
        key_indent: usize,
        value_column: usize,
        depth: usize,
        allow_compact_sequence: bool,
    ) -> Option<Value> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        let value_text = yaml_trim_end(value_text);
        let (props, rest) = take_properties(value_text)?;
        if rest.is_empty() {
            let value = self.parse_nested_value(key_indent, depth)?;
            return self.finish_props(props, value);
        }
        if rest.starts_with('{') || rest.starts_with('[') {
            let value = self.parse_flow_from_lines(rest, depth)?;
            return self.finish_props(props, value);
        }
        if let Some(after) = rest.strip_prefix('*') {
            let value = self.resolve_alias_block(after)?;
            return self.finish_props(props, value);
        }
        if let Some(quote) = rest.chars().next().filter(|character| matches!(character, '"' | '\''))
        {
            let folded = self.fold_quoted_scalar(rest, quote, key_indent, true)?;
            let value = Value::String(parse_quoted_text(&folded, quote)?);
            return self.finish_props(props, value);
        }
        if matches!(rest.chars().next(), Some('|' | '>')) {
            let text = self.parse_block_scalar(key_indent, rest)?;
            return self.finish_props(props, Value::String(text));
        }
        if allow_compact_sequence && is_sequence_line(rest) {
            let value = self.parse_sequence_with_first(value_column, depth + 1, Some(rest))?;
            return self.finish_props(props, value);
        }
        let uncommented = strip_plain_comment(rest);
        if yaml_trim(uncommented).is_empty() {
            let value = self.parse_nested_value(key_indent, depth)?;
            return self.finish_props(props, value);
        }
        if !validate_block_plain(uncommented) {
            return None;
        }
        let folded = self.fold_plain_scalar(yaml_trim_end(uncommented), key_indent, true);
        let value = plain_scalar_value(yaml_trim(&folded), props.tag.as_deref())?;
        if !self.store_anchor(props.anchor, &value) {
            return None;
        }
        Some(value)
    }

    fn parse_nested_value(&mut self, key_indent: usize, depth: usize) -> Option<Value> {
        if let Some(next) = self.peek() {
            if next.indent > key_indent {
                return self.parse_node(next.indent, depth + 1);
            }
            if next.indent == key_indent
                && (is_sequence_line(&next.text)
                    || next.text.starts_with('{')
                    || next.text.starts_with('['))
            {
                return self.parse_node(key_indent, depth + 1);
            }
        }
        Some(Value::Null)
    }

    fn finish_props(&mut self, props: Properties, value: Value) -> Option<Value> {
        let value = apply_tag(props.tag.as_deref(), value)?;
        if !self.store_anchor(props.anchor, &value) {
            return None;
        }
        Some(value)
    }

    /// Stores an anchor's value only if its node and byte cost fits the
    /// expansion budget; `false` means the budget is spent and the parse fails.
    fn store_anchor(&mut self, anchor: Option<String>, value: &Value) -> bool {
        if let Some(anchor) = anchor {
            let cost = value_cost(value);
            if cost > self.expansion_budget {
                return false;
            }
            self.expansion_budget -= cost;
            self.anchors.insert(anchor, value.clone());
        }
        true
    }

    fn resolve_alias_block(&mut self, after: &str) -> Option<Value> {
        let (name, rest) = read_alias_name(after)?;
        let trailing = yaml_trim_start(rest);
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return None;
        }
        let cost = value_cost(self.anchors.get(name)?);
        if cost > self.expansion_budget {
            return None;
        }
        self.expansion_budget -= cost;
        Some(self.anchors.get(name)?.clone())
    }

    fn parse_flow_from_lines(&mut self, first: &str, depth: usize) -> Option<Value> {
        let mut combined = yaml_trim(first).to_owned();
        let mut work = 0usize;
        loop {
            work = work.saturating_add(combined.chars().count());
            if work > MAX_YAML_SCAN_WORK || combined.len() > MAX_YAML_EXTENSION_BYTES {
                return None;
            }
            match flow_status(&combined) {
                FlowState::Open => {
                    let text = self.lines.get(self.pos)?.text.clone();
                    self.pos += 1;
                    let trimmed = yaml_trim_start(&text);
                    if combined.len() + 1 + trimmed.len() > MAX_YAML_EXTENSION_BYTES {
                        return None;
                    }
                    combined.push('\n');
                    combined.push_str(trimmed);
                }
                FlowState::Closed => {
                    let mut parser = FlowParser {
                        chars: combined.chars().collect(),
                        pos: 0,
                        anchors: &mut self.anchors,
                        budget: &mut self.expansion_budget,
                    };
                    return parser.parse_complete(depth);
                }
                FlowState::Invalid => return None,
            }
        }
    }

    /// Whether a line at `line_indent` continues a scalar begun at
    /// `base_indent`: a scalar that starts on the key's own line needs a
    /// deeper continuation, while one begun on the following line also
    /// accepts its own indentation.
    fn scalar_continues(line_indent: usize, base_indent: usize, same_line: bool) -> bool {
        if same_line { line_indent > base_indent } else { line_indent >= base_indent }
    }

    /// Folds a plain scalar's continuation lines: a single line break becomes
    /// a space, and each blank line becomes a newline.
    fn fold_plain_scalar(&mut self, first: &str, base_indent: usize, same_line: bool) -> String {
        let mut out = first.to_owned();
        let mut pending_blanks = 0usize;
        while let Some(line) = self.lines.get(self.pos).cloned() {
            if yaml_trim(&line.text).is_empty() {
                self.pos += 1;
                pending_blanks += 1;
                continue;
            }
            if yaml_trim_start(&line.text).starts_with('#') {
                break;
            }
            if !Self::scalar_continues(line.indent, base_indent, same_line) {
                break;
            }
            let raw = yaml_trim(&line.text);
            if is_sequence_line(raw) || split_key(raw).is_some() {
                break;
            }
            self.pos += 1;
            let text = yaml_trim(strip_plain_comment(raw));
            if pending_blanks > 0 {
                for _ in 0..pending_blanks {
                    out.push('\n');
                }
                pending_blanks = 0;
            } else {
                out.push(' ');
            }
            out.push_str(text);
            if text.len() < raw.len() {
                break;
            }
        }
        out
    }

    /// Collects a quoted scalar across continuation lines, folding breaks like
    /// a flow scalar; in a double-quoted scalar a trailing unescaped backslash
    /// escapes the break and joins the next line directly.
    fn fold_quoted_scalar(
        &mut self,
        first: &str,
        quote: char,
        base_indent: usize,
        same_line: bool,
    ) -> Option<String> {
        let mut folded = first.to_owned();
        let mut pending_blanks = 0usize;
        let mut work = 0usize;
        while quoted_scalar_open(&folded, quote) {
            work = work.saturating_add(folded.chars().count());
            if work > MAX_YAML_SCAN_WORK || folded.len() > MAX_YAML_EXTENSION_BYTES {
                return None;
            }
            let line = self.lines.get(self.pos).cloned()?;
            if yaml_trim(&line.text).is_empty() {
                pending_blanks += 1;
                self.pos += 1;
                continue;
            }
            if !Self::scalar_continues(line.indent, base_indent, same_line) {
                return None;
            }
            self.pos += 1;
            let text = yaml_trim(&line.text);
            let escaped_break =
                quote == '"' && pending_blanks == 0 && ends_with_unescaped_backslash(&folded);
            if escaped_break {
                folded.pop();
            } else if pending_blanks > 0 {
                for _ in 0..pending_blanks {
                    folded.push('\n');
                }
                pending_blanks = 0;
            } else if !folded.is_empty() {
                folded.push(' ');
            }
            folded.push_str(text);
            if folded.len() > MAX_YAML_EXTENSION_BYTES {
                return None;
            }
        }
        Some(folded)
    }

    fn parse_block_scalar(&mut self, key_indent: usize, indicator_text: &str) -> Option<String> {
        let indicator = yaml_trim(strip_plain_comment(indicator_text));
        let mut characters = indicator.chars();
        let folded = match characters.next()? {
            '>' => true,
            '|' => false,
            _ => return None,
        };
        let mut chomp = 0i8;
        let mut explicit_indent: Option<usize> = None;
        for character in characters {
            match character {
                '-' if chomp == 0 => chomp = -1,
                '+' if chomp == 0 => chomp = 1,
                '1'..='9' if explicit_indent.is_none() => {
                    explicit_indent = Some(character as usize - '0' as usize);
                }
                _ => return None,
            }
        }
        let start = self.pos;
        let mut end = start;
        while end < self.lines.len() {
            let line = &self.lines[end];
            if yaml_trim(&line.text).is_empty() {
                end += 1;
                continue;
            }
            if line.indent <= key_indent {
                break;
            }
            end += 1;
        }
        self.pos = end;
        let non_empty: Vec<&Line> = self.lines[start..end]
            .iter()
            .filter(|line| !yaml_trim(&line.text).is_empty())
            .collect();
        let level = match explicit_indent {
            Some(digits) => key_indent + digits,
            None => non_empty.iter().map(|line| line.indent).min().unwrap_or(key_indent + 1),
        };
        let mut content: Vec<String> = Vec::new();
        for (offset, raw) in self.raw.iter().take(end).skip(start).enumerate() {
            let line = &self.lines[start + offset];
            if yaml_trim(&line.text).is_empty() {
                content.push(String::new());
            } else if line.indent >= level {
                content.push(strip_indent_units(raw, level));
            } else {
                content.push(yaml_trim_start(&line.text).to_owned());
            }
        }
        let mut last_non_empty = content.len();
        while last_non_empty > 0 && yaml_trim(&content[last_non_empty - 1]).is_empty() {
            last_non_empty -= 1;
        }
        let trailing = content.len() - last_non_empty;
        let body = &content[..last_non_empty];
        let base = if folded {
            let mut out = String::new();
            let mut pending_blank = false;
            for line in body {
                if yaml_trim(line).is_empty() {
                    pending_blank = true;
                    continue;
                }
                if !out.is_empty() {
                    out.push(if pending_blank { '\n' } else { ' ' });
                }
                pending_blank = false;
                out.push_str(yaml_trim(line));
            }
            out
        } else {
            body.join("\n")
        };
        let text = match chomp {
            -1 => base,
            1 if base.is_empty() => "\n".repeat(trailing),
            1 => {
                let mut text = base;
                text.push_str(&"\n".repeat(1 + trailing));
                text
            }
            _ if base.is_empty() => String::new(),
            _ => {
                let mut text = base;
                text.push('\n');
                text
            }
        };
        Some(text)
    }

    fn parse_sequence(&mut self, indent: usize, depth: usize) -> Option<Value> {
        self.parse_sequence_with_first(indent, depth, None)
    }

    fn parse_sequence_with_first(
        &mut self,
        indent: usize,
        depth: usize,
        first: Option<&str>,
    ) -> Option<Value> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        let mut items = Vec::new();
        let mut pending_first = first.map(str::to_owned);
        loop {
            let line_text = if let Some(text) = pending_first.take() {
                text
            } else {
                let Some(line) = self.peek() else {
                    break;
                };
                if line.indent != indent || !is_sequence_line(&line.text) {
                    break;
                }
                self.pos += 1;
                line.text
            };
            let after_dash = line_text.strip_prefix('-')?;
            let trimmed = yaml_trim_start(after_dash);
            let leading = line_text.len() - trimmed.len();
            let item_indent = indent + leading;
            if trimmed.is_empty() {
                let next = self.peek();
                if let Some(next) = next.filter(|next| next.indent > indent) {
                    items.push(self.parse_node(next.indent, depth + 1)?);
                } else {
                    items.push(Value::Null);
                }
                continue;
            }
            items.push(self.parse_sequence_item(indent, item_indent, trimmed, depth + 1)?);
        }
        Some(Value::Array(items))
    }

    fn parse_sequence_item(
        &mut self,
        indent: usize,
        item_indent: usize,
        trimmed: &str,
        depth: usize,
    ) -> Option<Value> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        let (props, rest) = take_properties(trimmed)?;
        if rest.is_empty() {
            let value = self.parse_nested_value(indent, depth)?;
            return self.finish_props(props, value);
        }
        if rest.starts_with('{') || rest.starts_with('[') {
            let value = self.parse_flow_from_lines(rest, depth)?;
            return self.finish_props(props, value);
        }
        if let Some(after) = rest.strip_prefix('*') {
            let value = self.resolve_alias_block(after)?;
            return self.finish_props(props, value);
        }
        if let Some(quote) = rest.chars().next().filter(|character| matches!(character, '"' | '\''))
        {
            let folded = self.fold_quoted_scalar(rest, quote, indent, true)?;
            let value = Value::String(parse_quoted_text(&folded, quote)?);
            return self.finish_props(props, value);
        }
        if matches!(rest.chars().next(), Some('|' | '>')) {
            let text = self.parse_block_scalar(indent, rest)?;
            return self.finish_props(props, Value::String(text));
        }
        if let Some((key, value_text, offset)) = split_key_with_offset(rest) {
            let first = FirstEntry { key, value_text, value_column: item_indent + offset };
            let map = self.parse_mapping_entries(item_indent, depth + 1, Some(first))?;
            return self.finish_props(props, Value::Object(map));
        }
        let uncommented = strip_plain_comment(rest);
        if yaml_trim(uncommented).is_empty() {
            return Some(Value::Null);
        }
        if !validate_block_plain(uncommented) {
            return None;
        }
        let folded = self.fold_plain_scalar(yaml_trim_end(uncommented), indent, true);
        let value = plain_scalar_value(yaml_trim(&folded), props.tag.as_deref())?;
        if !self.store_anchor(props.anchor, &value) {
            return None;
        }
        Some(value)
    }
}

/// The node and string-byte cost of a value, for the anchor expansion budget.
fn value_cost(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => 1,
        Value::String(text) => 1 + text.len(),
        Value::Array(items) => items.iter().map(value_cost).fold(1usize, usize::saturating_add),
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| key.len().saturating_add(value_cost(item)))
            .fold(1usize, usize::saturating_add),
    }
}

fn is_sequence_line(text: &str) -> bool {
    text == "-" || text.starts_with("- ") || text.starts_with("-\t")
}

fn is_explicit_key_line(text: &str) -> bool {
    text == "?" || text.starts_with("? ") || text.starts_with("?\t")
}

fn is_explicit_value_line(text: &str) -> bool {
    text == ":" || text.starts_with(": ") || text.starts_with(":\t")
}

/// Whether the quoted scalar beginning at `text`'s first character is still
/// open: an unterminated double-quoted (backslash escapes included) or
/// single-quoted (doubled quotes included) scalar.
fn quoted_scalar_open(text: &str, quote: char) -> bool {
    let mut characters = text.chars().peekable();
    if characters.next() != Some(quote) {
        return false;
    }
    while let Some(character) = characters.next() {
        if quote == '"' && character == '\\' {
            characters.next();
            continue;
        }
        if character == quote {
            if quote == '\'' && characters.peek() == Some(&'\'') {
                characters.next();
                continue;
            }
            return false;
        }
    }
    true
}

/// Whether the text ends in an odd run of backslashes, so its last one
/// escapes the line break that follows.
fn ends_with_unescaped_backslash(text: &str) -> bool {
    text.chars().rev().take_while(|character| *character == '\\').count() % 2 == 1
}

/// Splits `key: value` at the first colon outside quotes that is followed by
/// whitespace or the end of the line, returning the value's byte offset.
fn split_key_with_offset(text: &str) -> Option<(String, String, usize)> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut indices = text.char_indices().peekable();
    while let Some((index, character)) = indices.next() {
        if let Some(current) = quote {
            if current == '"' && escaped {
                escaped = false;
            } else if current == '"' && character == '\\' {
                escaped = true;
            } else if current == '\''
                && character == '\''
                && indices.peek() == Some(&(index + 1, '\''))
            {
                indices.next();
            } else if character == current {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            ':' => {
                let next = indices.peek().map(|(_, character)| *character);
                if next.is_none_or(char::is_whitespace) {
                    let key = parse_key_text(yaml_trim(&text[..index]))?;
                    let value = yaml_trim_start(&text[index + 1..]).to_owned();
                    let offset = text.len() - value.len();
                    return Some((key, value, offset));
                }
            }
            _ => {}
        }
    }
    None
}

fn split_key(text: &str) -> Option<(String, String)> {
    split_key_with_offset(text).map(|(key, value, _)| (key, value))
}

fn parse_key_text(raw: &str) -> Option<String> {
    if let Some(quote) = raw.chars().next().filter(|character| matches!(character, '"' | '\'')) {
        return parse_quoted_text(raw, quote);
    }
    Some(raw.to_owned())
}

fn take_properties(text: &str) -> Option<(Properties, &str)> {
    let mut rest = yaml_trim_start(text);
    let mut props = Properties::default();
    loop {
        if let Some(after) = rest.strip_prefix('&') {
            let end = after
                .find(|character: char| {
                    character.is_whitespace() || matches!(character, ',' | '[' | ']' | '{' | '}')
                })
                .unwrap_or(after.len());
            if end == 0 {
                return None;
            }
            props.anchor = Some(after[..end].to_owned());
            rest = yaml_trim_start(&after[end..]);
        } else if rest.starts_with('!') {
            let end = if let Some(stripped) = rest.strip_prefix("!<") {
                stripped.find('>').map_or(rest.len(), |index| index + 3)
            } else {
                rest.find(|character: char| {
                    character.is_whitespace() || matches!(character, ',' | '[' | ']' | '{' | '}')
                })
                .unwrap_or(rest.len())
            };
            props.tag = Some(rest[..end].to_owned());
            rest = yaml_trim_start(&rest[end..]);
        } else {
            break;
        }
    }
    Some((props, rest))
}

fn read_alias_name(after: &str) -> Option<(&str, &str)> {
    let end = after
        .find(|character: char| {
            character.is_whitespace() || matches!(character, ',' | '[' | ']' | '{' | '}')
        })
        .unwrap_or(after.len());
    if end == 0 {
        return None;
    }
    Some((&after[..end], &after[end..]))
}

fn strip_plain_comment(text: &str) -> &str {
    let mut previous_whitespace = true;
    for (index, character) in text.char_indices() {
        if character == '#' && previous_whitespace {
            return yaml_trim_end(&text[..index]);
        }
        previous_whitespace = character.is_whitespace();
    }
    text
}

fn strip_indent_units(raw: &str, level: usize) -> String {
    let mut consumed = 0usize;
    let mut cut = raw.len();
    for (index, character) in raw.char_indices() {
        if consumed >= level {
            cut = index;
            break;
        }
        match character {
            ' ' => consumed += 1,
            '\t' => consumed += 2,
            _ => {
                cut = index;
                break;
            }
        }
    }
    raw[cut..].to_owned()
}

struct FirstEntry {
    key: String,
    value_text: String,
    value_column: usize,
}

fn parse_explicit_key(text: &str) -> Option<String> {
    let key_text = yaml_trim(&text[1..]);
    if key_text.is_empty() {
        return None;
    }
    if let Some(quote) = key_text.chars().next().filter(|character| matches!(character, '"' | '\''))
    {
        return parse_quoted_text(key_text, quote);
    }
    let uncommented = yaml_trim(strip_plain_comment(key_text));
    if uncommented.is_empty() {
        return None;
    }
    let value = plain_scalar_untyped(uncommented);
    Some(value_to_key_string(&value))
}

fn value_to_key_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(boolean) => boolean.to_string(),
        Value::Number(_) => js_scalar_string(value).unwrap_or_default(),
        Value::String(text) => text.clone(),
        Value::Array(_) | Value::Object(_) => js_string(value),
    }
}

fn validate_block_plain(text: &str) -> bool {
    let text = yaml_trim(text);
    if text.is_empty()
        || text == "-"
        || text.starts_with("- ")
        || text.starts_with("-\t")
        || text == "?"
        || text.starts_with("? ")
        || text.starts_with("?\t")
        || text.starts_with(": ")
        || text.starts_with(":\t")
        || text.starts_with(['}', ']', '%', '@', '`', '|', '>', '[', '{', '"', '\'', '*', '&', '!'])
    {
        return false;
    }
    let characters: Vec<char> = text.chars().collect();
    for (index, character) in characters.iter().enumerate() {
        if *character == ':'
            && (index + 1 == characters.len() || characters[index + 1].is_whitespace())
        {
            return false;
        }
    }
    true
}

fn validate_flow_plain(text: &str) -> bool {
    let text = yaml_trim(text);
    if text.is_empty()
        || text == "-"
        || text.starts_with("- ")
        || text.starts_with("-\t")
        || text == "?"
        || text.starts_with("? ")
        || text.starts_with("?\t")
        || text.starts_with(": ")
        || text.starts_with(":\t")
        || text.starts_with([
            ',', ']', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`', '[', '{',
        ])
    {
        return false;
    }
    let characters: Vec<char> = text.chars().collect();
    for (index, character) in characters.iter().enumerate() {
        if *character == ':'
            && (index + 1 == characters.len() || characters[index + 1].is_whitespace())
        {
            return false;
        }
    }
    true
}

enum FlowState {
    Open,
    Closed,
    Invalid,
}

fn flow_status(text: &str) -> FlowState {
    let characters: Vec<char> = text.chars().collect();
    let mut stack: Vec<char> = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut boundary = true;
    let mut closed = false;
    let mut index = 0usize;
    while index < characters.len() {
        let character = characters[index];
        if let Some(current) = quote {
            if current == '"' && escaped {
                escaped = false;
            } else if current == '"' && character == '\\' {
                escaped = true;
            } else if current == '\''
                && character == '\''
                && characters.get(index + 1) == Some(&'\'')
            {
                index += 1;
            } else if character == current {
                quote = None;
            }
            index += 1;
            continue;
        }
        if closed {
            if character.is_whitespace() {
                boundary = true;
            } else if character == '#' && boundary {
                while index < characters.len() && characters[index] != '\n' {
                    index += 1;
                }
            } else {
                return FlowState::Invalid;
            }
            index += 1;
            continue;
        }
        match character {
            '#' if boundary => {
                while index < characters.len() && characters[index] != '\n' {
                    index += 1;
                }
                boundary = true;
            }
            '"' | '\'' if boundary => {
                quote = Some(character);
                boundary = false;
            }
            '[' => {
                stack.push(']');
                boundary = true;
            }
            '{' => {
                stack.push('}');
                boundary = true;
            }
            ']' | '}' => {
                if stack.pop() != Some(character) {
                    return FlowState::Invalid;
                }
                boundary = false;
                if stack.is_empty() {
                    closed = true;
                }
            }
            ',' | ':' => boundary = true,
            whitespace if whitespace.is_whitespace() => boundary = true,
            _ => boundary = false,
        }
        index += 1;
    }
    if closed && stack.is_empty() && quote.is_none() { FlowState::Closed } else { FlowState::Open }
}

fn parse_document_with_rewrite(block: &str) -> Option<Value> {
    if let Some(value) = parse_document_strict(block) {
        return Some(value);
    }
    let rewritten = rewrite_lossy_lines(block);
    if rewritten == block {
        return None;
    }
    parse_document_strict(&rewritten)
}

fn parse_document_strict(block: &str) -> Option<Value> {
    let mut parser = Yaml::new(block);
    parser.parse_document()
}

fn lossy_value(value: &str) -> bool {
    let mut characters = value.chars();
    let first = characters.next();
    let rest = characters.as_str();
    let leads_with_indicator = first == Some(',')
        || (first == Some(':') && (rest.is_empty() || rest.starts_with(char::is_whitespace)));
    leads_with_indicator
        || value.contains(['{', '}', '[', ']', '*', '&', '#', '!', '|', '>', '%', '@', '`'])
        || value.contains(": ")
}

fn value_nesting_depth(value: &str) -> usize {
    let mut depth = 0usize;
    let mut max = 0usize;
    for character in value.chars() {
        match character {
            '[' | '{' => {
                depth += 1;
                max = max.max(depth);
            }
            ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

fn rewrite_lossy_lines(block: &str) -> String {
    let mut out = Vec::new();
    for line in block.split('\n') {
        if line.starts_with(' ') || line.starts_with('\t') {
            out.push(line.to_owned());
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            out.push(line.to_owned());
            continue;
        }
        if let Some((_, raw, colon)) = split_key_raw(line) {
            let raw = raw.trim();
            let too_deep = (raw.starts_with('[') || raw.starts_with('{'))
                && value_nesting_depth(raw) > MAX_YAML_DEPTH;
            if !raw.is_empty() && lossy_value(raw) && !too_deep {
                let mut rewritten = String::with_capacity(line.len() + 2);
                rewritten.push_str(&line[..=colon]);
                rewritten.push(' ');
                rewritten.push('\'');
                rewritten.push_str(&raw.replace('\'', "''"));
                rewritten.push('\'');
                out.push(rewritten);
                continue;
            }
        }
        out.push(line.to_owned());
    }
    out.join("\n")
}

fn split_key_raw(text: &str) -> Option<(String, String, usize)> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut indices = text.char_indices().peekable();
    while let Some((index, character)) = indices.next() {
        if let Some(current) = quote {
            if current == '"' && escaped {
                escaped = false;
            } else if current == '"' && character == '\\' {
                escaped = true;
            } else if character == current {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            ':' => {
                let next = indices.peek().map(|(_, character)| *character);
                if next.is_none_or(char::is_whitespace) {
                    return Some((text[..index].to_owned(), text[index + 1..].to_owned(), index));
                }
            }
            _ => {}
        }
    }
    None
}

fn plain_scalar_value(text: &str, tag: Option<&str>) -> Option<Value> {
    match tag {
        Some("!!str") => return Some(Value::String(text.to_owned())),
        Some("!!null") => {
            let text = yaml_trim(text);
            return Some(if is_null_token(text) {
                Value::Null
            } else {
                Value::String(text.to_owned())
            });
        }
        Some("!!bool") => {
            return Some(match parse_bool_scalar(text) {
                Some(flag) => Value::Bool(flag),
                None => Value::String(yaml_trim(text).to_owned()),
            });
        }
        Some("!!int" | "!!float") => {
            if let Some(number) = parse_number_value(text) {
                return Some(number);
            }
            return Some(Value::String(text.to_owned()));
        }
        _ => {}
    }
    Some(plain_scalar_untyped(text))
}

fn is_null_token(text: &str) -> bool {
    matches!(text, "" | "null" | "Null" | "NULL" | "~")
}

fn plain_scalar_untyped(text: &str) -> Value {
    let text = yaml_trim(text);
    match text {
        "" | "null" | "Null" | "NULL" | "~" => return Value::Null,
        "true" | "True" | "TRUE" => return Value::Bool(true),
        "false" | "False" | "FALSE" => return Value::Bool(false),
        _ => {}
    }
    parse_number_value(text).unwrap_or_else(|| Value::String(text.to_owned()))
}

fn parse_bool_scalar(text: &str) -> Option<bool> {
    match yaml_trim(text) {
        "true" | "True" | "TRUE" => Some(true),
        "false" | "False" | "FALSE" => Some(false),
        _ => None,
    }
}

fn parse_number_value(text: &str) -> Option<Value> {
    let text = yaml_trim(text);
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        ".inf" | "+.inf" => return Some(Value::String("Infinity".to_owned())),
        "-.inf" => return Some(Value::String("-Infinity".to_owned())),
        ".nan" => return Some(Value::String("NaN".to_owned())),
        _ => {}
    }
    if let Some(hex) = text.strip_prefix("0x") {
        if !hex.is_empty()
            && let Ok(magnitude) = u64::from_str_radix(hex, 16)
        {
            return Some(Value::Number(magnitude.into()));
        }
        return None;
    }
    if let Some(octal) = text.strip_prefix("0o") {
        if !octal.is_empty()
            && let Ok(magnitude) = u64::from_str_radix(octal, 8)
        {
            return Some(Value::Number(magnitude.into()));
        }
        return None;
    }
    let (negative, unsigned) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    for (prefix, radix) in [("0x", 16_u32), ("0o", 8_u32)] {
        if let Some(digits) = unsigned.strip_prefix(prefix) {
            if digits.is_empty() {
                return None;
            }
            let Ok(magnitude) = u64::from_str_radix(digits, radix) else {
                return None;
            };
            let signed = i128::from(magnitude);
            let signed = if negative { -signed } else { signed };
            if let Ok(value) = i64::try_from(signed) {
                return Some(Value::Number(value.into()));
            }
            if let Ok(value) = u64::try_from(signed) {
                return Some(Value::Number(value.into()));
            }
            return None;
        }
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        if let Ok(value) = text.parse::<i64>() {
            return Some(Value::Number(value.into()));
        }
        if let Ok(value) = text.parse::<u64>() {
            return Some(Value::Number(value.into()));
        }
        if let Ok(value) = text.parse::<f64>()
            && let Some(number) = serde_json::Number::from_f64(value)
        {
            return Some(Value::Number(number));
        }
        return None;
    }
    if text.starts_with("-.") || !(text.contains('.') || text.contains('e') || text.contains('E')) {
        return None;
    }
    if !is_float_form(text) {
        return None;
    }
    let value = text.parse::<f64>().ok()?;
    if value.is_finite() {
        serde_json::Number::from_f64(value).map(Value::Number)
    } else if value.is_sign_negative() {
        Some(Value::String("-Infinity".to_owned()))
    } else {
        Some(Value::String("Infinity".to_owned()))
    }
}

fn is_float_form(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let mut has_digit = false;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        has_digit = true;
        index += 1;
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            has_digit = true;
            index += 1;
        }
    }
    if !has_digit {
        return false;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let exponent_start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == exponent_start {
            return false;
        }
    }
    index == bytes.len()
}

#[cfg(test)]
fn parse_flow(text: &str) -> Option<Value> {
    let mut anchors = HashMap::new();
    let mut budget = MAX_YAML_EXPANSION;
    let mut parser = FlowParser {
        chars: text.chars().collect(),
        pos: 0,
        anchors: &mut anchors,
        budget: &mut budget,
    };
    parser.parse_complete(0)
}

struct FlowParser<'a> {
    chars: Vec<char>,
    pos: usize,
    anchors: &'a mut HashMap<String, Value>,
    budget: &'a mut usize,
}

impl FlowParser<'_> {
    fn skip_space(&mut self) {
        loop {
            let mut advanced = false;
            while self.peek().is_some_and(char::is_whitespace) {
                self.pos += 1;
                advanced = true;
            }
            if self.peek() == Some('#') {
                while self.peek().is_some_and(|character| character != '\n') {
                    self.pos += 1;
                }
                advanced = true;
            }
            if !advanced {
                break;
            }
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn parse_complete(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        self.skip_space();
        let value = self.parse_value(depth)?;
        self.skip_space();
        if self.pos == self.chars.len() { Some(value) } else { None }
    }

    fn parse_value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_YAML_DEPTH {
            return None;
        }
        self.skip_space();
        let props = self.take_flow_props()?;
        self.skip_space();
        match self.peek() {
            Some('[') => {
                let value = self.parse_array(depth)?;
                self.finish_flow_props(props, value)
            }
            Some('{') => {
                let value = self.parse_object(depth)?;
                self.finish_flow_props(props, value)
            }
            Some('"') => {
                let value = Value::String(self.parse_quoted_flow(true)?);
                self.finish_flow_props(props, value)
            }
            Some('\'') => {
                let value = Value::String(self.parse_quoted_flow(false)?);
                self.finish_flow_props(props, value)
            }
            Some('*') => {
                self.pos += 1;
                let rest_text: String = self.chars[self.pos..].iter().collect();
                let (name, _) = read_alias_name(&rest_text)?;
                let name = name.to_owned();
                self.pos += name.chars().count();
                let value = self.clone_anchor(&name)?;
                self.finish_flow_props(props, value)
            }
            Some(',' | ']' | '}') | None => self.finish_flow_props(props, Value::Null),
            _ => {
                let text = self.scan_plain()?;
                let value = plain_scalar_value(&text, props.tag.as_deref())?;
                if let Some(anchor) = props.anchor {
                    self.store_anchor(anchor, &value)?;
                }
                Some(value)
            }
        }
    }

    fn take_flow_props(&mut self) -> Option<Properties> {
        let mut props = Properties::default();
        loop {
            match self.peek() {
                Some('&') => {
                    self.pos += 1;
                    let name = self.read_property_token()?;
                    if name.is_empty() {
                        return None;
                    }
                    props.anchor = Some(name);
                }
                Some('!') => {
                    let start = self.pos;
                    self.pos += 1;
                    while let Some(character) = self.peek() {
                        if character.is_whitespace()
                            || matches!(character, ',' | ']' | '}' | '[' | '{')
                        {
                            break;
                        }
                        self.pos += 1;
                    }
                    props.tag = Some(self.chars[start..self.pos].iter().collect());
                }
                _ => break,
            }
            self.skip_space();
        }
        Some(props)
    }

    fn read_property_token(&mut self) -> Option<String> {
        let start = self.pos;
        while let Some(character) = self.peek() {
            if character.is_whitespace() || matches!(character, ',' | ']' | '}' | '[' | '{') {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        Some(self.chars[start..self.pos].iter().collect())
    }

    fn finish_flow_props(&mut self, props: Properties, value: Value) -> Option<Value> {
        let value = apply_tag(props.tag.as_deref(), value)?;
        if let Some(anchor) = props.anchor {
            self.store_anchor(anchor, &value)?;
        }
        Some(value)
    }

    fn clone_anchor(&mut self, name: &str) -> Option<Value> {
        let cost = value_cost(self.anchors.get(name)?);
        if cost > *self.budget {
            return None;
        }
        *self.budget -= cost;
        Some(self.anchors.get(name)?.clone())
    }

    fn store_anchor(&mut self, anchor: String, value: &Value) -> Option<()> {
        let cost = value_cost(value);
        if cost > *self.budget {
            return None;
        }
        *self.budget -= cost;
        self.anchors.insert(anchor, value.clone());
        Some(())
    }

    fn parse_array(&mut self, depth: usize) -> Option<Value> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_space();
            if self.peek() == Some(']') {
                self.pos += 1;
                return Some(Value::Array(items));
            }
            self.peek()?;
            let item = self.parse_value(depth + 1)?;
            items.push(item);
            self.skip_space();
            match self.peek()? {
                ',' => self.pos += 1,
                ']' => {
                    self.pos += 1;
                    return Some(Value::Array(items));
                }
                _ => return None,
            }
        }
    }

    fn scan_plain(&mut self) -> Option<String> {
        let mut out = String::new();
        let mut pending_space = false;
        let mut pending_newlines = 0usize;
        while let Some(character) = self.peek() {
            if matches!(character, ',' | ']' | '}') {
                break;
            }
            if character.is_whitespace() {
                if character == '\n' {
                    pending_newlines += 1;
                } else {
                    pending_space = true;
                }
                self.pos += 1;
                continue;
            }
            let boundary = out.is_empty() || pending_space || pending_newlines > 0;
            if character == '#' && boundary {
                while let Some(peeked) = self.peek() {
                    if peeked == '\n' {
                        break;
                    }
                    self.pos += 1;
                }
                break;
            }
            if !out.is_empty() {
                if pending_newlines >= 2 {
                    for _ in 0..(pending_newlines - 1) {
                        out.push('\n');
                    }
                } else if pending_space || pending_newlines == 1 {
                    out.push(' ');
                }
            }
            pending_space = false;
            pending_newlines = 0;
            out.push(character);
            self.pos += 1;
        }
        let text = yaml_trim(&out).to_owned();
        if text.is_empty() || !validate_flow_plain(&text) {
            return None;
        }
        Some(text)
    }

    fn parse_object(&mut self, depth: usize) -> Option<Value> {
        self.pos += 1;
        let mut map = Map::new();
        let mut explicit = HashSet::new();
        loop {
            self.skip_space();
            if self.peek() == Some('}') {
                self.pos += 1;
                return Some(Value::Object(map));
            }
            self.peek()?;
            let key = self.parse_map_key()?;
            self.skip_space();
            if self.peek() != Some(':') {
                return None;
            }
            self.pos += 1;
            self.skip_space();
            let value = match self.peek() {
                Some(',' | '}') | None => Value::Null,
                _ => self.parse_value(depth + 1)?,
            };
            insert_entry(&mut map, &mut explicit, key, value);
            self.skip_space();
            match self.peek()? {
                ',' => self.pos += 1,
                '}' => {
                    self.pos += 1;
                    return Some(Value::Object(map));
                }
                _ => return None,
            }
        }
    }

    fn parse_map_key(&mut self) -> Option<String> {
        self.skip_space();
        match self.peek()? {
            '"' | '\'' => {
                let double = self.peek() == Some('"');
                self.parse_quoted_flow(double)
            }
            _ => {
                let start = self.pos;
                while let Some(character) = self.peek() {
                    if character == ':' {
                        break;
                    }
                    if matches!(character, '\n' | ',' | '}' | ']') {
                        return None;
                    }
                    self.pos += 1;
                }
                let text: String = self.chars[start..self.pos].iter().collect();
                let text = yaml_trim(&text);
                if text.is_empty() || !validate_flow_plain(text) {
                    return None;
                }
                Some(text.to_owned())
            }
        }
    }

    fn parse_quoted_flow(&mut self, double: bool) -> Option<String> {
        let quote = if double { '"' } else { '\'' };
        self.pos += 1;
        let mut out = String::new();
        while let Some(character) = self.peek() {
            if double && character == '\\' {
                self.pos += 1;
                if self.peek() == Some('\n') {
                    self.pos += 1;
                    while self.peek().is_some_and(|peeked| peeked == ' ' || peeked == '\t') {
                        self.pos += 1;
                    }
                    continue;
                }
                let (decoded, next) = decode_escape(&self.chars, self.pos)?;
                out.push_str(&decoded);
                self.pos = next;
                continue;
            }
            if character == quote {
                if !double && self.peek_at(1) == Some('\'') {
                    self.pos += 2;
                    out.push('\'');
                    continue;
                }
                self.pos += 1;
                return Some(out);
            }
            if character == '\n' {
                self.pos += 1;
                while out.ends_with(' ') || out.ends_with('\t') {
                    out.pop();
                }
                let mut blanks = 0usize;
                loop {
                    while self.peek().is_some_and(|peeked| peeked == ' ' || peeked == '\t') {
                        self.pos += 1;
                    }
                    if self.peek() == Some('\n') {
                        blanks += 1;
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if blanks > 0 {
                    for _ in 0..blanks {
                        out.push('\n');
                    }
                } else if !out.is_empty() {
                    out.push(' ');
                }
                continue;
            }
            out.push(character);
            self.pos += 1;
        }
        None
    }
}

fn insert_entry(
    map: &mut Map<String, Value>,
    explicit: &mut HashSet<String>,
    key: String,
    value: Value,
) {
    if key == "<<" {
        merge_into(map, explicit, &value);
        return;
    }
    map.insert(key.clone(), value);
    explicit.insert(key);
}

fn merge_into(map: &mut Map<String, Value>, explicit: &HashSet<String>, value: &Value) {
    match value {
        Value::Object(source) => {
            for (key, item) in source {
                if !explicit.contains(key) && !map.contains_key(key) {
                    map.insert(key.clone(), item.clone());
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                merge_into(map, explicit, item);
            }
        }
        _ => {}
    }
}

fn apply_tag(tag: Option<&str>, value: Value) -> Option<Value> {
    let Some(tag) = tag else {
        return Some(value);
    };
    match tag {
        "!!str" => match value {
            Value::Null => Some(Value::String(String::new())),
            Value::String(text) => Some(Value::String(text)),
            Value::Bool(boolean) => Some(Value::String(boolean.to_string())),
            Value::Number(_) => Some(Value::String(js_scalar_string(&value)?)),
            other => Some(other),
        },
        "!!null" => match value {
            Value::Null => Some(Value::Null),
            Value::String(text) => {
                if is_null_token(yaml_trim(&text)) {
                    Some(Value::Null)
                } else {
                    Some(Value::String(text))
                }
            }
            other => Some(other),
        },
        "!!bool" => match value {
            Value::String(text) => Some(match parse_bool_scalar(&text) {
                Some(flag) => Value::Bool(flag),
                None => Value::String(text),
            }),
            _ => Some(value),
        },
        "!!int" | "!!float" => match value {
            Value::String(text) => Some(parse_number_value(&text).unwrap_or(Value::String(text))),
            _ => Some(value),
        },
        _ => Some(value),
    }
}

/// A scalar rendered the way JS `String(value)` does, or `None` for
/// collections and null.
pub fn js_scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => None,
        Value::Bool(boolean) => Some(boolean.to_string()),
        Value::Number(number) => Some(number_string(number)),
        Value::String(text) => Some(text.clone()),
    }
}

/// JS `String(value)` for a YAML value as the reference's loaders coerce it:
/// null renders empty in arrays, mappings render `[object Object]`, arrays
/// join their elements with commas.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(boolean) => boolean.to_string(),
        Value::Number(number) => number_string(number),
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

fn number_string(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    number.as_f64().map_or_else(|| number.to_string(), super::js::js_float_string)
}

fn parse_quoted_text(text: &str, quote: char) -> Option<String> {
    let characters: Vec<char> = text.chars().collect();
    if characters.first() != Some(&quote) {
        return None;
    }
    let mut out = String::new();
    let mut index = 1usize;
    while index < characters.len() {
        let character = characters[index];
        if quote == '\'' {
            if character == '\'' {
                if characters.get(index + 1) == Some(&'\'') {
                    out.push('\'');
                    index += 2;
                    continue;
                }
                let rest: String = characters[index + 1..].iter().collect();
                return trailing_ok(&rest).then_some(out);
            }
            out.push(character);
            index += 1;
        } else {
            if character == '"' {
                let rest: String = characters[index + 1..].iter().collect();
                return trailing_ok(&rest).then_some(out);
            }
            if character == '\\' {
                let (decoded, next) = decode_escape(&characters, index + 1)?;
                out.push_str(&decoded);
                index = next;
                continue;
            }
            out.push(character);
            index += 1;
        }
    }
    None
}

fn trailing_ok(rest: &str) -> bool {
    if rest.trim().is_empty() {
        return true;
    }
    rest.starts_with(char::is_whitespace) && rest.trim_start().starts_with('#')
}

fn decode_escape(characters: &[char], index: usize) -> Option<(String, usize)> {
    let escape = *characters.get(index)?;
    let simple = match escape {
        '0' => Some('\0'),
        'a' => Some('\u{7}'),
        'b' => Some('\u{8}'),
        't' => Some('\t'),
        'n' => Some('\n'),
        'v' => Some('\u{b}'),
        'f' => Some('\u{c}'),
        'r' => Some('\r'),
        'e' => Some('\u{1b}'),
        ' ' => Some(' '),
        '"' => Some('"'),
        '/' => Some('/'),
        '\\' => Some('\\'),
        'N' => Some('\u{85}'),
        '_' => Some('\u{a0}'),
        'L' => Some('\u{2028}'),
        'P' => Some('\u{2029}'),
        _ => None,
    };
    if let Some(decoded) = simple {
        return Some((decoded.to_string(), index + 1));
    }
    let width = match escape {
        'x' => 2,
        'u' => 4,
        'U' => 8,
        _ => return None,
    };
    let mut code = 0u32;
    for offset in 0..width {
        let digit = characters.get(index + 1 + offset)?.to_digit(16)?;
        code = code * 16 + digit;
    }
    let decoded =
        if (0xd800..=0xdfff).contains(&code) { '\u{fffd}' } else { char::from_u32(code)? };
    Some((decoded.to_string(), index + 1 + width))
}

/// The frontmatter document's parsed YAML value: a strict parse first, then
/// the reference's quote-lossy rewrite when the strict parse fails.
pub fn parse_frontmatter(text: &str) -> Option<Value> {
    let block = super::frontmatter::frontmatter_block(text)?;
    parse_document_with_rewrite(&block)
}

pub fn map_get<'a>(document: &'a Value, key: &str) -> Option<&'a Value> {
    document.as_object().and_then(|map| map.get(key))
}

/// The reference's boolean coercion for a parsed YAML value: a boolean, the
/// number 1 or 0, or a string spelling of a boolean.
pub fn yaml_bool_value(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(boolean) => Some(*boolean),
        Value::Number(number) => match number.as_f64() {
            Some(1.0) => Some(true),
            Some(0.0) => Some(false),
            _ => None,
        },
        Value::String(text) => super::frontmatter::yaml_bool(text, true),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frontmatter(body: &str) -> String {
        format!("---\nname: hooked\ndescription: Hooked skill\n{body}\n---\nBody\n")
    }

    fn hooks_result(hooks: Option<Value>, unloadable: bool) -> SkillHooks {
        SkillHooks { hooks, unloadable }
    }

    #[test]
    fn a_valid_hooks_map_is_normalized() {
        let text = frontmatter(
            "hooks:\n  PreToolUse:\n    - matcher: \"Bash\"\n      hooks:\n        - type: command\n          command: \"/tmp/hook.sh\"\n          once: true\n  UserPromptSubmit:\n    - hooks:\n        - type: command\n          command: \"cat\"\n",
        );
        let result = parse_skill_hooks_frontmatter(&text);
        assert!(!result.unloadable);
        assert_eq!(
            result.hooks,
            Some(json!({
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{
                        "type": "command",
                        "command": "/tmp/hook.sh",
                        "once": true
                    }]
                }],
                "UserPromptSubmit": [{
                    "hooks": [{
                        "type": "command",
                        "command": "cat"
                    }]
                }]
            }))
        );
    }

    #[test]
    fn an_unknown_event_is_dropped_and_an_invalid_shape_is_unloadable() {
        let text = frontmatter(
            "hooks:\n  BogusEvent:\n    - hooks:\n        - type: command\n          command: \"cat\"\n",
        );
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(Some(json!({})), false));
        let text = frontmatter("hooks: not-a-map\n");
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
    }

    #[test]
    fn a_top_level_guard_drops_the_hooks_map() {
        let text = frontmatter(
            "hooks:\n  PreToolUse:\n    - matcher: \"Bash\"\n      hooks:\n        - type: command\n          command: \"cat\"\nPreToolUse:\n  - matcher: \"Bash\"\n    hooks:\n      - type: command\n        command: \"cat\"\n",
        );
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
    }

    #[test]
    fn a_wrapped_description_before_hooks_keeps_the_hooks_map() {
        let text = "---\nname: hooked\ndescription: First line\n  second line\nhooks:\n  UserPromptSubmit:\n    - hooks:\n        - type: command\n          command: \"echo hi\"\n---\nBody\n";
        assert_eq!(
            parse_document_with_rewrite(
                "name: hooked\ndescription: First line\n  second line\nhooks:\n  UserPromptSubmit:\n    - hooks:\n        - type: command\n          command: \"echo hi\"\n"
            ),
            Some(json!({
                "name": "hooked",
                "description": "First line second line",
                "hooks": {
                    "UserPromptSubmit": [{
                        "hooks": [{"type": "command", "command": "echo hi"}]
                    }]
                }
            }))
        );
        let result = parse_skill_hooks_frontmatter(text);
        assert!(!result.unloadable);
        assert_eq!(
            result.hooks,
            Some(json!({
                "UserPromptSubmit": [{
                    "hooks": [{"type": "command", "command": "echo hi"}]
                }]
            }))
        );
        // A value on the next line folds its own-indented continuation too.
        assert_eq!(
            parse_document_with_rewrite(
                "description:\n  First line\n  second line\nhooks: not-a-map\n"
            ),
            Some(json!({
                "description": "First line second line",
                "hooks": "not-a-map"
            }))
        );
    }

    #[test]
    fn a_multiline_quoted_description_keeps_the_hooks_map() {
        let hooks = Some(json!({
            "UserPromptSubmit": [{
                "hooks": [{"type": "command", "command": "echo hi"}]
            }]
        }));
        for quoted in ["\"First line\n  second line\"", "'First line\n  second line'"] {
            let text = format!(
                "---\nname: hooked\ndescription: {quoted}\nhooks:\n  UserPromptSubmit:\n    - hooks:\n        - type: command\n          command: \"echo hi\"\n---\nBody\n"
            );
            assert_eq!(
                parse_document_with_rewrite(&format!(
                    "description: {quoted}\nhooks:\n  UserPromptSubmit:\n    - hooks:\n        - type: command\n          command: \"echo hi\"\n"
                )),
                Some(json!({
                    "description": "First line second line",
                    "hooks": {
                        "UserPromptSubmit": [{
                            "hooks": [{"type": "command", "command": "echo hi"}]
                        }]
                    }
                })),
                "quoted scalar {quoted:?}"
            );
            assert_eq!(
                parse_skill_hooks_frontmatter(&text),
                hooks_result(hooks.clone(), false),
                "quoted scalar {quoted:?}"
            );
        }
        assert_eq!(
            parse_document_with_rewrite("description: \"First line\n\n  second line\"\n"),
            Some(json!({"description": "First line\nsecond line"}))
        );
        assert_eq!(
            parse_document_with_rewrite("description: \"First \\\n  second\"\n"),
            Some(json!({"description": "First second"}))
        );
        assert_eq!(
            parse_document_with_rewrite("description: \"First line\n  second line\nother: 1\n"),
            None
        );
    }

    #[test]
    fn a_top_level_guard_after_a_wrapped_description_is_unloadable() {
        let text = "---\nname: hooked\ndescription: First line\n  second line\nPreToolUse:\n  - matcher: \"Bash\"\n    hooks:\n      - type: command\n        command: \"echo hi\"\n---\nBody\n";
        assert_eq!(parse_skill_hooks_frontmatter(text), hooks_result(None, true));
        let text = "---\nname: hooked\ndescription: \"First line\n  second line\"\nPreToolUse:\n  - matcher: \"Bash\"\n    hooks:\n      - type: command\n        command: \"echo hi\"\n---\nBody\n";
        assert_eq!(parse_skill_hooks_frontmatter(text), hooks_result(None, true));
    }

    #[test]
    fn guard_shapes_make_the_hooks_unloadable() {
        // A matcher object in the event slot.
        let text = frontmatter(
            "hooks:\n  matcher: \"Bash\"\n  hooks:\n    - type: command\n      command: \"x\"\n",
        );
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
        // A hooks value that is an object with `matcher` and a `hooks` object
        // is a matcher object in the event slot too.
        let text = frontmatter(
            "hooks:\n  matcher: \"x\"\n  hooks:\n    type: command\n    command: \"y\"\n",
        );
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
        // A guard event carrying a non-array value.
        let text = frontmatter("hooks:\n  PreToolUse:\n    hooks: []\n");
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
        // `PermissionRequest` is a guard event as well as `PreToolUse`.
        let text = frontmatter("hooks:\n  PermissionRequest: {hooks: []}\n");
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
        // A guard event whose matcher is not a string.
        let text = frontmatter("hooks:\n  PreToolUse:\n    - matcher: 1\n      hooks: []\n");
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
        // A guard event whose command hook has no command.
        let text = frontmatter("hooks:\n  PreToolUse:\n    - hooks:\n        - type: command\n");
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
        // A nested guard under an unknown event still makes the hooks unloadable.
        let text = frontmatter(
            "hooks:\n  Bogus:\n    PreToolUse:\n      - matcher: \"x\"\n        hooks: []\n",
        );
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
    }

    #[test]
    fn an_empty_hooks_array_is_unloadable() {
        // `js_truthy` treats an empty array as present, and a non-object hooks
        // value is unloadable rather than absent.
        let text = frontmatter("hooks: []\n");
        assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, true));
    }

    #[test]
    fn an_invalid_hook_entry_is_dropped_from_a_non_guard_event() {
        let text =
            frontmatter("hooks:\n  UserPromptSubmit:\n    - hooks:\n        - type: command\n");
        assert_eq!(
            parse_skill_hooks_frontmatter(&text),
            hooks_result(Some(json!({"UserPromptSubmit": [{"hooks": []}]})), false)
        );
    }

    #[test]
    fn an_empty_or_falsy_guard_and_hooks_value_is_absent() {
        for body in ["PreToolUse: []\n", "hooks: false\n", "hooks:\n"] {
            let text = frontmatter(body);
            assert_eq!(parse_skill_hooks_frontmatter(&text), hooks_result(None, false), "{body:?}");
        }
    }

    #[test]
    fn valid_prompt_http_and_mcp_tool_hooks_are_normalized() {
        let text = frontmatter(
            "hooks:\n  UserPromptSubmit:\n    - matcher: \"x\"\n      hooks:\n        - type: prompt\n          prompt: \"Do it\"\n          model: \"haiku\"\n          continueOnBlock: true\n        - type: http\n          url: \"https://example.com/hook\"\n          headers: {Authorization: \"Bearer t\"}\n          allowedEnvVars: [TOKEN]\n        - type: mcp_tool\n          server: \"srv\"\n          tool: \"do\"\n          input: {a: 1}\n",
        );
        assert_eq!(
            parse_skill_hooks_frontmatter(&text),
            hooks_result(
                Some(json!({
                    "UserPromptSubmit": [{
                        "matcher": "x",
                        "hooks": [
                            {
                                "type": "prompt",
                                "prompt": "Do it",
                                "model": "haiku",
                                "continueOnBlock": true
                            },
                            {
                                "type": "http",
                                "url": "https://example.com/hook",
                                "headers": {"Authorization": "Bearer t"},
                                "allowedEnvVars": ["TOKEN"]
                            },
                            {
                                "type": "mcp_tool",
                                "server": "srv",
                                "tool": "do",
                                "input": {"a": 1}
                            }
                        ]
                    }]
                })),
                false
            )
        );
    }

    #[test]
    fn an_agent_hook_keeps_its_prompt_and_drops_continue_on_block() {
        let text = frontmatter(
            "hooks:\n  UserPromptSubmit:\n    - hooks:\n        - type: agent\n          prompt: \"p\"\n          continueOnBlock: true\n",
        );
        assert_eq!(
            parse_skill_hooks_frontmatter(&text),
            hooks_result(
                Some(json!({
                    "UserPromptSubmit": [{
                        "hooks": [{"type": "agent", "prompt": "p"}]
                    }]
                })),
                false
            )
        );
    }

    #[test]
    fn invalid_hook_field_shapes_are_rejected_on_a_guard_event_and_dropped_otherwise() {
        for entry in [
            "type: command\n          command: \"x\"\n          shell: \"zsh\"",
            "type: command\n          command: \"x\"\n          timeout: 0",
            "type: command\n          command: \"x\"\n          rewakeMessage: \"\"",
        ] {
            let user = frontmatter(&format!(
                "hooks:\n  UserPromptSubmit:\n    - hooks:\n        - {entry}\n"
            ));
            assert_eq!(
                parse_skill_hooks_frontmatter(&user),
                hooks_result(Some(json!({"UserPromptSubmit": [{"hooks": []}]})), false),
                "{entry}"
            );
            let guard =
                frontmatter(&format!("hooks:\n  PreToolUse:\n    - hooks:\n        - {entry}\n"));
            assert_eq!(parse_skill_hooks_frontmatter(&guard), hooks_result(None, true), "{entry}");
        }
    }

    #[test]
    fn a_valid_flow_value_still_parses() {
        assert_eq!(parse_flow("[[[[1]]]]"), Some(json!([[[[1]]]])));
        assert_eq!(parse_flow("{a: {b: [1, 2]}}"), Some(json!({"a": {"b": [1, 2]}})));
    }

    #[test]
    fn explicit_tag_and_signed_number_shapes_follow_the_reference() {
        assert_eq!(parse_document_with_rewrite("a: -0x10\n"), Some(json!({"a": -16})));
        assert_eq!(parse_document_with_rewrite("a: +0x10\n"), Some(json!({"a": 16})));
        assert_eq!(parse_document_with_rewrite("a: -0o10\n"), Some(json!({"a": -8})));
        assert_eq!(parse_document_with_rewrite("a: 0X10\n"), Some(json!({"a": "0X10"})));
        assert_eq!(parse_document_with_rewrite("a: !!null foo\n"), Some(json!({"a": "foo"})));
        assert_eq!(parse_document_with_rewrite("a: !!null\n"), Some(json!({"a": null})));
        assert_eq!(parse_document_with_rewrite("a: !!bool foo\n"), Some(json!({"a": "foo"})));
        assert_eq!(
            parse_document_with_rewrite("!!map\n{name: Pirate}\n"),
            Some(json!({"name": "Pirate"}))
        );
    }

    #[test]
    fn deeply_nested_flow_values_are_rejected_at_the_depth_cap() {
        let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
        assert_eq!(parse_flow(&deep), None);
        let deep_object = format!("{}1{}", "{a: ".repeat(200), "}".repeat(200));
        assert_eq!(parse_flow(&deep_object), None);
    }

    #[test]
    fn deeply_nested_block_values_are_rejected_at_the_depth_cap() {
        let nested = |levels: usize| {
            let mut text = String::new();
            for level in 0..levels.saturating_sub(1) {
                text.push_str(&"  ".repeat(level));
                text.push_str("a:\n");
            }
            text.push_str(&"  ".repeat(levels.saturating_sub(1)));
            text.push_str("a: 1\n");
            text
        };
        assert_eq!(parse_document_with_rewrite(&nested(3)), Some(json!({"a": {"a": {"a": 1}}})));
        assert_eq!(parse_document_with_rewrite(&nested(200)), None);
    }

    #[test]
    fn a_multiline_flow_value_closes_at_the_key_indent() {
        assert_eq!(parse_document_with_rewrite("a: {\n  b: 1\n}\n"), Some(json!({"a": {"b": 1}})));
    }

    #[test]
    fn a_wrapped_description_folds_and_keeps_its_shape() {
        assert_eq!(
            parse_document_with_rewrite(
                "name: hooked\ndescription: First line\n  second line\nhooks: not-a-map\n"
            ),
            Some(json!({
                "name": "hooked",
                "description": "First line second line",
                "hooks": "not-a-map"
            }))
        );
    }

    #[test]
    fn a_multiline_quoted_description_keeps_its_shape() {
        for quoted in ["\"First line\n  second line\"", "'First line\n  second line'"] {
            assert_eq!(
                parse_document_with_rewrite(&format!("description: {quoted}\n")),
                Some(json!({"description": "First line second line"})),
                "quoted scalar {quoted:?}"
            );
        }
        assert_eq!(
            parse_document_with_rewrite("description: \"First line\n\n  second line\"\n"),
            Some(json!({"description": "First line\nsecond line"}))
        );
        assert_eq!(
            parse_document_with_rewrite("description: \"First \\\n  second\"\n"),
            Some(json!({"description": "First second"}))
        );
        assert_eq!(
            parse_document_with_rewrite("description: \"First line\n  second line\nother: 1\n"),
            None
        );
    }

    #[test]
    fn an_alias_expansion_bomb_fails_the_parse() {
        use std::fmt::Write as _;
        let small = "a0: &a0 [x, x]\na1: &a1 [*a0, *a0]\n";
        assert!(parse_document_strict(small).is_some(), "a small anchored flow still parses");
        let mut block = String::from("a0: &a0 [x, x, x, x]\n");
        for level in 1..30 {
            let previous = level - 1;
            let _ = writeln!(
                block,
                "a{level}: &a{level} [*a{previous}, *a{previous}, *a{previous}, *a{previous}]"
            );
        }
        assert_eq!(
            parse_document_strict(&block),
            None,
            "the expansion budget stops the doubling aliases"
        );
    }

    #[test]
    fn a_long_unclosed_flow_fails_in_bounded_work() {
        let mut block = String::from("flow: [\n");
        for _ in 0..40_000 {
            block.push_str("  item,\n");
        }
        assert_eq!(parse_document_strict(&block), None);
    }

    #[test]
    fn a_long_unclosed_quoted_scalar_fails_in_bounded_work() {
        let mut block = String::from("description: \"\n");
        for _ in 0..40_000 {
            block.push_str("  text\n");
        }
        assert_eq!(parse_document_strict(&block), None);
    }
}
