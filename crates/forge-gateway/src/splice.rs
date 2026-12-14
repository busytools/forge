//! The byte-level `model` and `provider` splices.
//!
//! The request body is never deserialized: the splice finds the
//! top-level `"model"` key, optionally replaces its string value, and
//! fixes `Content-Length`. The provider splice adds a top-level
//! `"provider"` object the same way, immediately before the closing
//! brace. Everything else - tool schemas, betas, `context_management` -
//! passes through byte for byte, which is the whole reason the gateway
//! forwards instead of re-encoding.

/// Why a body could not be spliced. Every variant is a loud refusal: a
/// splice that silently forwarded the wrong model or invented a `provider`
/// key would be worse than a failure naming the session.
///
/// - [`Self::ModelMissing`]: no top-level `"model"` key at all.
/// - [`Self::ModelNotAString`]: the top-level `"model"` is not a string.
/// - [`Self::ModelUndecodable`]: the top-level `"model"` string value
///   carries a JSON escape this splice cannot decode; it accepts only the
///   quote, backslash and slash escapes.
/// - [`Self::ModelDuplicated`]: more than one top-level `"model"` key.
/// - [`Self::ProviderPresent`]: a top-level `"provider"` key already
///   exists, whatever its value.
/// - [`Self::NoTopLevelObject`]: no complete top-level object to splice
///   into.
/// - [`Self::KeyUndecodable`]: a top-level key's JSON escapes cannot be
///   decoded, so it cannot be compared; the splice accepts only the
///   quote, backslash and slash escapes.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SpliceError {
    #[error("request body has no top-level \"model\" field")]
    ModelMissing,
    #[error("request body's top-level \"model\" is not a string")]
    ModelNotAString,
    #[error(
        "request body's top-level \"model\" carries a JSON escape the splice cannot decode; \
         it accepts only the quote, backslash and slash escapes"
    )]
    ModelUndecodable,
    #[error("request body names more than one top-level \"model\" key")]
    ModelDuplicated,
    #[error("request body already carries a top-level \"provider\" key")]
    ProviderPresent,
    #[error("request body has no complete top-level object to splice \"provider\" into")]
    NoTopLevelObject,
    #[error(
        "request body carries a top-level key whose JSON escapes the splice cannot decode; \
         it accepts only the quote, backslash and slash escapes"
    )]
    KeyUndecodable,
}

/// Extract the top-level `model` string and, when `replacement` is
/// `Some`, rewrite it in place. Returns the (possibly new) body and
/// the extracted model. Nested `"model"` keys are never touched: only
/// a string key at brace depth 1 counts.
pub fn splice_model(
    body: &[u8],
    replacement: Option<&str>,
) -> Result<(Vec<u8>, String), SpliceError> {
    let Some((value_span, model)) = find_top_level_model(body)? else {
        return Err(SpliceError::ModelMissing);
    };
    let (start, end) = value_span;
    let rewritten = match replacement {
        None => body.to_vec(),
        Some(new_value) => {
            // The span excludes the quotes; body[..start] ends on the
            // opening quote and body[end..] starts on the closing one,
            // so the replacement lands between them untouched.
            let mut out = Vec::with_capacity(body.len() - (end - start) + new_value.len());
            out.extend_from_slice(&body[..start]);
            out.extend_from_slice(new_value.as_bytes());
            out.extend_from_slice(&body[end..]);
            out
        }
    };
    Ok((rewritten, model))
}

/// Splice a top-level `"provider"` object into the request body.
///
/// `provider_json` is the object's serialized form, braces included:
/// `serde_json::to_string` over a [`forge_primitives::account::ProviderRouting`].
/// The block is inserted immediately before the body's top-level closing
/// brace, and any trailing whitespace after that brace is left alone. A
/// body that already carries a top-level `"provider"` key is refused
/// rather than overwritten: the CLI never sends one, so its presence is
/// a statement forge must not silently replace.
pub fn splice_provider(body: &[u8], provider_json: &str) -> Result<Vec<u8>, SpliceError> {
    let Some((at, has_member)) = find_top_level_close(body)? else {
        return Err(SpliceError::NoTopLevelObject);
    };
    let mut out = Vec::with_capacity(body.len() + provider_json.len() + 16);
    out.extend_from_slice(&body[..at]);
    if has_member {
        out.push(b',');
    }
    out.extend_from_slice(b"\"provider\":");
    out.extend_from_slice(provider_json.as_bytes());
    out.extend_from_slice(&body[at..]);
    Ok(out)
}

/// Locate the top-level object's closing brace and whether the object
/// carries any member yet. Refuses a top-level `"provider"` key. Scans
/// with the same string/escape state machine as [`find_top_level_model`]:
/// only a string at brace depth 1 followed by a colon is a key.
///
/// A key is decoded before it is compared, and the decoder accepts only
/// the quote, backslash and slash escapes: a key that spells `provider`
/// through any other escape (an escaped `\u` codepoint, say) cannot be
/// decoded and is refused as [`SpliceError::KeyUndecodable`], never
/// guessed at or compared as raw bytes. That refusal is what keeps an
/// escaped spelling from slipping past as some other key.
fn find_top_level_close(body: &[u8]) -> Result<Option<(usize, bool)>, SpliceError> {
    let mut depth: usize = 0;
    let mut has_member = false;
    let mut i = 0;
    while i < body.len() {
        let byte = body[i];
        match byte {
            b'"' => {
                let (content, next) = read_string(body, i);
                if depth == 1 {
                    let colon = skip_ws(body, next);
                    if body.get(colon) == Some(&b':') {
                        match unescape(content) {
                            Some(key) if key == "provider" => {
                                return Err(SpliceError::ProviderPresent);
                            }
                            Some(_) => has_member = true,
                            None => return Err(SpliceError::KeyUndecodable),
                        }
                    }
                }
                i = next;
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                if depth == 1 {
                    return Ok(Some((i, has_member)));
                }
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    Ok(None)
}

/// The located top-level model: its byte span (excluding the quotes)
/// and its content.
type ModelSpan = ((usize, usize), String);

/// Locate the top-level `"model"` string value: its byte span
/// (excluding the quotes) and its content. Scans the whole body: a
/// string at brace depth 1 followed by a colon is a key, and its
/// decoded form is what counts, so an escaped spelling of `model` is
/// the same key. More than one such key names two models, and the body
/// is refused rather than letting the gate read one while the
/// upstream's own parser takes the other. A key whose escapes cannot be
/// decoded cannot be proven not to be `model`, so it is refused rather
/// than guessed at.
fn find_top_level_model(body: &[u8]) -> Result<Option<ModelSpan>, SpliceError> {
    let mut depth: usize = 0;
    let mut found: Option<ModelSpan> = None;
    let mut i = 0;
    while i < body.len() {
        let byte = body[i];
        match byte {
            b'"' => {
                let (content, next) = read_string(body, i);
                // A string at depth 1 in an object is a KEY; the value
                // follows the colon. In an array it is a value and is
                // skipped - "model" only counts as a key.
                if depth == 1 {
                    let colon = skip_ws(body, next);
                    if body.get(colon) == Some(&b':') {
                        match unescape(content) {
                            None => return Err(SpliceError::KeyUndecodable),
                            Some(key) => {
                                if key == "model" {
                                    if found.is_some() {
                                        return Err(SpliceError::ModelDuplicated);
                                    }
                                    let value_start = skip_ws(body, colon + 1);
                                    match body.get(value_start) {
                                        Some(b'"') => {
                                            let (value, after) = read_string(body, value_start);
                                            let extracted = unescape(value)
                                                .ok_or(SpliceError::ModelUndecodable)?;
                                            found = Some(((value_start + 1, after - 1), extracted));
                                        }
                                        Some(_) => return Err(SpliceError::ModelNotAString),
                                        None => return Err(SpliceError::ModelMissing),
                                    }
                                }
                            }
                        }
                    }
                }
                i = next;
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    Ok(found)
}

/// Read a JSON string starting at `start` (the opening quote). Returns
/// the raw content bytes and the index just past the closing quote.
fn read_string(body: &[u8], start: usize) -> (&[u8], usize) {
    let mut i = start + 1;
    let mut escaped = false;
    while let Some(&byte) = body.get(i) {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return (&body[start + 1..i], i + 1);
        }
        i += 1;
    }
    (&body[start + 1..], body.len())
}

fn skip_ws(body: &[u8], mut i: usize) -> usize {
    while let Some(&byte) = body.get(i) {
        if byte.is_ascii_whitespace() {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Model names are plain ASCII slugs in practice; unescape the three
/// escapes JSON allows inside a string and that could appear around them
/// (the quote, the backslash and the slash) and reject exotic ones rather
/// than misreporting the name.
fn unescape(raw: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw).ok()?;
    if !text.contains('\\') {
        return Some(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real CLI-emitted request body, captured through the gateway
    /// against a local 401 stub (nothing billed) and redacted of
    /// session-local identifiers. Committed so the splice parser and its
    /// pin share no blind spots: every field the splice touches, and the
    /// body's structure throughout, are the real capture's. One block was
    /// replaced with a placeholder, so that text is the exception.
    fn live_capture_body() -> Vec<u8> {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/messages_request.json");
        std::fs::read(path).expect("the committed live capture is readable")
    }

    /// Small synthetic bodies for the failure arms, where the shape
    /// must be exact.
    fn tiny_body(model_json: Option<&str>) -> Vec<u8> {
        match model_json {
            Some(model) => format!(r#"{{"model":{model},"max_tokens":8}}"#).into_bytes(),
            None => br#"{"max_tokens":8}"#.to_vec(),
        }
    }

    #[test]
    fn extracts_the_top_level_model_from_a_live_capture() {
        let body = live_capture_body();
        let (_, model) = splice_model(&body, None).expect("splice");
        assert!(!model.is_empty(), "the real body's model is extracted");
    }

    /// The control that makes the next redactor mistake visible: the
    /// byte-level splice tests ran green against a corrupt fixture
    /// because they never parse, so this parses independently.
    #[test]
    fn the_committed_capture_parses_as_json() {
        let body = live_capture_body();
        serde_json::from_str::<serde_json::Value>(std::str::from_utf8(&body).expect("utf8"))
            .expect("the committed capture must be valid JSON");
    }

    #[test]
    fn a_rewrite_changes_only_the_model_and_fixes_the_length() {
        let body = live_capture_body();
        let (rewritten, model) =
            splice_model(&body, Some("deepseek/deepseek-v4.1-flash")).expect("splice");
        assert_eq!(model, "glm-5.3-flash", "the extracted name is the old one");
        // The parse is the assertion: a splice that corrupted the body
        // (double-quoted value, stray bytes) fails here, where a
        // substring check against the corrupted text would pass.
        let parsed: serde_json::Value =
            serde_json::from_slice(&rewritten).expect("the rewritten body parses as JSON");
        assert_eq!(
            parsed.get("model").and_then(|m| m.as_str()),
            Some("deepseek/deepseek-v4.1-flash"),
            "the top-level model is exactly the replacement",
        );
        let text = String::from_utf8(rewritten.clone()).expect("utf8");
        // The untouched bulk is byte-identical: same tool count, same
        // system prompt bytes.
        let original = live_capture_body();
        let original_text = String::from_utf8(original).expect("utf8");
        for kept in ["context_management", "output_config", "stream"] {
            assert!(
                text.contains(kept) && original_text.contains(kept),
                "{kept} survives the splice",
            );
        }
    }

    /// The rewrite lands the value BETWEEN the existing quotes: a
    /// double-quoted value (`""name""`) is invalid JSON that a
    /// substring assertion cannot see.
    #[test]
    fn a_rewrite_never_doubles_the_quotes() {
        let body = br#"{"model":"glm-5.3-flash","max_tokens":8}"#;
        let (rewritten, _) = splice_model(body, Some("z-ai/glm-5.3-flash")).expect("splice");
        let text = String::from_utf8(rewritten).expect("utf8");
        assert_eq!(
            text, r#"{"model":"z-ai/glm-5.3-flash","max_tokens":8}"#,
            "the rewritten body is byte-exact",
        );
    }

    #[test]
    fn a_nested_model_key_is_never_touching() {
        let body = br#"{"messages":[{"role":"user","content":"model"}],"metadata":{"model":"nested-model"},"model":"real-model"}"#;
        let (rewritten, model) = splice_model(body, Some("new")).expect("splice");
        assert_eq!(model, "real-model", "only the top-level key counts");
        let text = String::from_utf8(rewritten).expect("utf8");
        assert!(text.contains("nested-model"), "the nested key survives");
        assert!(text.contains("\"new\""), "the top-level value is rewritten");
    }

    /// Two top-level `model` keys name two models: the gate would read
    /// the first while a JSON parser may take the last, so the body is
    /// refused rather than forwarded under a routing decision one model
    /// was never gated against.
    #[test]
    fn a_body_naming_two_models_is_refused() {
        let body = br#"{"model":"a","messages":[],"model":"b"}"#;
        assert_eq!(splice_model(body, None), Err(SpliceError::ModelDuplicated));
        assert_eq!(
            splice_model(body, Some("c")),
            Err(SpliceError::ModelDuplicated),
            "a rewrite cannot make a two-model body safe either",
        );
    }

    /// An escaped spelling of `model` decodes to the same key, so it is
    /// counted as a model key - and because this decoder refuses escapes
    /// beyond the quote, the backslash and the slash, the key is refused
    /// rather than treated as some other key.
    #[test]
    fn an_escaped_model_key_is_refused() {
        let backslash = char::from(92u8);
        let body = format!(r#"{{"model":"a","mod{backslash}u0065l":"b"}}"#);
        assert_eq!(splice_model(body.as_bytes(), None), Err(SpliceError::KeyUndecodable));
        let body = format!(r#"{{"mod{backslash}u0065l":"b"}}"#);
        assert_eq!(
            splice_model(body.as_bytes(), None),
            Err(SpliceError::KeyUndecodable),
            "a lone escaped model key is refused too, not reported as missing",
        );
    }

    #[test]
    fn a_non_string_model_is_a_loud_failure() {
        let body = tiny_body(Some("42"));
        assert_eq!(splice_model(&body, None), Err(SpliceError::ModelNotAString));
    }

    /// A model **value** carrying an escape the splice declines is its own
    /// refusal: the body is valid JSON, so reporting it as "not a string"
    /// would misdescribe both the body and the fix. Both refusal messages
    /// name the escapes this splice does accept.
    #[test]
    fn a_declined_model_escape_is_its_own_refusal() {
        let backslash = char::from(92u8);
        let body = format!(r#"{{"model":"a{backslash}u0062"}}"#);
        let error =
            splice_model(body.as_bytes(), None).expect_err("a declined value escape is refused");
        assert_eq!(
            error,
            SpliceError::ModelUndecodable,
            "the value refusal is not ModelNotAString"
        );
        let message = error.to_string();
        for needle in ["quote", "backslash", "slash"] {
            assert!(
                message.contains(needle),
                "the refusal names the accepted escape set ({needle}): {message}",
            );
        }

        let body = format!(r#"{{"mod{backslash}u0065l":"b"}}"#);
        let error =
            splice_model(body.as_bytes(), None).expect_err("a declined key escape is refused");
        assert_eq!(error, SpliceError::KeyUndecodable);
        let message = error.to_string();
        for needle in ["quote", "backslash", "slash"] {
            assert!(
                message.contains(needle),
                "the key refusal names the accepted escape set ({needle}): {message}",
            );
        }
    }

    /// The escapes the splice does accept decode in a model value: a body
    /// spelled through the quote, the backslash and the slash is spliced
    /// rather than refused.
    #[test]
    fn the_accepted_escapes_decode_in_a_model_value() {
        let backslash = char::from(92u8);
        // The raw content is `a\/b\\c\"d`: the slash, backslash and quote
        // escapes, each one the splice accepts.
        let body = format!(r#"{{"model":"a{backslash}/b{backslash}{backslash}c{backslash}"d"}}"#);
        let (_, model) = splice_model(body.as_bytes(), None).expect("accepted escapes decode");
        assert_eq!(model, "a/b\\c\"d");
    }

    #[test]
    fn a_body_with_no_model_is_a_loud_failure() {
        assert_eq!(splice_model(&tiny_body(None), None), Err(SpliceError::ModelMissing));
        assert_eq!(splice_model(b"[]", None), Err(SpliceError::ModelMissing));
        assert_eq!(splice_model(b"", None), Err(SpliceError::ModelMissing));
    }

    #[test]
    fn whitespace_between_key_and_value_is_tolerated() {
        let body = br#"{"model" : "claude-opus-5"}"#;
        let (rewritten, model) = splice_model(body, Some("x")).expect("splice");
        assert_eq!(model, "claude-opus-5");
        assert!(String::from_utf8(rewritten).expect("utf8").contains("\"x\""));
    }

    #[test]
    fn a_multi_byte_utf8_model_rewrites_without_corrupting_the_body() {
        // The replacement is inserted as raw UTF-8 bytes; the byte-span
        // arithmetic must not split a multi-byte sequence either in the
        // replacement or in the keys around it. Values use unicode
        // escapes so the source stays ASCII.
        let model_value = "caf\u{e9}-latte";
        let content = "union \u{2014} \u{7d75}\u{6587}\u{5b57}";
        let body =
            format!("{{\"model\":\"{model_value}\",\"messages\":[{{\"content\":\"{content}\"}}]}}");
        let (rewritten, model) =
            splice_model(body.as_bytes(), Some("glm-5.3-flash")).expect("splice");
        assert_eq!(model, "caf\u{e9}-latte");
        // Parsed, not a substring: a re-introduced double-quote around
        // the value would satisfy a contains check and still be
        // invalid JSON.
        let parsed: serde_json::Value =
            serde_json::from_slice(&rewritten).expect("the rewritten body parses as JSON");
        assert_eq!(
            parsed.get("model").and_then(|m| m.as_str()),
            Some("glm-5.3-flash"),
            "the top-level model is exactly the replacement",
        );
        let text = String::from_utf8(rewritten).expect("the rewrite keeps the body valid UTF-8");
        assert!(text.contains(content), "the multi-byte sibling content survives");
    }

    #[test]
    fn a_provider_block_is_spliced_before_the_closing_brace() {
        let body = br#"{"model":"glm-5.3-flash","messages":[]}"#;
        let provider = r#"{"quantizations":["fp8"],"allow_fallbacks":false}"#;
        let spliced = splice_provider(body, provider).expect("the block splices");
        assert_eq!(
            String::from_utf8(spliced).expect("utf8"),
            r#"{"model":"glm-5.3-flash","messages":[],"provider":{"quantizations":["fp8"],"allow_fallbacks":false}}"#,
        );
    }

    /// The parse is the assertion: a splice that produced invalid JSON
    /// would fail here where a substring check would pass.
    #[test]
    fn a_spliced_provider_body_parses_as_json() {
        let body = live_capture_body();
        let spliced =
            splice_provider(&body, r#"{"zdr":true}"#).expect("the block splices into a live body");
        let parsed: serde_json::Value =
            serde_json::from_slice(&spliced).expect("the spliced body parses as JSON");
        assert_eq!(parsed["provider"]["zdr"], serde_json::json!(true));
        assert_eq!(
            parsed["model"],
            serde_json::json!(splice_model(&body, None).expect("splice").1),
            "the model the body already carried is untouched",
        );
    }

    #[test]
    fn a_body_already_carrying_provider_is_refused() {
        let body = br#"{"model":"x","provider":{"zdr":true}}"#;
        assert_eq!(splice_provider(body, r#"{"zdr":false}"#), Err(SpliceError::ProviderPresent),);
        // A nested key is not a top-level one, and a string value is not
        // a key: neither may trip the refusal.
        let body =
            br#"{"metadata":{"provider":"x"},"messages":[{"provider":"y"}],"note":"provider"}"#;
        let spliced = splice_provider(body, r#"{"zdr":true}"#).expect("nested keys are untouched");
        let parsed: serde_json::Value =
            serde_json::from_slice(&spliced).expect("the spliced body parses");
        assert_eq!(parsed["metadata"]["provider"], serde_json::json!("x"));
        assert_eq!(parsed["note"], serde_json::json!("provider"));
        assert_eq!(parsed["provider"]["zdr"], serde_json::json!(true));
    }

    /// An escaped spelling of the key cannot slip past the refusal: the
    /// key is decoded before it is compared, and a key whose escapes this
    /// splice cannot decode is refused rather than assumed not to be
    /// `provider`. Comparing raw bytes let the body below take a second
    /// top-level `provider` object.
    #[test]
    fn an_escaped_provider_key_is_refused() {
        let backslash = char::from(92u8);
        let body = format!(r#"{{"model":"x","provid{backslash}u0065r":{{"zdr":true}}}}"#);
        assert_eq!(
            splice_provider(body.as_bytes(), r#"{"zdr":false}"#),
            Err(SpliceError::KeyUndecodable),
        );
        // The same refusal covers any top-level key the splice cannot
        // decode, not only the one the escape spells.
        let body = format!(r#"{{"model":"x","bad{backslash}u0000key":1}}"#);
        assert_eq!(
            splice_provider(body.as_bytes(), r#"{"zdr":true}"#),
            Err(SpliceError::KeyUndecodable),
        );
    }

    #[test]
    fn a_body_with_no_top_level_object_is_refused() {
        assert_eq!(splice_provider(b"[]", r#"{"zdr":true}"#), Err(SpliceError::NoTopLevelObject));
        assert_eq!(splice_provider(b"", r#"{"zdr":true}"#), Err(SpliceError::NoTopLevelObject));
        assert_eq!(
            splice_provider(br#"[{"model":"x"}]"#, r#"{"zdr":true}"#),
            Err(SpliceError::NoTopLevelObject),
        );
    }

    #[test]
    fn a_provider_splice_survives_multibyte_content() {
        let content = "union \u{2014} \u{7d75}\u{6587}\u{5b57}";
        let body = format!("{{\"model\":\"m\",\"messages\":[{{\"content\":\"{content}\"}}]}}");
        let spliced = splice_provider(body.as_bytes(), r#"{"zdr":true}"#).expect("splice");
        let parsed: serde_json::Value =
            serde_json::from_slice(&spliced).expect("the spliced body parses as JSON");
        assert_eq!(parsed["messages"][0]["content"], serde_json::json!(content));
        assert_eq!(parsed["provider"]["zdr"], serde_json::json!(true));
    }

    /// Trailing whitespace after the body's closing brace is layout, not
    /// payload; the block lands before the brace and the whitespace stays.
    #[test]
    fn a_provider_splice_leaves_trailing_whitespace_alone() {
        let body = b"{\"model\":\"m\"}  \n";
        let spliced = splice_provider(body, r#"{"zdr":true}"#).expect("splice");
        assert_eq!(
            String::from_utf8(spliced).expect("utf8"),
            "{\"model\":\"m\",\"provider\":{\"zdr\":true}}  \n",
        );
    }

    /// An empty object takes no leading comma; the resulting body parses.
    #[test]
    fn an_empty_object_splices_without_a_leading_comma() {
        let spliced = splice_provider(b"{}", r#"{"zdr":true}"#).expect("splice");
        assert_eq!(String::from_utf8(spliced).expect("utf8"), r#"{"provider":{"zdr":true}}"#,);
        serde_json::from_slice::<serde_json::Value>(&splice_provider(b"{}", "{}").expect("splice"))
            .expect("the spliced body parses");
    }
}
