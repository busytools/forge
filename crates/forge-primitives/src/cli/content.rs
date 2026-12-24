//! Content blocks inside assistant and user messages.
//!
//! SDK's `TextBlock`, `ThinkingBlock`, `ToolUseBlock`,
//! `ToolResultBlock`. Wire shape is `{"type": "...", ...}`. Unknown
//! block types land in [`ContentBlock::Unknown`] so the decoder is
//! forward-compatible with new Anthropic API blocks (`document`,
//! future types) without an SDK bump - mirrors the top-level
//! the SDK's `DecodedLine::Unknown`
//! fallback. A modelled type in a shape this build does not recognise
//! (a `redacted_thinking` block with no string `data`) lands there too,
//! so the payload crosses verbatim instead of being rewritten.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::cli::messages::Extras;

/// A single block inside an assistant turn's `content` array or a user
/// message's tool-result envelope.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentBlock {
    /// Plain text from the assistant.
    Text {
        /// The text payload.
        text: String,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Extended-thinking reasoning block. Present when the model was run in
    /// thinking mode.
    Thinking {
        /// The reasoning text.
        thinking: String,
        /// Anthropic's signature for the thinking block.
        signature: String,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Encrypted reasoning the API returns in place of a thinking block it
    /// will not show (`redacted_thinking`). The payload is opaque by design,
    /// and the CLI persists the block verbatim in its session transcript, so
    /// forge round-trips the shape rather than rewriting it: a decode that
    /// dropped or changed the data would no longer hold what the CLI recorded.
    ///
    /// OpenRouter also carries its deferred-tools continuation state here,
    /// with [`data`](Self::RedactedThinking::data) prefixed
    /// `openrouter-deferred-tools.`. How the CLI echoes or drops the block on
    /// later requests was measured in this issue's investigation, recorded on
    /// the task row and not committed as an artifact.
    RedactedThinking {
        /// The opaque payload, exactly as the wire carried it.
        data: String,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// The model wants to invoke a tool.
    ToolUse {
        /// Opaque id Anthropic assigns to this tool invocation.
        id: String,
        /// Tool name (e.g. `"Edit"`, `"Bash"`, `"mcp__foo__bar"`).
        name: String,
        /// JSON input the model generated for this tool.
        input: Value,
        /// Fields of the block's own object that forge does not model
        /// (`caller`, for one).
        extras: Extras,
    },

    /// A tool's output, sent back to the model in a user turn.
    ToolResult {
        /// The `id` from the corresponding `ToolUse` block.
        tool_use_id: String,
        /// Rendered tool output (often a string, may be a JSON object in the wire).
        content: Value,
        /// Whether the tool reported failure.
        is_error: bool,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Server-side tool invocation the API executed on the model's behalf
    /// (e.g. `advisor`, `web_search`, `web_fetch`). Surfaces alongside
    /// regular `ToolUse` blocks but the caller never returns a result -
    /// the server supplies one in a matching [`ContentBlock::ServerToolResult`].
    /// `ServerToolUseBlock`.
    ///
    /// `name` is a discriminator: typed as the Literal set
    /// `{"advisor", "web_search", "web_fetch", "code_execution",
    /// "bash_code_execution", "text_editor_code_execution",
    /// "tool_search_tool_regex", "tool_search_tool_bm25"}`. forge-sdk
    /// keeps it as [`String`] so new server tools don't require an SDK
    /// bump to deserialise.
    ServerToolUse {
        /// Opaque id Anthropic assigns to this server-tool invocation.
        id: String,
        /// Server-tool name (see type-level docs for the current Literal set).
        name: String,
        /// JSON input the model generated for this call.
        input: Value,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Result block for a server-side tool call (wire type
    /// `advisor_tool_result`). Same wire shape as `ToolResult` but
    /// the `content` dict is opaque - branch on `content["type"]`
    /// to tell which concrete server-tool result schema applies (e.g.
    /// `advisor_result` vs. `advisor_redacted_result`).
    ServerToolResult {
        /// The `id` from the corresponding [`ContentBlock::ServerToolUse`] block.
        tool_use_id: String,
        /// Raw server-tool result payload. Schema depends on the server
        /// tool - inspect `content["type"]` for the concrete shape.
        content: Value,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Server-side web search result (wire type `web_search_tool_result`).
    /// `content` is a results array, or a `web_search_tool_result_error`
    /// object when the search failed.
    WebSearchToolResult {
        /// The `id` from the corresponding `server_tool_use` block.
        tool_use_id: String,
        /// Raw result payload: the results array or the error object.
        content: Value,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Server-side web fetch result (wire type `web_fetch_tool_result`).
    WebFetchToolResult {
        /// The `id` from the corresponding `server_tool_use` block.
        tool_use_id: String,
        /// Raw result payload: the fetched page envelope.
        content: Value,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Document attachment (PDF, etc.) inlined into a user turn. The
    /// Anthropic API supports these directly - when the user attaches
    /// a file to a Claude Code conversation, the CLI emits
    /// `{"type":"document","source":{"type":"base64",
    /// "media_type":"<mime>","data":"<base64>"}}` (or `"type":"url"` /
    /// `"type":"text"` for the alternate source variants).
    ///
    /// `source` stays a [`Value`] rather than a typed struct because
    /// Anthropic's source schema branches on `source.type`
    /// (`base64` / `url` / `text` / `content`) and each variant
    /// carries different fields - keeping it as a JSON object lets
    /// new source types decode without an SDK bump.
    Document {
        /// Source of the document - JSON object whose `type` field
        /// discriminates between `base64`, `url`, `text`, `content`.
        source: Value,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Image attachment (JPEG / PNG / GIF / WEBP) inlined into a user
    /// turn. Same shape as [`ContentBlock::Document`] but with
    /// `"type":"image"` on the wire. Surfaced when a user pastes or
    /// attaches an image in a Claude Code conversation.
    Image {
        /// Source of the image - JSON object whose `type` field
        /// discriminates between `base64`, `url`, etc.
        source: Value,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// User input that was typed while a previous turn was in flight
    /// and got "queued" by the CLI. Claude Code packages these as
    /// `queued_command`-type content blocks on the next outbound
    /// user-message envelope going to the model, so the model sees
    /// them as additional context.
    ///
    /// Wire shape (from the CLI binary's `gO6` function):
    /// ```json
    /// {"type": "queued_command",
    ///  "prompt": "<text or content-block list>",
    ///  "commandMode": "prompt" | "bash",
    ///  "source_uuid": "<optional>",
    ///  ...}
    /// ```
    ///
    /// Forge surfaces this so resumed sessions render the queued
    /// inputs as user bubbles in the chat. Without it, a session
    /// that had mid-turn queued inputs would replay missing those
    /// user messages.
    QueuedCommand {
        /// The queued user text (or content-block array - kept as
        /// `Value` so list-of-blocks variants pass through cleanly).
        prompt: Value,
        /// Mode the input was submitted in. Typically `"prompt"`;
        /// `"bash"` for `!`-prefixed shell commands.
        command_mode: Option<String>,
        /// Source UUID assigned by the CLI when the input was queued.
        /// Useful for de-duplication / threading; not load-bearing
        /// for rendering.
        source_uuid: Option<String>,
        /// Fields of the block's own object that forge does not model.
        extras: Extras,
    },

    /// Forward-compat fallback for content block types forge-sdk
    /// doesn't model explicitly, and for a modelled type in a shape
    /// this build does not recognise (`redacted_thinking` without a
    /// string `data`). Callers can branch on `type_str` + inspect
    /// `raw` - the decoder never errors on an unrecognised block.
    /// Mirrors the top-level
    /// the SDK's `DecodedLine::Unknown`
    /// fallback pattern.
    Unknown {
        /// The unrecognised `type` field value.
        type_str: String,
        /// Full JSON payload for the block.
        raw: Value,
    },
}

/// Wire-shape `type` discriminator used by the custom (de)serialise
/// impls. The discriminator mirrors the original `#[serde(tag="type")]`
/// layout but lets us fall through to [`ContentBlock::Unknown`] for
/// anything we don't recognise.
impl Serialize for ContentBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let v = match self {
            ContentBlock::Text { text, extras } => {
                with_extras(serde_json::json!({"type": "text", "text": text}), extras)
            }
            ContentBlock::Thinking { thinking, signature, extras } => with_extras(
                serde_json::json!({
                    "type": "thinking",
                    "thinking": thinking,
                    "signature": signature,
                }),
                extras,
            ),
            ContentBlock::RedactedThinking { data, extras } => with_extras(
                serde_json::json!({
                    "type": "redacted_thinking",
                    "data": data,
                }),
                extras,
            ),
            ContentBlock::ToolUse { id, name, input, extras } => with_extras(
                serde_json::json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": input,
                }),
                extras,
            ),
            ContentBlock::ToolResult { tool_use_id, content, is_error, extras } => with_extras(
                serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": content,
                    "is_error": is_error,
                }),
                extras,
            ),
            ContentBlock::ServerToolUse { id, name, input, extras } => with_extras(
                serde_json::json!({
                    "type": "server_tool_use",
                    "id": id,
                    "name": name,
                    "input": input,
                }),
                extras,
            ),
            ContentBlock::ServerToolResult { tool_use_id, content, extras } => with_extras(
                serde_json::json!({
                    "type": "advisor_tool_result",
                    "tool_use_id": tool_use_id,
                    "content": content,
                }),
                extras,
            ),
            ContentBlock::WebSearchToolResult { tool_use_id, content, extras } => with_extras(
                serde_json::json!({
                    "type": "web_search_tool_result",
                    "tool_use_id": tool_use_id,
                    "content": content,
                }),
                extras,
            ),
            ContentBlock::WebFetchToolResult { tool_use_id, content, extras } => with_extras(
                serde_json::json!({
                    "type": "web_fetch_tool_result",
                    "tool_use_id": tool_use_id,
                    "content": content,
                }),
                extras,
            ),
            ContentBlock::Document { source, extras } => with_extras(
                serde_json::json!({
                    "type": "document",
                    "source": source,
                }),
                extras,
            ),
            ContentBlock::Image { source, extras } => with_extras(
                serde_json::json!({
                    "type": "image",
                    "source": source,
                }),
                extras,
            ),
            ContentBlock::QueuedCommand { prompt, command_mode, source_uuid, extras } => {
                let mut obj = serde_json::Map::new();
                obj.insert("type".into(), Value::String("queued_command".into()));
                obj.insert("prompt".into(), prompt.clone());
                if let Some(mode) = command_mode {
                    obj.insert("commandMode".into(), Value::String(mode.clone()));
                }
                if let Some(uuid) = source_uuid {
                    obj.insert("source_uuid".into(), Value::String(uuid.clone()));
                }
                for (key, value) in extras {
                    obj.entry(key.clone()).or_insert_with(|| value.clone());
                }
                Value::Object(obj)
            }
            ContentBlock::Unknown { raw, .. } => raw.clone(),
        };
        v.serialize(serializer)
    }
}

/// Merge a block's unmodelled fields into its serialized object. A key the
/// typed arm wrote wins, so an extra can never shadow a modelled field.
fn with_extras(mut value: Value, extras: &Extras) -> Value {
    if let Some(obj) = value.as_object_mut() {
        for (key, field) in extras {
            obj.entry(key.clone()).or_insert_with(|| field.clone());
        }
    }
    value
}

/// The block's own object minus the keys its typed arm read, kept verbatim
/// so a decode is lossless.
fn extras_of(raw: &Value, known: &[&str]) -> Extras {
    let Some(obj) = raw.as_object() else {
        return Extras::new();
    };
    obj.iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(deserializer)?;
        // Distinguish "missing" (wire corruption) from "unrecognised"
        // (forward-compat drift) so debug logs + `Unknown` payloads carry
        // the right signal. ControlRequestKind::Deserialize`'s
        // sentinel handling in `src/control.rs`.
        let ty = raw.get("type").and_then(Value::as_str).unwrap_or("<missing>").to_string();
        match ty.as_str() {
            "text" => Ok(ContentBlock::Text {
                text: raw.get("text").and_then(Value::as_str).unwrap_or_default().to_string(),
                extras: extras_of(&raw, &["type", "text"]),
            }),
            "thinking" => Ok(ContentBlock::Thinking {
                thinking: raw
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                signature: raw
                    .get("signature")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                extras: extras_of(&raw, &["type", "thinking", "signature"]),
            }),
            "redacted_thinking" => {
                if let Some(Value::String(data)) = raw.get("data") {
                    Ok(ContentBlock::RedactedThinking {
                        data: data.clone(),
                        extras: extras_of(&raw, &["type", "data"]),
                    })
                } else {
                    // The API block always carries string `data`; any other
                    // shape is not this block, and stays verbatim in Unknown
                    // rather than gaining a `data` key a replay would send.
                    Ok(ContentBlock::Unknown { type_str: ty.clone(), raw })
                }
            }
            "tool_use" => Ok(ContentBlock::ToolUse {
                id: raw.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
                name: raw.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                input: raw.get("input").cloned().unwrap_or(Value::Null),
                extras: extras_of(&raw, &["type", "id", "name", "input"]),
            }),
            "tool_result" => Ok(ContentBlock::ToolResult {
                tool_use_id: raw
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content: raw.get("content").cloned().unwrap_or(Value::Null),
                is_error: raw.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                extras: extras_of(&raw, &["type", "tool_use_id", "content", "is_error"]),
            }),
            "server_tool_use" => Ok(ContentBlock::ServerToolUse {
                id: raw.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
                name: raw.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                input: raw.get("input").cloned().unwrap_or(Value::Null),
                extras: extras_of(&raw, &["type", "id", "name", "input"]),
            }),
            "advisor_tool_result" => Ok(ContentBlock::ServerToolResult {
                tool_use_id: raw
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content: raw.get("content").cloned().unwrap_or(Value::Null),
                extras: extras_of(&raw, &["type", "tool_use_id", "content"]),
            }),
            "web_search_tool_result" => Ok(ContentBlock::WebSearchToolResult {
                tool_use_id: raw
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content: raw.get("content").cloned().unwrap_or(Value::Null),
                extras: extras_of(&raw, &["type", "tool_use_id", "content"]),
            }),
            "web_fetch_tool_result" => Ok(ContentBlock::WebFetchToolResult {
                tool_use_id: raw
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content: raw.get("content").cloned().unwrap_or(Value::Null),
                extras: extras_of(&raw, &["type", "tool_use_id", "content"]),
            }),
            "document" | "image" => {
                let source = raw.get("source").cloned().unwrap_or(Value::Null);
                if source.is_null() {
                    // Required field per Anthropic API spec - log so a
                    // CLI bug emitting a partial block surfaces in
                    // logs instead of decoding silently to a
                    // semantically-broken `Document { source: Null }`.
                    tracing::warn!(
                        kind = %ty,
                        "content block decoded with missing/null `source`; \
                         consumer-side branching on `source[\"type\"]` will see Null"
                    );
                }
                Ok(if ty == "document" {
                    ContentBlock::Document { source, extras: extras_of(&raw, &["type", "source"]) }
                } else {
                    ContentBlock::Image { source, extras: extras_of(&raw, &["type", "source"]) }
                })
            }
            "queued_command" => Ok(ContentBlock::QueuedCommand {
                prompt: raw.get("prompt").cloned().unwrap_or(Value::Null),
                command_mode: raw.get("commandMode").and_then(Value::as_str).map(str::to_string),
                source_uuid: raw.get("source_uuid").and_then(Value::as_str).map(str::to_string),
                extras: extras_of(&raw, &["type", "prompt", "commandMode", "source_uuid"]),
            }),
            other => Ok(ContentBlock::Unknown { type_str: other.to_string(), raw }),
        }
    }
}

#[cfg(test)]
mod tests_content_roundtrip {
    // Test-mod `use super::*;` brings the parent's full surface in; not every test consumes every item.
    #[allow(unused_imports)]
    use super::*;

    use crate::cli::content::ContentBlock;
    use serde_json::json;

    #[test]
    fn text_block_roundtrip() {
        type Case = (&'static str, serde_json::Value, fn(&ContentBlock) -> bool);
        let cases: [Case; 4] = [
            ("text", json!({"type": "text", "text": "hello world"}), |block: &ContentBlock| {
                matches!(block, ContentBlock::Text { .. })
            }),
            (
                "thinking",
                json!({"type": "thinking", "thinking": "let me think...", "signature": "sig-abc"}),
                |block: &ContentBlock| matches!(block, ContentBlock::Thinking { .. }),
            ),
            (
                "tool_use",
                json!({
                    "type": "tool_use",
                    "id": "toolu_01XyZ",
                    "name": "Edit",
                    "input": {"file_path": "/tmp/foo.rs", "old_string": "a", "new_string": "b"},
                }),
                |block: &ContentBlock| matches!(block, ContentBlock::ToolUse { .. }),
            ),
            (
                "tool_result",
                json!({
                    "type": "tool_result",
                    "tool_use_id": "toolu_01XyZ",
                    "content": "file edited successfully",
                    "is_error": false,
                }),
                |block: &ContentBlock| matches!(block, ContentBlock::ToolResult { .. }),
            ),
        ];
        for (case, raw, is_variant) in cases {
            let block: ContentBlock = serde_json::from_value(raw.clone())
                .unwrap_or_else(|error| panic!("{case}: parse: {error}"));
            assert!(is_variant(&block), "{case}: wrong variant: {block:?}");
            let re = serde_json::to_value(&block).expect("serialize");
            assert_eq!(raw, re, "{case}: round-trips");
        }
    }

    /// A block's own object carries keys this build does not model
    /// (`caller` on a tool_use, for one), and they cross: the block is
    /// hand-(de)serialized, so this is the level a flatten most plausibly
    /// leaks at.
    #[test]
    fn a_block_keeps_unmodelled_keys_in_its_own_object() {
        let raw = json!({
            "type": "tool_use",
            "id": "toolu_1",
            "name": "Agent",
            "input": {"prompt": "do it"},
            "caller": {"type": "direct"},
        });
        let block: ContentBlock = serde_json::from_value(raw.clone()).expect("parse");
        let re = serde_json::to_value(&block).expect("serialize");
        assert_eq!(re, raw, "the caller crosses whole");

        let raw = json!({
            "type": "tool_result",
            "tool_use_id": "toolu_1",
            "content": "ok",
            "is_error": false,
            "elapsed_ms": 12,
        });
        let block: ContentBlock = serde_json::from_value(raw.clone()).expect("parse");
        let re = serde_json::to_value(&block).expect("serialize");
        assert_eq!(re, raw, "and an unmodelled result key does too");

        // The control: a known key read by the typed arm is never
        // duplicated from the extras.
        let block: ContentBlock = serde_json::from_value(json!({
            "type": "text",
            "text": "hi",
        }))
        .expect("parse");
        let re = serde_json::to_value(&block).expect("serialize");
        assert_eq!(re, json!({"type": "text", "text": "hi"}));
    }

    /// OpenRouter's deferred-tools continuation state rides the API's
    /// `redacted_thinking` block, and the CLI keeps it verbatim - so the
    /// decode must return it byte for byte, extras included, or a replay
    /// could not hand the provider the state it expects back.
    #[test]
    fn redacted_thinking_block_roundtrip() {
        let raw = json!({
            "type": "redacted_thinking",
            "data": "openrouter-deferred-tools.eyJkZWZlcnJlZF9kZWx0YSI6ImQxLi4uIn0=",
            "opaque": true,
        });
        let block: ContentBlock = serde_json::from_value(raw.clone()).expect("parse");
        let ContentBlock::RedactedThinking { data, .. } = &block else {
            panic!("expected the RedactedThinking variant");
        };
        assert_eq!(data, "openrouter-deferred-tools.eyJkZWZlcnJlZF9kZWx0YSI6ImQxLi4uIn0=");
        // The canonical case compares serialisations, not Values: a Value
        // compare is order-insensitive and would pass a reorder.
        assert_eq!(
            serde_json::to_string(&block).expect("serialize"),
            raw.to_string(),
            "the block crosses byte for byte"
        );
    }

    /// A `redacted_thinking` block that is not the API's string-data shape is
    /// not this block. It must cross verbatim through `Unknown` rather than
    /// gaining or replacing a `data` key a replay would send back.
    #[test]
    fn malformed_redacted_thinking_crosses_verbatim() {
        let absent = json!({"type": "redacted_thinking", "other": 1});
        let block: ContentBlock = serde_json::from_value(absent.clone()).expect("parse");
        let ContentBlock::Unknown { type_str, .. } = &block else {
            panic!("expected the Unknown fallback for a missing data");
        };
        assert_eq!(type_str, "redacted_thinking");
        assert_eq!(serde_json::to_value(&block).expect("serialize"), absent);

        let non_string = json!({"type": "redacted_thinking", "data": 42});
        let block: ContentBlock = serde_json::from_value(non_string.clone()).expect("parse");
        assert!(matches!(block, ContentBlock::Unknown { .. }));
        assert_eq!(serde_json::to_value(&block).expect("serialize"), non_string);
    }

    /// The server-side web tool result blocks decode to their own variants
    /// and round-trip byte for byte, keeping unmodelled keys.
    #[test]
    fn web_tool_result_blocks_roundtrip() {
        let search = json!({
            "type": "web_search_tool_result",
            "tool_use_id": "srvtoolu_1",
            "content": [
                {"type": "web_search_result", "title": "Forge", "url": "https://example.com"},
            ],
        });
        let block: ContentBlock = serde_json::from_value(search.clone()).expect("parse");
        let ContentBlock::WebSearchToolResult { tool_use_id, content, .. } = &block else {
            panic!("expected WebSearchToolResult, got {block:?}");
        };
        assert_eq!(tool_use_id, "srvtoolu_1");
        assert!(content.is_array());
        assert_eq!(serde_json::to_value(&block).expect("serialize"), search);

        let search_error = json!({
            "type": "web_search_tool_result",
            "tool_use_id": "srvtoolu_2",
            "content": {"type": "web_search_tool_result_error", "error_code": "max_uses_exceeded"},
        });
        let block: ContentBlock = serde_json::from_value(search_error.clone()).expect("parse");
        assert!(matches!(block, ContentBlock::WebSearchToolResult { .. }));
        assert_eq!(serde_json::to_value(&block).expect("serialize"), search_error);

        let fetch = json!({
            "type": "web_fetch_tool_result",
            "tool_use_id": "srvtoolu_3",
            "content": {
                "type": "web_fetch_result",
                "url": "https://example.com",
                "content": {"type": "document", "source": {"type": "text", "data": "hi"}},
            },
            "caller": {"type": "direct"},
        });
        let block: ContentBlock = serde_json::from_value(fetch.clone()).expect("parse");
        let ContentBlock::WebFetchToolResult { tool_use_id, .. } = &block else {
            panic!("expected WebFetchToolResult, got {block:?}");
        };
        assert_eq!(tool_use_id, "srvtoolu_3");
        assert_eq!(serde_json::to_value(&block).expect("serialize"), fetch);
    }

    #[test]
    fn unknown_block_type_falls_back_to_unknown_variant() {
        // Forward-compat: unrecognised content block types (e.g. Anthropic
        // API's `document` block for PDF inputs, or any future block) must
        // land in ContentBlock::Unknown instead of erroring - real-session
        // probe uncovered this when a `document` block crashed the parser.
        let raw = json!({"type": "unknown_kind", "data": "..."});
        let block: ContentBlock = serde_json::from_value(raw.clone()).expect("parse");
        let ContentBlock::Unknown { type_str, raw: echoed } = block else {
            panic!("expected Unknown variant");
        };
        assert_eq!(type_str, "unknown_kind");
        assert_ne!(type_str, "<missing>");
        assert_eq!(echoed, raw);
    }

    #[test]
    fn missing_type_field_lands_in_unknown_with_missing_sentinel() {
        // Wire corruption (block payload with no `type` key at all) is
        // distinguishable from forward-compat drift (block with an
        // unrecognised `type` string) via the explicit `<missing>`
        // sentinel. Mirrors the same contract for
        // `ControlRequestKind::Deserialize` in `src/control.rs`. Pinned
        // here so a future refactor can't silently regress to
        // `unwrap_or("")`.
        let raw = json!({"text_field": "no type at all"});
        let block: ContentBlock = serde_json::from_value(raw.clone()).expect("parse");
        let ContentBlock::Unknown { type_str, .. } = block else {
            panic!("expected Unknown variant for missing type");
        };
        assert_eq!(
            type_str, "<missing>",
            "missing-type must use the explicit sentinel, not empty string"
        );
    }
}
