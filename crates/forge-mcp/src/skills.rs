//! The MCP skills extension: the capability advertisement gate, the
//! `skills/list` page walk, the concurrent `resources/read` batch, the parsed
//! skill rows and the argument substitution a typed slash command renders.

use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::config::{ConnectBudget, MCP_TIMEOUT_SENTENCE, connect_budget};
use crate::control::content_sha256;
use crate::host::Host;
use crate::support::{js_trim, utf16_len};
use crate::tools::{capability_advertised, server_declares_directory_read, wire_name};
use crate::transport::remote::MAX_MCP_PAGES;

/// The MCP skills extension's identifier (`pEt` in the reference).
pub(crate) const MCP_SKILLS_EXTENSION: &str = "io.modelcontextprotocol/skills";

/// The extension advertisement gate (`X5t`/`Blr`): the server advertises a
/// truthy `resources` capability AND carries the skills extension key.
pub(crate) fn skills_extension_advertised(capabilities: &Value) -> bool {
    capability_advertised(capabilities, "resources")
        && capabilities
            .get("extensions")
            .and_then(Value::as_object)
            .is_some_and(|extensions| extensions.contains_key(MCP_SKILLS_EXTENSION))
}

/// The full skills gate (`Lp`/`X5t`): the cached `tengu_mcp_skills` feature
/// (default false) plus the server's capabilities.
pub(crate) fn mcp_skills_enabled(host: &Host, capabilities: &Value) -> bool {
    host.settings().feature_gate("tengu_mcp_skills", false)
        && skills_extension_advertised(capabilities)
}

/// The skills extension's field-length cap (`L` in the reference: 4096
/// UTF-16 units).
pub(crate) const MCP_SKILL_FIELD_CAP: usize = 4096;
/// The valid entries one listing loads (`b` in the reference: 100).
pub(crate) const MCP_SKILL_ENTRY_CAP: usize = 100;
/// The served `SKILL.md` text cap (`YA` in the reference: 1,000,000 UTF-16
/// units).
pub(crate) const MCP_SKILL_CONTENT_CAP: usize = 1_000_000;

/// One entry `skills/list` returned: its frontmatter name, resource URI and
/// declared digest.
pub(crate) struct McpSkillEntry {
    pub(crate) name: String,
    pub(crate) uri: String,
    pub(crate) digest: Option<String>,
}

/// One `skills/list` entry the page schema accepts and the entry filter
/// keeps: a non-empty string `frontmatter.name`, a non-empty string `uri`,
/// both at most 4096 UTF-16 units, and an optional string `digest` at most
/// 4096 units. Malformed entries are dropped while valid siblings load.
pub(crate) fn parse_skill_list_entry(entry: &Value) -> Option<McpSkillEntry> {
    let object = entry.as_object()?;
    // The item schema's frontmatter, uri and digest members are optional and
    // nullable; a wrong type fails the item, which is caught to `{}` and so
    // dropped by the filter.
    let frontmatter = match object.get("frontmatter") {
        None | Some(Value::Null) => return None,
        Some(value) => value.as_object()?,
    };
    let name = frontmatter.get("name").and_then(Value::as_str)?;
    if name.is_empty() || utf16_len(name) > MCP_SKILL_FIELD_CAP {
        return None;
    }
    let Some(Value::String(uri)) = object.get("uri") else {
        return None;
    };
    if uri.is_empty() {
        return None;
    }
    if utf16_len(uri) > MCP_SKILL_FIELD_CAP {
        return None;
    }
    let digest = match object.get("digest") {
        None | Some(Value::Null) => None,
        Some(Value::String(digest)) => {
            if utf16_len(digest) > MCP_SKILL_FIELD_CAP {
                return None;
            }
            Some(digest.clone())
        }
        Some(_) => return None,
    };
    Some(McpSkillEntry { name: name.to_owned(), uri: uri.clone(), digest })
}

/// One `skills/list` page: the loose object with a `skills` array and an
/// optional string/null `nextCursor` (`chunk-x54a4wgv.js`).
pub(crate) fn parse_skill_list_page(
    result: &Value,
) -> Result<(Vec<McpSkillEntry>, Option<String>), ()> {
    let object = result.as_object().ok_or(())?;
    let skills = object.get("skills").and_then(Value::as_array).ok_or(())?;
    let next_cursor = match object.get("nextCursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(cursor)) => Some(cursor.clone()),
        Some(_) => return Err(()),
    };
    let entries = skills.iter().filter_map(parse_skill_list_entry).collect();
    Ok((entries, next_cursor.filter(|cursor| !cursor.is_empty())))
}

/// The skills fetcher's request seam, so the page, cap, content and
/// concurrency rules are testable without a transport. Requests are shared
/// (`&self`) so the per-skill reads can run concurrently.
pub(crate) trait McpSkillsClient: Sync {
    /// One request, bounded by `deadline` when one is given.
    async fn skill_request(
        &self,
        method: &str,
        params: Option<Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String>;

    /// Every URI read concurrently, preserving input order; a read that
    /// fails or reaches the deadline becomes `None` (the reference's
    /// `Promise.all` over `resources/read`, each bounded by `Nc()`).
    async fn skill_reads(
        &self,
        uris: &[String],
        deadline: Option<tokio::time::Instant>,
    ) -> Vec<Option<String>> {
        let reads = uris.iter().map(|uri| async move {
            match self.skill_request("resources/read", Some(json!({"uri": uri})), deadline).await {
                Ok(result) => parse_skill_read_text(&result),
                Err(_) => None,
            }
        });
        futures_util::future::join_all(reads).await
    }
}

/// The connect path's [`McpSkillsClient`] over the one connected client:
/// the sequential listing requests run through its lock, and the per-skill
/// reads go through [`Client::read_skill_uris`].
pub(crate) struct SharedSkillClient<'a>(pub(crate) tokio::sync::Mutex<&'a mut Client>);

impl McpSkillsClient for SharedSkillClient<'_> {
    async fn skill_request(
        &self,
        method: &str,
        params: Option<Value>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        let mut client = self.0.lock().await;
        match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, (*client).request(method, params))
                .await
                .map_err(|_| MCP_TIMEOUT_SENTENCE.to_owned())?,
            None => (*client).request(method, params).await,
        }
    }

    async fn skill_reads(
        &self,
        uris: &[String],
        deadline: Option<tokio::time::Instant>,
    ) -> Vec<Option<String>> {
        if uris.is_empty() {
            return Vec::new();
        }
        let deadline = match deadline {
            Some(deadline) => deadline,
            // `fetch_mcp_skills` resolves the connect budget through the host
            // before calling; a direct call without a deadline falls back to
            // the default budget.
            None => tokio::time::Instant::now() + ConnectBudget::DEFAULT.duration,
        };
        let mut client = self.0.lock().await;
        (*client).read_skill_uris(uris, deadline).await
    }
}

/// The extension's `skills/list` pages: a first-page failure answers no
/// entries, a later-page failure keeps the prior pages, and the listing stops
/// at 100 valid entries and 20 pages.
pub(crate) async fn list_mcp_skill_entries<S: McpSkillsClient>(
    client: &S,
    deadline: Option<tokio::time::Instant>,
) -> Vec<McpSkillEntry> {
    let mut entries = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0_usize;
    loop {
        if pages >= MAX_MCP_PAGES {
            break;
        }
        let params = match &cursor {
            Some(cursor) => json!({"cursor": cursor}),
            None => json!({}),
        };
        let parsed = match client.skill_request("skills/list", Some(params), deadline).await {
            Ok(result) => parse_skill_list_page(&result).ok(),
            Err(_) => None,
        };
        let Some((page, next)) = parsed else {
            if pages == 0 {
                return Vec::new();
            }
            break;
        };
        pages += 1;
        for entry in page {
            if entries.len() >= MCP_SKILL_ENTRY_CAP {
                return entries;
            }
            entries.push(entry);
        }
        cursor = next;
        if cursor.is_none() || entries.len() >= MCP_SKILL_ENTRY_CAP {
            break;
        }
    }
    entries
}

/// The `resources/read` result's SKILL.md text: the first content entry with
/// a string `text` member, dropped when it exceeds the 1,000,000-unit cap.
pub(crate) fn parse_skill_read_text(result: &Value) -> Option<String> {
    let contents = result.get("contents").and_then(Value::as_array)?;
    let text = contents.iter().find_map(|content| content.get("text").and_then(Value::as_str))?;
    if utf16_len(text) > MCP_SKILL_CONTENT_CAP {
        return None;
    }
    Some(text.to_owned())
}

/// The declared SKILL.md digest when it is enforceable: 64 hex digits
/// optionally prefixed `sha256:`, surrounding whitespace trimmed, any case,
/// returned lowercase. An unrecognised format is not enforced.
pub(crate) fn normalized_skill_digest(declared: &str) -> Option<String> {
    let trimmed = js_trim(declared);
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// `gB`'s frontmatter-body split, as `skills::body_after_frontmatter`: the
/// body after a leading YAML block, or the whole text when none opens it.
pub(crate) fn mcp_skill_body(text: &str) -> &str {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text.strip_prefix("---") else {
        return text;
    };
    let run: &str = &rest[..rest
        .char_indices()
        .find(|(_, character)| !character.is_whitespace())
        .map_or(rest.len(), |(index, _)| index)];
    let Some(last_newline) = run.rfind('\n') else {
        return text;
    };
    let capture = &rest[last_newline + 1..];
    let Some(close) = capture.find("---") else {
        return text;
    };
    let after = &capture[close + 3..];
    let skip: usize =
        after.chars().take_while(|character| character.is_whitespace()).map(char::len_utf8).sum();
    &after[skip..]
}

/// `K9t`: strips `\p{Cc}` control characters except tab, newline and
/// carriage return, then escapes `<` and `>` the way the reference's `WK`
/// does. This is the stored `markdownContent` and `contentLength` source.
pub(crate) fn mcp_skill_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() && !matches!(character, '\t' | '\n' | '\r') {
            continue;
        }
        match character {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
    out
}

/// `q9t`: the reference's `WK(An(text))` - control, format and line
/// separator runs become one space, then `<`/`>` are escaped. Applied to the
/// listed description, `whenToUse`, `argumentHint` and argument names.
pub(crate) fn sanitize_skill_text(text: &str) -> String {
    static CONTROL_RUN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let pattern =
        CONTROL_RUN.get_or_init(|| regex::Regex::new(r"[\p{Cc}\p{Cf}\x{2028}\x{2029}]+").ok());
    match pattern {
        Some(pattern) => pattern.replace_all(text, " ").replace('<', "&lt;").replace('>', "&gt;"),
        None => text.replace('<', "&lt;").replace('>', "&gt;"),
    }
}

/// `wY`: the frontmatter `arguments` names - an array keeps its string
/// entries, a scalar splits on ECMAScript whitespace, empty and all-digit
/// entries drop.
pub(crate) fn mcp_skill_argument_names(host: &Host, text: &str) -> Vec<String> {
    let keep = |name: &str| {
        !crate::support::js_trim(name).is_empty()
            && !name.chars().all(|character| character.is_ascii_digit())
    };
    let Some(document) = host.skills().parse_frontmatter(text) else {
        return Vec::new();
    };
    let Some(value) = document.get("arguments") else {
        return Vec::new();
    };
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| keep(name))
            .map(str::to_owned)
            .collect(),
        Value::String(scalar) => scalar
            .split(crate::support::js_whitespace)
            .filter(|name| !name.is_empty())
            .filter(|name| keep(name))
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// A frontmatter key's value as JS `String(value)` when the key is present
/// and not null (`e["argument-hint"] != null ? String(...) : undefined`).
pub(crate) fn frontmatter_js_non_null(host: &Host, text: &str, key: &str) -> Option<String> {
    let document = host.skills().parse_frontmatter(text)?;
    let value = document.get(key)?;
    if value.is_null() {
        return None;
    }
    host.skills().frontmatter_string(&document, key)
}

/// `w`: the `mcpResourceRoot` URI for a SKILL.md resource URI: the URI
/// without its `/SKILL.md` suffix, when the remainder is a `scheme://host`
/// URL without angle brackets, quotes, whitespace or control characters.
pub(crate) fn mcp_resource_root_uri(uri: &str) -> Option<&str> {
    let root = uri.strip_suffix("/SKILL.md")?;
    let mut characters = root.chars();
    let first = characters.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let scheme_end = characters.as_str().find("://")?;
    let scheme = &characters.as_str()[..scheme_end];
    if !scheme
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '+' | '.' | '-'))
    {
        return None;
    }
    if root[scheme_end + 4..].is_empty() {
        return None;
    }
    if root.chars().any(|character| {
        character.is_control() || character.is_whitespace() || matches!(character, '<' | '>' | '"')
    }) {
        return None;
    }
    Some(root)
}

/// `Gp`: the reference's Unicode sanitisation for a stored string. `Q9` drops
/// lone surrogates, which a Rust `&str` cannot hold; then `E` strips format
/// (`\p{Cf}`), private-use (`\p{Co}`) and unassigned (`\p{Cn}`) code points
/// to a fixed point (the reference caps the loop at ten passes). The
/// reference's explicit ranges are subsets of those categories, and `Gp` does
/// not normalise compatibility forms.
pub(crate) fn gp_text(text: &str) -> String {
    static STRIPPED: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let stored = STRIPPED.get_or_init(|| regex::Regex::new(r"[\p{Cf}\p{Co}\p{Cn}]").ok());
    let Some(pattern) = stored.as_ref() else {
        return text.to_owned();
    };
    let mut current = text.to_owned();
    for _ in 0..10 {
        let next = pattern.replace_all(&current, "").into_owned();
        if next == current {
            return current;
        }
        current = next;
    }
    current
}

/// `nAr`: the reference's Unicode sanitisation for a `prompts/list` string.
/// `Q9` is the identity here because a Rust `&str` cannot hold unpaired
/// surrogates; each round applies NFKC then `Gp` (`gp_text`), repeating to a
/// fixed point. The reference throws once ten rounds have run - even when the
/// tenth round settled - so ten rounds is `None`, which the prompt-list
/// caller maps to an empty command list for the server.
pub(crate) fn sanitize_unicode_string(text: &str) -> Option<String> {
    use unicode_normalization::UnicodeNormalization;
    let mut current = text.to_owned();
    for round in 1..=10 {
        let normalized: String = current.nfkc().collect();
        let next = gp_text(&normalized);
        if round == 10 {
            return None;
        }
        if next == current {
            return Some(next);
        }
        current = next;
    }
    None
}

/// The deepest `prompts/list` row nesting the sanitizer walks. The
/// reference's `g_` recurses like this walk once did; a row nested past any
/// practical JS stack throws a catchable `RangeError`, and the prompt-list
/// catch answers an empty command list for the server. This crate mirrors that
/// outcome with an explicit bound so a server-controlled `_meta` cannot
/// overflow the thread stack.
pub(crate) const PROMPT_SANITIZE_MAX_DEPTH: usize = 500;

/// `g_`: iteratively sanitises a `prompts/list` row - every string value,
/// every array element and every object key runs through
/// `sanitize_unicode_string`; other scalars pass through. A sanitised-key
/// collision overwrites at the first key's position, like JavaScript object
/// assignment. A row nested deeper than [`PROMPT_SANITIZE_MAX_DEPTH`] or a
/// string that fails sanitisation returns `None`, which the prompt-list
/// caller maps to an empty command list.
pub(crate) fn sanitize_unicode_value(value: &Value) -> Option<Value> {
    enum Job<'a> {
        Value(&'a Value, usize),
        Array(usize),
        Object(Vec<String>, usize),
    }
    let mut stack = vec![Job::Value(value, 0)];
    let mut built: Vec<Value> = Vec::new();
    while let Some(job) = stack.pop() {
        match job {
            Job::Value(Value::String(text), _) => {
                built.push(Value::String(sanitize_unicode_string(text)?));
            }
            Job::Value(Value::Array(items), depth) => {
                if depth >= PROMPT_SANITIZE_MAX_DEPTH {
                    return None;
                }
                stack.push(Job::Array(items.len()));
                stack.extend(items.iter().rev().map(|item| Job::Value(item, depth + 1)));
            }
            Job::Value(Value::Object(map), depth) => {
                if depth >= PROMPT_SANITIZE_MAX_DEPTH {
                    return None;
                }
                let keys = map
                    .keys()
                    .map(|key| sanitize_unicode_string(key))
                    .collect::<Option<Vec<_>>>()?;
                stack.push(Job::Object(keys, map.len()));
                stack.extend(map.values().rev().map(|item| Job::Value(item, depth + 1)));
            }
            Job::Value(other, _) => built.push(other.clone()),
            Job::Array(count) => {
                let start = built.len() - count;
                let items = built.split_off(start);
                built.push(Value::Array(items));
            }
            Job::Object(keys, count) => {
                let start = built.len() - count;
                let values = built.split_off(start);
                let mut sanitized = Map::new();
                for (key, value) in keys.into_iter().zip(values) {
                    sanitized.insert(key, value);
                }
                built.push(Value::Object(sanitized));
            }
        }
    }
    built.pop()
}

/// One MCP-sourced skill row: the reference's `oSt` command built by `D`,
/// carrying the parsed frontmatter fields, the stored markdown body and the
/// resource root the invocation renders.
pub(crate) fn mcp_skill_command(
    host: &Host,
    server: &str,
    entry: &McpSkillEntry,
    content: &str,
    capabilities: &Value,
) -> Value {
    let declared = host.skills().declared_description(content);
    let markdown = mcp_skill_markdown(mcp_skill_body(content));
    let description_raw =
        declared.clone().unwrap_or_else(|| host.skills().derived_description(&markdown, "Skill"));
    let description = sanitize_skill_text(&description_raw);
    let when_to_use =
        host.skills().typed_when_to_use(content).map(|when| sanitize_skill_text(&when));
    let argument_names: Vec<Value> = mcp_skill_argument_names(host, content)
        .into_iter()
        .map(|name| json!(sanitize_skill_text(&name)))
        .collect();
    let argument_hint = frontmatter_js_non_null(host, content, "argument-hint")
        .map(|hint| sanitize_skill_text(&hint));
    let user_invocable = !host.skills().user_hidden(content);
    let disable_model_invocation =
        host.skills().frontmatter_bool(content, "disable-model-invocation");
    let name = format!("{}:{}", wire_name(server), wire_name(&entry.name));
    let mut row = json!({
        "type": "prompt",
        "name": name,
        "description": description,
        "hasUserSpecifiedDescription": declared.is_some(),
        "allowedTools": [],
        "argNames": argument_names,
        "disableModelInvocation": disable_model_invocation,
        "userInvocable": user_invocable,
        "isHidden": !user_invocable,
        "contentLength": utf16_len(&markdown),
        "progressMessage": "running",
        "source": "mcp",
        "loadedFrom": "mcp",
        "markdownContent": markdown,
    });
    if let Some(when) = when_to_use {
        row["whenToUse"] = json!(when);
    }
    if let Some(hint) = argument_hint {
        row["argumentHint"] = json!(hint);
    }
    if !argument_names.is_empty() {
        // The positional mapping a typed slash command carries; the
        // reference's `getPromptForCommand` reads the args directly.
        row["arguments"] =
            json!(argument_names.iter().map(|name| json!({"name": name})).collect::<Vec<_>>());
    }
    if let Some(root) = mcp_resource_root_uri(&entry.uri) {
        row["mcpResourceRoot"] = json!({
            "server": gp_text(server),
            "uri": gp_text(root),
            "directoryRead": server_declares_directory_read(capabilities),
        });
    }
    row
}

/// The `iAr` preamble a resource-rooted MCP skill carries before its body.
pub(crate) fn mcp_resource_root_preamble(root: &Value) -> String {
    let server = root["server"].as_str().unwrap_or_default();
    let uri = root["uri"].as_str().unwrap_or_default();
    let directory = if root["directoryRead"].as_bool() == Some(true) {
        format!(
            " Call ReadMcpResourceDirTool on \"{uri}\" or a subdirectory URI to list its contents."
        )
    } else {
        String::new()
    };
    format!(
        "This skill is served by MCP server \"{server}\" at {uri}. To read a supporting file this skill references by a relative path \u{2014} for example \"templates/invoice.md\" \u{2014} call ReadMcpResourceTool with server \"{server}\" and uri \"{uri}/templates/invoice.md\".{directory}"
    )
}

/// One MCP-sourced skill row built from `content`, for the Skill-tool tests
/// that resolve an MCP-sourced skill without a transport.
#[cfg(any(test, feature = "testing"))]
pub fn mcp_skill_row_for_test(host: &Host, server: &str, name: &str, content: &str) -> Value {
    mcp_skill_command(
        host,
        server,
        &McpSkillEntry {
            name: name.to_owned(),
            uri: format!("skill://srv/{name}/SKILL.md"),
            digest: None,
        },
        content,
        &json!({}),
    )
}

/// One MCP-sourced skill as the Skill tool and typed slash resolution read
/// it: the parsed row fields plus the stored markdown body.
#[derive(Clone)]
pub struct McpSkill {
    pub name: String,
    pub description: String,
    pub disable_model_invocation: bool,
    pub user_invocable: bool,
    pub markdown_content: String,
    pub mcp_resource_root: Option<Value>,
    pub argument_names: Vec<String>,
}

impl McpSkill {
    pub(crate) fn from_row(row: &Value) -> Self {
        Self {
            name: row["name"].as_str().unwrap_or_default().to_owned(),
            description: row["description"].as_str().unwrap_or_default().to_owned(),
            disable_model_invocation: row["disableModelInvocation"].as_bool() == Some(true),
            user_invocable: row["userInvocable"].as_bool().unwrap_or(true),
            markdown_content: row["markdownContent"].as_str().unwrap_or_default().to_owned(),
            mcp_resource_root: row.get("mcpResourceRoot").cloned(),
            argument_names: row["argNames"]
                .as_array()
                .map(|names| names.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default(),
        }
    }

    /// The reference's `getPromptForCommand`: the resource-root preamble,
    /// the stored body, then the `ghe` argument substitution with the MCP
    /// value escaping (no project/session variables and no shell blocks).
    pub fn render_prompt(&self, args: &str) -> String {
        let mut prompt = match &self.mcp_resource_root {
            Some(root) => {
                format!("{}\n\n{}", mcp_resource_root_preamble(root), self.markdown_content)
            }
            None => self.markdown_content.clone(),
        };
        prompt = substitute_mcp_skill_arguments(&prompt, args, &self.argument_names);
        prompt
    }
}

/// The user's args split the way the reference's shell-word reader does.
pub(crate) fn split_mcp_skill_args(args: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in args.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        match character {
            '\\' if quote != Some('\'') => escaped = true,
            '\'' | '"' => {
                if quote == Some(character) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(character);
                } else {
                    current.push(character);
                }
            }
            character if character.is_whitespace() && quote.is_none() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            character => current.push(character),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// `WK($w(value))`: an arg value cannot open a shell block and its angle
/// brackets escape as the reference escapes them.
pub(crate) fn mcp_skill_value(value: &str) -> String {
    let spaced = value.replace("`!", "` !").replace("!`", "! `");
    let mut escaped = String::with_capacity(spaced.len());
    let mut previous: Option<char> = None;
    for character in spaced.chars() {
        if character == '!' && previous.is_none_or(char::is_whitespace) {
            escaped.push('\\');
        }
        escaped.push(character);
        previous = Some(character);
    }
    escaped.replace('<', "&lt;").replace('>', "&gt;")
}

/// JS `\w`: ASCII letters, digits and underscore.
pub(crate) fn mcp_js_word_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// Recognises a `ghe` placeholder after a `$`: its value and consumed chars.
pub(crate) fn mcp_skill_placeholder(
    rest: &[char],
    names: &[String],
    words: &[String],
    args: &str,
    probe: bool,
) -> Option<(String, usize)> {
    let tail: String = rest.iter().copied().take(64).collect();
    let word = |position: usize| -> Option<String> {
        if probe { Some(String::new()) } else { words.get(position).cloned() }
    };
    if let Some(after) = tail.strip_prefix("ARGUMENTS[") {
        let end = after.find(']')?;
        let position = after[..end].parse::<usize>().ok()?;
        let value = word(position)?;
        return Some((value, "ARGUMENTS[".chars().count() + end + 1));
    }
    if tail.starts_with("ARGUMENTS") {
        return Some((if probe { String::new() } else { args.to_owned() }, "ARGUMENTS".len()));
    }
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    let positional_boundary = tail[digits.len()..]
        .chars()
        .next()
        .is_none_or(|character| !mcp_js_word_character(character));
    if positional_boundary
        && !digits.is_empty()
        && let Ok(position) = digits.parse::<usize>()
        && let Some(value) = word(position)
    {
        return Some((value, digits.len()));
    }
    let mut best: Option<(&String, usize)> = None;
    for name in names {
        if tail.starts_with(name.as_str()) {
            let after = tail[name.len()..].chars().next();
            let boundary =
                after.is_none_or(|character| character != '[' && !mcp_js_word_character(character));
            if boundary && best.is_none_or(|(best, _)| name.len() > best.len()) {
                best = Some((name, names.iter().position(|candidate| candidate == name)?));
            }
        }
    }
    let (_, position) = best?;
    let value = word(position)?;
    // The caller walks `Vec<char>`, so a non-ASCII name consumes its character
    // count, not its byte length.
    Some((value, names[position].chars().count()))
}

/// `ghe` over an MCP-sourced skill body: substitutes `$ARGUMENTS`, `$1`,
/// `$ARGUMENTS[n]` and the declared argument names, appends
/// `ARGUMENTS: <args>` when nothing consumed them, and applies the MCP
/// value escaping (`WK($w(value))`).
pub(crate) fn substitute_mcp_skill_arguments(text: &str, args: &str, names: &[String]) -> String {
    const DOLLAR: char = '\u{1}';
    let words = split_mcp_skill_args(args);
    let protect = |value: &str| mcp_skill_value(value).replace('$', "\u{1}");
    let characters: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut used = false;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character == '\\'
            && characters.get(index + 1) == Some(&'$')
            && mcp_skill_placeholder(&characters[index + 2..], names, &words, args, true).is_some()
        {
            out.push(DOLLAR);
            index += 2;
            continue;
        }
        if character == '$'
            && let Some((value, consumed)) =
                mcp_skill_placeholder(&characters[index + 1..], names, &words, args, false)
        {
            out.push_str(&protect(&value));
            used = true;
            index += 1 + consumed;
            continue;
        }
        out.push(character);
        index += 1;
    }
    if !used && !args.is_empty() {
        out.push_str("\n\nARGUMENTS: ");
        out.push_str(&protect(args));
    }
    out.replace(DOLLAR, "$")
}

/// The MCP skills extension client: list the server's skills, read every
/// `SKILL.md` over `resources/read` concurrently (bounded by the shared
/// deadline), and load the ones whose text parses.
pub(crate) async fn fetch_mcp_skills<S: McpSkillsClient>(
    host: &Host,
    client: &S,
    server: &str,
    capabilities: &Value,
    deadline: Option<tokio::time::Instant>,
) -> Vec<Value> {
    let entries = list_mcp_skill_entries(client, deadline).await;
    let uris: Vec<String> = entries.iter().map(|entry| entry.uri.clone()).collect();
    // This crate resolves the reads' default deadline from the connect budget;
    // the host is in hand here, while `SharedSkillClient` carries only the
    // client lock.
    let read_deadline = Some(match deadline {
        Some(deadline) => deadline,
        None => tokio::time::Instant::now() + connect_budget(host).duration,
    });
    let texts = client.skill_reads(&uris, read_deadline).await;
    let mut skills = Vec::new();
    for (entry, text) in entries.iter().zip(texts) {
        let Some(text) = text else {
            continue;
        };
        if let Some(expected) = entry.digest.as_deref().and_then(normalized_skill_digest)
            && content_sha256(text.as_bytes()) != expected
        {
            continue;
        }
        skills.push(mcp_skill_command(host, server, entry, &text, capabilities));
    }
    skills
}
