//! The web tools' validation and formatting.

use super::*;

#[test]
fn web_input_validation_reports_the_reference_shapes() {
    let invalid = validate("WebFetch", &json!({"url": "nope", "prompt": "hi"})).expect("invalid");
    assert!(invalid.content.contains("\"code\": \"invalid_format\""));
    assert!(invalid.tool_use_result.contains("\"format\": \"url\""));
    let invalid = validate("WebFetch", &json!({"url": "https://example.com"})).expect("invalid");
    assert!(invalid.content.contains("The parameter `prompt` type is expected as `string`"));
    let invalid = validate("WebSearch", &json!({"query": "q"})).expect("invalid");
    assert!(invalid.content.contains("\"code\": \"too_small\""));
    assert!(invalid.tool_use_result.contains("\"minimum\": 2"));
    let invalid = validate(
        "WebSearch",
        &json!({"query": "ok", "allowed_domains": ["a.com"], "blocked_domains": ["b.com"]}),
    )
    .expect("invalid");
    assert_eq!(
        invalid.content,
        "<tool_use_error>Error: Cannot specify both allowed_domains and blocked_domains in the same request</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        "Error: Error: Cannot specify both allowed_domains and blocked_domains in the same request"
    );
    assert_eq!(validate("WebFetch", &json!({"url": "https://example.com", "prompt": "hi"})), None);
    assert_eq!(validate("WebSearch", &json!({"query": "claude code"})), None);
}

#[test]
fn web_search_query_length_counts_utf16_code_units() {
    // Zod's string minLength counts JavaScript UTF-16 code units: one
    // astral character is two units and passes, the combining pair is two.
    assert_eq!(validate("WebSearch", &json!({"query": "\u{1F600}"})), None);
    assert_eq!(validate("WebSearch", &json!({"query": "e\u{0301}"})), None);
    assert_eq!(validate("WebSearch", &json!({"query": "\u{1F600}a"})), None);
    let invalid = validate("WebSearch", &json!({"query": "a"})).expect("too short");
    assert!(invalid.content.contains("\"minimum\": 2"));
    assert!(invalid.content.contains("\"path\": [\n      \"query\"\n    ]"));
}

#[test]
fn web_search_domain_arrays_report_per_element_issues() {
    let issue = |field: &str, index: usize| {
        format!(
            "  {{\n    \"expected\": \"string\",\n    \"code\": \"invalid_type\",\n    \"path\": [\n      \"{field}\",\n      {index}\n    ],\n    \"message\": \"Invalid input\"\n  }}"
        )
    };
    let invalid = validate("WebSearch", &json!({"query": "probe search", "allowed_domains": [5]}))
        .expect("a number element");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: WebSearch failed due to the following issue:\nThe parameter `allowed_domains[0]` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        format!("InputValidationError: [\n{}\n]", issue("allowed_domains", 0))
    );
    // A valid element before the bad one reports only the bad index.
    let invalid = validate(
        "WebSearch",
        &json!({"query": "probe search", "allowed_domains": ["ok.example", 5]}),
    )
    .expect("a mixed array");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: WebSearch failed due to the following issue:\nThe parameter `allowed_domains[1]` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        format!("InputValidationError: [\n{}\n]", issue("allowed_domains", 1))
    );
    // Two bad elements pluralize the sentence and list indexes in order.
    let invalid =
        validate("WebSearch", &json!({"query": "probe search", "allowed_domains": [5, true]}))
            .expect("two bad elements");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: WebSearch failed due to the following issues:\nThe parameter `allowed_domains[0]` type is expected as `string` but provided as `unknown`\nThe parameter `allowed_domains[1]` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        format!(
            "InputValidationError: [\n{},\n{}\n]",
            issue("allowed_domains", 0),
            issue("allowed_domains", 1)
        )
    );
    // Both fields report allowed_domains before blocked_domains.
    let invalid = validate(
        "WebSearch",
        &json!({"query": "probe search", "allowed_domains": [5], "blocked_domains": [true]}),
    )
    .expect("both fields bad");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: WebSearch failed due to the following issues:\nThe parameter `allowed_domains[0]` type is expected as `string` but provided as `unknown`\nThe parameter `blocked_domains[0]` type is expected as `string` but provided as `unknown`</tool_use_error>"
    );
    assert_eq!(
        invalid.tool_use_result,
        format!(
            "InputValidationError: [\n{},\n{}\n]",
            issue("allowed_domains", 0),
            issue("blocked_domains", 0)
        )
    );
    // Null, nested-array and object elements are all non-string elements.
    for (field, value) in [
        ("allowed_domains", json!([null])),
        ("allowed_domains", json!([["x"]])),
        ("allowed_domains", json!([{}])),
        ("blocked_domains", json!([null])),
        ("blocked_domains", json!([true])),
        ("blocked_domains", json!(["ok.example", 7])),
    ] {
        let input = json!({"query": "probe search", field: value});
        let invalid = validate("WebSearch", &input).expect("a non-string element");
        let expected = usize::from(
            field == "blocked_domains" && value.as_array().is_some_and(|items| items.len() == 2),
        );
        assert!(
            invalid.content.contains(&format!(
                "The parameter `{field}[{expected}]` type is expected as `string`"
            )),
            "{}",
            invalid.content
        );
    }
    // A non-array field keeps the whole-field array issue.
    let invalid =
        validate("WebSearch", &json!({"query": "probe search", "allowed_domains": "example.com"}))
            .expect("a string field");
    assert_eq!(
        invalid.content,
        "<tool_use_error>InputValidationError: WebSearch failed due to the following issue:\nThe parameter `allowed_domains` type is expected as `array` but provided as `unknown`</tool_use_error>"
    );
    assert!(invalid.tool_use_result.contains("\"expected\": \"array\""));
    // Valid string arrays and empty arrays pass.
    for input in [
        json!({"query": "probe search", "allowed_domains": ["example.com"]}),
        json!({"query": "probe search", "blocked_domains": []}),
        json!({"query": "probe search", "allowed_domains": [], "blocked_domains": []}),
    ] {
        assert_eq!(validate("WebSearch", &input), None);
    }
}

#[test]
fn web_search_results_format_like_the_reference() {
    let host = MockWebHost::new();
    let data = json!({
        "query": "claude code",
        "results": ["done"],
        "durationSeconds": 0.002,
        "searchCount": 0,
    });
    assert_eq!(
        search_content(&host, &data),
        "Web search results for query: \"claude code\"\n\ndone\n\n\nREMINDER: You MUST include the sources above in your response to the user using markdown hyperlinks."
    );
    let links = json!({
        "query": "x",
        "results": [{"tool_use_id": "t", "content": [{"title": "T", "url": "https://e.com"}]}],
        "durationSeconds": 0.0,
        "searchCount": 1,
    });
    assert!(
        search_content(&host, &links)
            .contains("Links: [{\"title\":\"T\",\"url\":\"https://e.com\"}]")
    );
    let empty = json!({"query": "x", "results": [{"tool_use_id": "t", "content": []}], "durationSeconds": 0.0, "searchCount": 1});
    assert!(search_content(&host, &empty).contains("No links found."));
    // `Vk`: a text answer without a search result is the results array.
    let content = vec![json!({"type": "text", "text": "done"})];
    let built = search_results(&content, "q", 0.0).expect("a text result");
    assert_eq!(built["results"], json!(["done"]));
    assert_eq!(built["searchCount"], 0);
}

#[test]
fn web_search_links_omit_absent_fields_and_box_primitive_entries() {
    let host = MockWebHost::new();
    let build = |items: Vec<Value>| {
        let content = vec![json!({
            "type": "web_search_tool_result",
            "tool_use_id": "t",
            "content": items,
        })];
        search_results(&content, "q", 0.0).expect("valid search result")
    };
    // JavaScript property access: an absent key is `undefined` and
    // JSON.stringify omits it; an explicit null stays.
    assert_eq!(
        build(vec![json!({
            "type": "web_search_result",
            "url": "https://example.com/a",
            "encrypted_content": "probe",
            "page_age": null,
        })])["results"][0]["content"],
        json!([{"url": "https://example.com/a"}])
    );
    assert_eq!(
        build(vec![json!({
            "type": "web_search_result",
            "title": "t",
            "encrypted_content": "probe",
            "page_age": null,
        })])["results"][0]["content"],
        json!([{"title": "t"}])
    );
    let bare = build(vec![json!({"type": "web_search_result", "encrypted_content": "probe"})]);
    assert_eq!(bare["results"][0]["content"], json!([{}]));
    // Non-object entries read both properties as undefined on JS boxing.
    for entry in [json!({}), json!("str"), json!(42), json!([[]])] {
        assert_eq!(build(vec![entry])["results"][0]["content"], json!([{}]));
    }
    // A mixed array keeps the valid entry and boxes the primitive to `{}`.
    let mixed = build(vec![
        json!({"type": "web_search_result", "title": "One", "url": "https://one.example/"}),
        json!("x"),
    ]);
    assert_eq!(
        mixed["results"][0]["content"],
        json!([{"title": "One", "url": "https://one.example/"}, {}])
    );
    // Explicit nulls and non-string values are kept as they are.
    assert_eq!(
        build(vec![json!({"title": null, "url": null})])["results"][0]["content"],
        json!([{"title": null, "url": null}])
    );
    assert_eq!(
        build(vec![json!({"title": 42, "url": true})])["results"][0]["content"],
        json!([{"title": 42, "url": true}])
    );
    // The rendered Links line carries the omitted keys.
    let rendered = build(vec![json!({"url": "https://example.com/a"})]);
    assert!(
        search_content(&host, &rendered).contains("Links: [{\"url\":\"https://example.com/a\"}]"),
        "{}",
        search_content(&host, &rendered)
    );
}

#[test]
fn web_search_error_sentence_stringifies_the_code_like_javascript() {
    let build = |content: Value| {
        let blocks = vec![json!({
            "type": "web_search_tool_result",
            "tool_use_id": "t",
            "content": content,
        })];
        search_results(&blocks, "q", 0.0).expect("valid search result")["results"][0].clone()
    };
    for (content, expected) in [
        (json!({}), "Web search error: undefined"),
        (json!(true), "Web search error: undefined"),
        (json!(5), "Web search error: undefined"),
        (json!("str"), "Web search error: undefined"),
        (json!({"type": "web_search_tool_result_error"}), "Web search error: undefined"),
        (
            json!({"type": "web_search_tool_result_error", "error_code": null}),
            "Web search error: null",
        ),
        (json!({"type": "web_search_tool_result_error", "error_code": 7}), "Web search error: 7"),
        (
            json!({"type": "web_search_tool_result_error", "error_code": 1.5}),
            "Web search error: 1.5",
        ),
        (
            json!({"type": "web_search_tool_result_error", "error_code": true}),
            "Web search error: true",
        ),
        (
            json!({"type": "web_search_tool_result_error", "error_code": {"a": 1}}),
            "Web search error: [object Object]",
        ),
        (
            json!({"type": "web_search_tool_result_error", "error_code": ["a", "b"]}),
            "Web search error: a,b",
        ),
        (
            json!({"type": "web_search_tool_result_error", "error_code": ["a", null, 2]}),
            "Web search error: a,,2",
        ),
        (
            json!({"type": "web_search_tool_result_error", "error_code": [1, [2, 3]]}),
            "Web search error: 1,2,3",
        ),
        (json!({"type": "web_search_tool_result_error", "error_code": []}), "Web search error: "),
        (json!({"type": "web_search_tool_result_error", "error_code": ""}), "Web search error: "),
        (
            json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}),
            "Web search error: unavailable",
        ),
    ] {
        assert_eq!(build(content.clone()), json!(expected), "{content}");
    }
}

#[tokio::test]
async fn search_reports_thrown_result_shapes_as_tool_errors() {
    let cases = [
        (
            json!({"type": "web_search_tool_result", "tool_use_id": "t", "content": null}),
            "null is not an object (evaluating 'T.content.error_code')",
        ),
        (
            json!({"type": "web_search_tool_result", "tool_use_id": "t"}),
            "undefined is not an object (evaluating 'T.content.error_code')",
        ),
        (
            json!({"type": "web_search_tool_result", "tool_use_id": "t", "content": [null]}),
            "null is not an object (evaluating 'w.title')",
        ),
        (
            json!({
                "type": "web_search_tool_result",
                "tool_use_id": "t",
                "content": [null, {"title": "Two", "url": "https://two.example/"}],
            }),
            "null is not an object (evaluating 'w.title')",
        ),
    ];
    for (block, expected) in cases {
        let mut host = MockWebHost::new();
        host.stream_content = vec![block];
        let outcome = search(&host, &json!({"query": "q"})).await;
        let NativeOutcome::Answered(result) = outcome else {
            panic!("a thrown result shape answers a failed result, got {outcome:?}");
        };
        assert!(result.is_error, "{expected}");
        assert_eq!(result.text(), expected);
        assert_eq!(result.tool_use_result, None);
    }
}

#[tokio::test]
async fn the_search_links_line_comes_from_the_host_json_string() {
    let mut host = MockWebHost::new();
    // The host's JS-compatible serializer writes what serde_json would not;
    // the Links line carries the host's string verbatim.
    host.json_string_override = Some(|value: &Value| {
        format!("HOST-JSON({})", value[0]["url"].as_str().unwrap_or_default())
    });
    host.stream_content = vec![json!({
        "type": "web_search_tool_result",
        "tool_use_id": "t",
        "content": [{"title": "T", "url": "https://e.com"}],
    })];
    let outcome = search(&host, &json!({"query": "rust"})).await;
    let text = outcome_text(&outcome);
    assert!(text.contains("Links: HOST-JSON(https://e.com)\n\n"), "{text}");
    assert!(!text.contains("[{\"title\":\"T\""), "{text}");
}

#[test]
fn the_summarizer_content_caps_match_the_reference() {
    // `vYe`: 100,000 UTF-16 units plus the truncation note.
    let short = "a".repeat(100_000);
    assert_eq!(capped_content(&short), short);
    let long = format!("{}b", "a".repeat(100_000));
    assert_eq!(
        capped_content(&long),
        format!("{}\n\n[Content truncated due to length...]", "a".repeat(100_000))
    );
    // The cap counts UTF-16 units, so an astral character is two units.
    let astral = "\u{1F600}".repeat(50_000);
    let (sliced, truncated) = truncate_utf16(&astral, 100_000);
    assert_eq!(sliced, astral);
    assert!(!truncated);
    // A cut through an astral character is `String.prototype.slice` over
    // UTF-16 units: the lone high surrogate is kept, and the reference's
    // UTF-8 wire carries it as U+FFFD. Measured through the MITM proxy: the
    // summarizer body ends EF BF BD before the truncation note.
    let (sliced, truncated) = truncate_utf16(&astral, 99_999);
    assert_eq!(sliced, format!("{}\u{FFFD}", "\u{1F600}".repeat(49_999)));
    assert_eq!(utf16_len(&sliced), 99_999);
    assert!(truncated);
    // A cut exactly at a character boundary keeps whole characters only.
    let (sliced, truncated) = truncate_utf16(&astral, 99_998);
    assert_eq!(sliced, "\u{1F600}".repeat(49_999));
    assert!(truncated);
    // The summarizer content: one BMP unit then 50,000 astral characters, so
    // the 100,000-unit cap splits the last kept character.
    let content = format!("x{}", "\u{1F600}".repeat(50_000));
    let capped = capped_content(&content);
    let body =
        capped.strip_suffix("\n\n[Content truncated due to length...]").expect("truncation note");
    assert_eq!(body, format!("x{}\u{FFFD}", "\u{1F600}".repeat(49_999)));
    assert_eq!(utf16_len(body), 100_000);
    assert!(body.as_bytes().ends_with(&[0xEF, 0xBF, 0xBD]));
    // `String.prototype.slice(start)` from a unit offset: a start between an
    // astral character's two units keeps its lone low surrogate, which the
    // wire carries as U+FFFD; a start on a character's first unit keeps it
    // whole.
    let offset = "a\u{1F600}b";
    assert_eq!(slice_utf16_from(offset, 0), offset);
    assert_eq!(slice_utf16_from(offset, 1), "\u{1F600}b");
    assert_eq!(slice_utf16_from(offset, 2), "\u{FFFD}b");
    assert_eq!(slice_utf16_from(offset, 3), "b");
    assert_eq!(slice_utf16_from(offset, 4), "");
    // `Byt`: the HTML is sliced to 1 MiB and the note follows the markdown.
    let html = format!("<p>{}</p>", "a".repeat(1_048_576));
    let markdown = html_to_markdown_capped(&html);
    assert!(markdown.ends_with("\n\n[Content truncated due to length...]"));
    // A frameset-first page detaches the turndown root; the reference's
    // catch returns the full raw HTML input, uncut and without the note.
    let frameset = r#"<frameset><frame src="x"></frameset><p>after</p>"#;
    assert_eq!(html_to_markdown_capped(frameset), frameset);
    let long = format!(r#"<frameset><frame src="x"></frameset><p>{}</p>"#, "a".repeat(1_048_576));
    assert_eq!(html_to_markdown_capped(&long), long);
    // A frameset after body content leaves the wrapper in place.
    assert_eq!(
        html_to_markdown_capped(r#"<p>before</p><frameset><frame src="x"></frameset>"#),
        "before"
    );
}

/// The compressed fixtures all decode to `PLAIN`: gzip, brotli, a
/// zlib-wrapped deflate stream and a raw deflate stream.
const PLAIN: &[u8] = b"<p>hello</p>";
const GZIP: &[u8] = &[
    31, 139, 8, 0, 0, 0, 0, 0, 0, 19, 179, 41, 176, 203, 72, 205, 201, 201, 183, 209, 47, 176, 3,
    0, 68, 251, 174, 210, 12, 0, 0, 0,
];
const BROTLI: &[u8] = &[139, 5, 128, 60, 112, 62, 104, 101, 108, 108, 111, 60, 47, 112, 62, 3];
const ZLIB_DEFLATE: &[u8] =
    &[120, 156, 179, 41, 176, 203, 72, 205, 201, 201, 183, 209, 47, 176, 3, 0, 27, 42, 4, 24];
const RAW_DEFLATE: &[u8] = &[179, 41, 176, 203, 72, 205, 201, 201, 183, 209, 47, 176, 3, 0];

/// Decodes one body through the streaming decoder, feeding it in one chunk.
fn decode(header: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = BodyDecoder::new(header);
    decoder.push(body)?;
    decoder.finish()
}

/// Decodes one response body through the status-gated decoder.
fn decode_response(status: u16, header: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = BodyDecoder::response(status, header);
    decoder.push(body)?;
    decoder.finish()
}

/// The page body's `content-encoding` decode: trimmed and lowercased single
/// tokens select the gzip-family, br or deflate decoder, while a composite
/// list, identity, an empty value and unknown tokens pass the bytes through.
/// The gzip-family tokens use `zlib.createUnzip`, which also accepts a
/// zlib-wrapped body, and deflate prepends a zlib header to a raw stream.
#[test]
fn content_encoding_tokens_decode_or_pass_the_page_body_through() {
    let plain = PLAIN.to_vec();
    let decoded = |header: &str, body: &[u8]| {
        decode(header, body).unwrap_or_else(|error| panic!("{header}: {error}"))
    };
    for header in ["gzip", " GZIP ", "x-gzip", "compress", "x-compress"] {
        assert_eq!(decoded(header, GZIP), plain, "{header}");
        assert_eq!(decoded(header, ZLIB_DEFLATE), plain, "{header}");
    }
    assert_eq!(decoded("br", BROTLI), plain);
    assert_eq!(decoded(" BR ", BROTLI), plain);
    assert_eq!(decoded("deflate", ZLIB_DEFLATE), plain);
    assert_eq!(decoded("deflate", RAW_DEFLATE), plain);
    for header in ["", "identity", "foo", "gzip, deflate", "gzip, br"] {
        assert_eq!(decode(header, PLAIN), Ok(plain.clone()), "{header:?}");
    }
}

/// A decode failure carries the reference's Node zlib/brotli sentence for
/// the failure's cause: the header checks, the trailer checksums and the
/// deflate block header.
#[test]
fn content_encoding_decode_failures_carry_the_reference_sentences() {
    let plain = PLAIN.to_vec();
    for header in ["gzip", " x-gzip ", "GZIP", "compress", "x-compress"] {
        assert_eq!(decode(header, &plain), Err("incorrect header check".to_owned()), "{header:?}");
    }
    assert_eq!(decode("br", &plain), Err("Decompression failed".to_owned()));
    assert_eq!(decode("deflate", &plain), Err("invalid code lengths set".to_owned()));
    // A gzip header naming another compression method or setting reserved
    // flag bits, and a zlib header naming another compression method.
    let mut bad_method = GZIP.to_vec();
    bad_method[2] = 9;
    assert_eq!(decode("gzip", &bad_method), Err("unknown compression method".to_owned()));
    let mut bad_flags = GZIP.to_vec();
    bad_flags[3] = 0x80;
    assert_eq!(decode("gzip", &bad_flags), Err("unknown header flags set".to_owned()));
    let mut bad_zlib = ZLIB_DEFLATE.to_vec();
    bad_zlib[..2].copy_from_slice(&[0x09, 0x34]);
    assert_eq!(decode("gzip", &bad_zlib), Err("unknown compression method".to_owned()));
    // A corrupted gzip CRC-32 or ISIZE trailer and a corrupted zlib Adler-32
    // trailer.
    let mut bad_crc = GZIP.to_vec();
    bad_crc[GZIP.len() - 8] ^= 0xff;
    assert_eq!(decode("gzip", &bad_crc), Err("incorrect data check".to_owned()));
    let mut bad_len = GZIP.to_vec();
    bad_len[GZIP.len() - 4] ^= 0xff;
    assert_eq!(decode("gzip", &bad_len), Err("incorrect length check".to_owned()));
    let mut bad_adler = ZLIB_DEFLATE.to_vec();
    bad_adler[ZLIB_DEFLATE.len() - 1] ^= 0xff;
    assert_eq!(decode("deflate", &bad_adler), Err("incorrect data check".to_owned()));
    // Raw deflate behind the adapter's implicit zlib header checks an
    // Adler-32 trailer when four bytes follow the stream.
    let mut raw_bad_adler = RAW_DEFLATE.to_vec();
    raw_bad_adler.extend_from_slice(&[1, 2, 3, 4]);
    assert_eq!(decode("deflate", &raw_bad_adler), Err("incorrect data check".to_owned()));
    // A corrupt deflate block header (BTYPE 3) inside a zlib stream and a
    // gzip member.
    let mut bad_block = ZLIB_DEFLATE.to_vec();
    bad_block[2] = 0xff;
    assert_eq!(decode("deflate", &bad_block), Err("invalid block type".to_owned()));
    let mut bad_gzip_block = GZIP.to_vec();
    bad_gzip_block[10] = 0xff;
    assert_eq!(decode("gzip", &bad_gzip_block), Err("invalid block type".to_owned()));
}

/// The reference finishes its decoders with `finishFlush: Z_SYNC_FLUSH` /
/// `BROTLI_OPERATION_FLUSH`, so empty and truncated encoded bodies are
/// accepted with the output decoded so far, and a raw deflate stream ending
/// in a sync-flush marker needs no final block.
#[test]
fn content_encoding_accepts_incomplete_streams_like_the_reference_flush() {
    // A raw deflate stream ending with `Z_SYNC_FLUSH` (00 00 ff ff) and no
    // final block, measured on Node's `createUnzip` with the adapter's
    // `finishFlush`: it decodes to PLAIN.
    const SYNC_FLUSH_RAW_DEFLATE: &[u8] =
        &[178, 41, 176, 203, 72, 205, 201, 201, 183, 209, 47, 176, 3, 0, 0, 0, 255, 255];
    for header in ["gzip", "deflate", "br"] {
        assert_eq!(decode(header, &[]), Ok(Vec::new()), "{header}: empty body");
    }
    for (header, full, half) in [
        ("gzip", GZIP, b"<p>he".as_slice()),
        ("deflate", ZLIB_DEFLATE, b"<p>hell".as_slice()),
        ("deflate", RAW_DEFLATE, b"<p>hel".as_slice()),
        ("br", BROTLI, b"<p>he".as_slice()),
    ] {
        assert_eq!(decode(header, &full[..full.len() / 2]), Ok(half.to_vec()), "{header}: half");
        assert_eq!(
            decode(header, &full[..full.len() - 1]),
            Ok(PLAIN.to_vec()),
            "{header}: one byte short"
        );
    }
    assert_eq!(decode("deflate", SYNC_FLUSH_RAW_DEFLATE), Ok(PLAIN.to_vec()));
}

/// The reference deletes `content-encoding` on a 204 response before choosing
/// a decoder, and pipes every other response (non-2xx included) through the
/// decoder before its status check.
#[test]
fn content_encoding_status_gating_matches_the_reference() {
    // A 204 response skips the decoder: an empty gzip body is an empty page,
    // and a non-empty one passes through untouched.
    assert_eq!(decode_response(204, "gzip", &[]), Ok(Vec::new()));
    assert_eq!(decode_response(204, "gzip", b"raw"), Ok(b"raw".to_vec()));
    // A malformed encoded body on a 404 response reports the decoder
    // sentence rather than the HTTP-error sentence.
    let decoded = decode_response(404, "gzip", b"<p>hello</p>");
    assert_eq!(decoded, Err("incorrect header check".to_owned()));
    assert_eq!(non_success_result(decoded, 404, "Not Found", None), "incorrect header check");
    // A well-formed encoded 404 body still reports the HTTP-error sentence.
    let decoded = decode_response(404, "gzip", GZIP);
    assert_eq!(decoded, Ok(PLAIN.to_vec()));
    assert_eq!(
        non_success_result(decoded, 404, "Not Found", None),
        http_error_sentence(404, "Not Found", None)
    );
}

/// The decoded bytes, not the compressed ones, are capped: a gzip body that
/// expands past MAX_BODY reports the max-content sentence, and the decode
/// stops as soon as the decoded length crosses the cap.
#[test]
fn content_encoding_gzip_bomb_fails_at_the_decoded_cap() {
    use std::io::Write as _;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let zeros = vec![0u8; 64 * 1024];
    let mut written = 0usize;
    while written < MAX_BODY + 1024 * 1024 {
        encoder.write_all(&zeros).expect("write zeros");
        written += zeros.len();
    }
    let bomb = encoder.finish().expect("finish gzip");
    assert!(bomb.len() < MAX_BODY, "the compressed bomb is small: {}", bomb.len());
    assert_eq!(decode("gzip", &bomb), Err(max_content_sentence()));
}

/// Compressed bytes slightly over MAX_BODY that decode under the cap are
/// accepted: the cap is on the decoded stream, and the compressed body is
/// consumed chunk by chunk rather than buffered.
#[test]
fn content_encoding_accepts_compressed_bytes_over_the_cap_when_decoded_fits() {
    // A gzip comment pads the compressed bytes past MAX_BODY while the
    // decoded body stays the 12-byte PLAIN page.
    let mut padded = Vec::with_capacity(MAX_BODY + 64);
    padded.extend_from_slice(&GZIP[..10]);
    padded[3] = 0x10;
    let comment_start = padded.len();
    padded.resize(comment_start + MAX_BODY + 1, b'a');
    padded.push(0);
    padded.extend_from_slice(&GZIP[10..]);
    assert!(padded.len() > MAX_BODY);
    let mut decoder = BodyDecoder::new("gzip");
    for chunk in padded.chunks(64 * 1024) {
        decoder.push(chunk).expect("the comment is skipped incrementally");
    }
    assert_eq!(decoder.finish(), Ok(PLAIN.to_vec()));
}

#[tokio::test]
async fn the_summarizer_streams_its_request() {
    let mut host = MockWebHost::new();
    host.stream_content = vec![json!({"type": "text", "text": "streamed summary"})];
    host.stream_usage = Some(json!({"input_tokens": 3}));
    let summary = summarize(&host, "what is it", "page content", false).await.expect("summary");
    assert_eq!(summary, "streamed summary");
    {
        let requests = host.requests.lock().expect("the mock request log");
        let request = requests.last().expect("the summarizer request");
        assert_eq!(request["stream"], true);
        assert_eq!(request["model"], "claude-test-model");
        assert_eq!(request["system"][0]["text"], "You are Forge, an AI coding agent.");
    }
    let usages = host.usages.lock().expect("the mock usage log").clone();
    assert_eq!(usages, vec![json!({"input_tokens": 3})]);
    // A stream with no text block answers the same fallback sentence.
    let empty = MockWebHost::new();
    assert_eq!(
        summarize(&empty, "what is it", "page content", false).await.expect("fallback"),
        "No response from model"
    );
}

#[test]
fn preapproved_hosts_and_paths_match_the_reference() {
    // A hostname-only entry.
    assert!(preapproved("docs.python.org", "/3/library/re.html"));
    assert!(!preapproved("docs.python.org.evil.com", "/3/"));
    // A host and path prefix: the exact prefix and a slash below it.
    assert!(preapproved("github.com", "/anthropics/claude-code"));
    assert!(preapproved("github.com", "/anthropics/claude-code/"));
    assert!(preapproved("github.com", "/anthropics/claude-code/blob/main/x.md"));
    assert!(!preapproved("github.com", "/evil/claude-code"));
    // The same host with a path outside its prefixes is not preapproved.
    assert!(!preapproved("go.dev", "/blog"));
    assert!(preapproved("go.dev", "/doc"));
    assert!(preapproved("go.dev", "/doc/"));
    assert!(!preapproved("go.dev", "/documentation"));
    // An encoded slash, backslash or dot in the path defeats the match,
    // including double-encoded forms.
    for path in [
        "/anthropics/claude-code%2Fblob",
        "/anthropics/claude-code%2fblob",
        "/anthropics/claude-code%252Fblob",
        "/anthropics/claude-code%5Cblob",
        "/anthropics/claude-code%2Eblob",
    ] {
        assert!(!preapproved("github.com", path), "{path}");
    }
    // A percent sign that does not lead to a separator is fine.
    assert!(preapproved("github.com", "/anthropics/claude-code%20code"));
    assert!(encoded_separator("%2f"));
    assert!(encoded_separator("%252f"));
    assert!(encoded_separator("%25252f"));
    assert!(!encoded_separator("%2g"));
    assert!(!encoded_separator("%25"));
    // `preapproved_url` reads host and path.
    assert!(preapproved_url("https://docs.python.org/3/"));
    assert!(!preapproved_url("https://example.com/"));
}

#[test]
fn the_summarizer_prompt_has_the_two_measured_instructions() {
    let strict = fetched_prompt("what is it", "content", false);
    assert_eq!(
        strict,
        format!(
            "\nWeb page content:\n---\ncontent\n---\n\nwhat is it\n\nProvide a concise response based only on the content above. In your response:\n{REPORTING_RULES}\n"
        )
    );
    let lean = fetched_prompt("what is it", "content", true);
    assert_eq!(
        lean,
        "\nWeb page content:\n---\ncontent\n---\n\nwhat is it\n\nProvide a concise response based on the content above. Include relevant details, code examples, and documentation excerpts as needed.\n"
    );
    assert_eq!(utf16_len("a\u{1F600}"), 3);
}

#[test]
fn the_status_table_ttl_and_redirect_strip_match_the_reference() {
    // Node's STATUS_CODES with its Unknown Status fallback.
    assert_eq!(status_text(410), "Gone");
    assert_eq!(status_text(206), "Partial Content");
    assert_eq!(status_text(418), "I'm a Teapot");
    assert_eq!(status_text(599), "Unknown Status");
    // The env accessor is `D.int({min:1,digitsOnly:true})`: signed digits
    // only, at least 1, else the 900,000 default.
    assert_eq!(cache_ttl_ms_from(Some("0")), FETCH_CACHE_TTL_MS);
    assert_eq!(cache_ttl_ms_from(Some("120000")), 120_000);
    assert_eq!(cache_ttl_ms_from(Some(" +007 ")), 7);
    // JavaScript's trim set, not Unicode White_Space: NEL is kept (and
    // fails the digits check), a BOM is trimmed.
    assert_eq!(cache_ttl_ms_from(Some("42\u{85}")), FETCH_CACHE_TTL_MS);
    assert_eq!(cache_ttl_ms_from(Some("\u{feff}42")), 42);
    assert_eq!(cache_ttl_ms_from(Some("\u{a0}42\u{2028}")), 42);
    assert_eq!(cache_ttl_ms_from(Some("-5")), FETCH_CACHE_TTL_MS);
    assert_eq!(cache_ttl_ms_from(Some("1.5")), FETCH_CACHE_TTL_MS);
    assert_eq!(cache_ttl_ms_from(Some("nonsense")), FETCH_CACHE_TTL_MS);
    assert_eq!(cache_ttl_ms_from(None), FETCH_CACHE_TTL_MS);
    // One leading `www.` only: www.example.com to www.www.example.com is a
    // different host and is reported, not followed.
    let from = reqwest::Url::parse("https://www.example.com/page").expect("url");
    let twice = reqwest::Url::parse("https://www.www.example.com/x").expect("url");
    assert!(!redirect_allowed(&from, &twice));
    let bare = reqwest::Url::parse("https://example.com/x").expect("url");
    assert!(redirect_allowed(&from, &bare));
}

#[test]
fn the_deadline_size_and_redirect_relay_match_the_reference() {
    // `Ypt`: the env accessor keeps 0 (no deadline) and rejects junk.
    assert_eq!(deadline_ms_from(None), 300_000);
    assert_eq!(deadline_ms_from(Some("0")), 0);
    assert_eq!(deadline_ms_from(Some("1500")), 1_500);
    assert_eq!(deadline_ms_from(Some("-5")), 300_000);
    assert_eq!(deadline_ms_from(Some("1.5")), 300_000);
    assert_eq!(deadline_ms_from(Some("999999999999")), 2_147_483_647);
    assert_eq!(deadline_sentence(300_000), "Fetch did not complete within the 300s deadline");
    assert_eq!(deadline_sentence(1_500), "Fetch did not complete within the 1.5s deadline");
    // JavaScript toFixed(1) ties pick the larger digit: 1280 bytes is 1.3KB.
    assert_eq!(byte_size(1279), "1.2KB");
    assert_eq!(byte_size(1280), "1.3KB");
    // A long http(s) target is relayed as a prefix with the withheld count.
    let long = format!("https://example.com/{}", "a".repeat(1_200));
    let shown =
        redirect_result("https://example.com/", 301, "Moved Permanently", &long, "x", false);
    assert!(
        shown.contains(&format!(
            " [\u{2026}{} more characters withheld: too long to relay]",
            utf16_len(&long) - 1_000
        )),
        "{shown}"
    );
    assert!(
        shown.contains("could not be relayed in full"),
        "a truncated target is not relayed: {shown}"
    );
    // A hostname over 255 units gets its own note.
    let host = format!("https://{}/x", "a".repeat(300));
    let shown =
        redirect_result("https://example.com/", 301, "Moved Permanently", &host, "x", false);
    assert!(shown.contains("hostname longer than any DNS name (255 characters)"), "{shown}");
    // A non-http(s) target is withheld outright.
    let shown = redirect_result(
        "https://example.com/",
        301,
        "Moved Permanently",
        "ftp://example.com/x",
        "x",
        false,
    );
    assert!(shown.contains("not a valid http(s) URL"), "{shown}");
    // The caps count UTF-16 units: 1000 astral characters are 2000 units but
    // 1000 chars, so the astral URL is rejected where a byte/char check would
    // admit it.
    let astral = format!("https://example.com/{}", "\u{1F600}".repeat(1_000));
    assert_eq!(utf16_len(&astral), 2_020);
    assert!(!fetchable(&astral), "the 2000-unit cap counts UTF-16");
    let at_cap = format!("https://example.com/{}", "\u{1F600}".repeat(990));
    assert_eq!(utf16_len(&at_cap), 2_000);
    assert!(fetchable(&at_cap));
    // The relay's withheld count is UTF-16 units of the normalized URL: the
    // `URL` round-trip percent-encodes non-ASCII, so 600 astral characters
    // become 7,200 ASCII units before the 1,000-unit cap applies.
    let astral_target = format!("https://other.example/{}", "\u{1F600}".repeat(600));
    let parsed = reqwest::Url::parse(&astral_target).expect("a valid URL");
    let normalized = format!("{}{}", parsed.origin().ascii_serialization(), parsed.path());
    let shown = redirect_result(
        "https://example.com/",
        301,
        "Moved Permanently",
        &astral_target,
        "x",
        false,
    );
    assert!(
        shown.contains(&format!(
            " [\u{2026}{} more characters withheld: too long to relay]",
            utf16_len(&normalized) - 1_000
        )),
        "{shown}"
    );
    // A credentialed Location is displayed without its credentials.
    let shown = redirect_result(
        "https://example.com/",
        301,
        "Moved Permanently",
        "https://user:pass@other.example/x?q=1#frag",
        "x",
        false,
    );
    assert!(shown.contains("https://other.example/x?q=1#frag"), "{shown}");
    assert!(!shown.contains("user:pass"), "{shown}");
    // The persisted name's suffix is six lowercase base-36 characters.
    for _ in 0..16 {
        let suffix = persisted_suffix();
        assert_eq!(suffix.len(), 6, "{suffix}");
        assert!(
            suffix.bytes().all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase()),
            "{suffix}"
        );
    }
}

/// A rule parsed from the reference's `Tool` / `Tool(specifier)` spelling
/// for the predicate tests (the connector's own parser feeds the real gate).
fn rule(entry: &str) -> AllowRule {
    let (tool, specifier) = match entry.find('(') {
        Some(open) if entry.ends_with(')') && open > 0 => {
            let content = &entry[open + 1..entry.len() - 1];
            if content.is_empty() || content == "*" {
                (&entry[..open], None)
            } else {
                (&entry[..open], Some(content.to_owned()))
            }
        }
        _ => (entry, None),
    };
    AllowRule {
        tool: canonical_tool_name(tool).to_owned(),
        specifier,
        source: forge_primitives::permissions::RuleSource::CliArg,
    }
}

#[test]
fn preapproved_rules_honour_the_eval_confinement_and_domain_rules_select_hosts() {
    let docs = json!({"url": "https://docs.python.org/3/", "prompt": "x"});
    assert!(preapproved_allow("WebFetch", &docs, false));
    assert!(!preapproved_allow("WebFetch", &docs, true));
    assert!(!preapproved_allow("WebSearch", &docs, false));
    assert_eq!(input_specifier(&docs), "domain:docs.python.org");
    assert_eq!(input_specifier(&json!({"prompt": "x"})), "input:[object Object]");
    let deny = [rule("WebFetch(domain:docs.python.org)")];
    assert!(domain_rule(&deny, "WebFetch", &docs).is_some());
    assert!(domain_rule(&deny, "WebSearch", &docs).is_none());
    let prompt_rule = [rule("WebFetch(prompt:what*)")];
    assert!(
        hy_rule(
            &prompt_rule,
            "WebFetch",
            &json!({"url": "https://example.com/x", "prompt": "what is it"})
        )
        .is_some()
    );
    assert!(whole_rule(&[rule("WebSearch")], "WebSearch"));
    assert!(!whole_rule(&prompt_rule, "WebFetch"));
}

#[test]
fn content_rules_match_only_their_specifier() {
    let fetch = |url: &str| json!({"url": url, "prompt": "x"});
    let bare = [rule("WebFetch")];
    assert!(web_rule_matches(&bare, "WebFetch", &fetch("https://any.example/")));
    let evil = [rule("WebFetch(domain:evil.com)")];
    assert!(web_rule_matches(&evil, "WebFetch", &fetch("https://evil.com/x")));
    assert!(!web_rule_matches(&evil, "WebFetch", &fetch("https://docs.python.org/3/")));
    // A `*.` domain rule needs at least one label before the suffix.
    let wildcard = [rule("WebFetch(domain:*.example.com)")];
    assert!(web_rule_matches(&wildcard, "WebFetch", &fetch("https://a.example.com/x")));
    assert!(!web_rule_matches(&wildcard, "WebFetch", &fetch("https://example.com/x")));
    // A `*` inside the pattern never crosses a dot.
    let inner = [rule("WebFetch(domain:docs.*.org)")];
    assert!(web_rule_matches(&inner, "WebFetch", &fetch("https://docs.python.org/")));
    assert!(!web_rule_matches(&inner, "WebFetch", &fetch("https://docs.python.sub.org/")));
    // WebSearch's query rules trim both sides and use the plain `*` glob.
    let query = [rule("WebSearch(query: rust*)")];
    assert!(web_rule_matches(&query, "WebSearch", &json!({"query": "  rust language  "})));
    assert!(!web_rule_matches(&query, "WebSearch", &json!({"query": "python"})));
    // The key must name an input field.
    assert!(!web_rule_matches(&query, "WebSearch", &json!({})));
    // The tool-agnostic `hy` applies to any own input field except WebFetch's
    // rule-content field (`url`).
    let prompt_rule = [rule("WebFetch(prompt: what*)")];
    assert!(web_rule_matches(
        &prompt_rule,
        "WebFetch",
        &json!({"url": "https://example.com/x", "prompt": "  what is it  "})
    ));
    // `url` is WebFetch's `ruleContentField`: `hy` skips it (the domain
    // candidate is the tool's own check), so even a matching glob never hits.
    let url_rule = [rule("WebFetch(url:*)")];
    assert!(!web_rule_matches(&url_rule, "WebFetch", &fetch("https://example.com/x")));
    let input_glob = [rule("WebFetch(input:*)")];
    assert!(!web_rule_matches(&input_glob, "WebFetch", &fetch("https://example.com/x")));
    // Keys are trimmed; an empty key or value never matches.
    let spaced_key = [rule("WebFetch( prompt : what*)")];
    assert!(web_rule_matches(
        &spaced_key,
        "WebFetch",
        &json!({"url": "https://example.com/x", "prompt": "what is it"})
    ));
    let empty_key = [rule("WebFetch(:what*)")];
    assert!(!web_rule_matches(
        &empty_key,
        "WebFetch",
        &json!({"url": "https://example.com/x", "prompt": "what is it"})
    ));
    let empty_value = [rule("WebSearch(query:  )")];
    assert!(!web_rule_matches(&empty_value, "WebSearch", &json!({"query": "   "})));
    // `hy`'s `Bn` only stringifies scalars: an array field never matches.
    let domains_rule = [rule("WebSearch(allowed_domains:*)")];
    assert!(!web_rule_matches(
        &domains_rule,
        "WebSearch",
        &json!({"query": "rust", "allowed_domains": ["a.com"]})
    ));
    // The allow side: WebFetch takes whole-tool and `domain:` rules only, and
    // WebSearch takes whole-tool rules only.
    assert!(web_allow_matches(&evil, "WebFetch", &fetch("https://evil.com/x")));
    assert!(!web_allow_matches(
        &prompt_rule,
        "WebFetch",
        &json!({"url": "https://example.com/x", "prompt": "what is it"})
    ));
    let search_allow = [rule("WebSearch(query:rust*)")];
    assert!(!web_allow_matches(&search_allow, "WebSearch", &json!({"query": "rust"})));
    // A bare whole-tool allow still allows both tools.
    assert!(web_allow_matches(&bare, "WebFetch", &fetch("https://any.example/")));
    let search_bare = [rule("WebSearch")];
    assert!(web_allow_matches(&search_bare, "WebSearch", &json!({"query": "anything"})));
}

#[test]
fn the_redirect_note_is_the_agents() {
    let direct = redirect_result("https://a/", 301, "Moved Permanently", "https://b/", "p", false);
    assert!(!direct.contains("untrusted, like page text"), "{direct}");
    let agent = redirect_result("https://a/", 301, "Moved Permanently", "https://b/", "p", true);
    assert!(
        agent.contains("The redirect target is data supplied by the fetched server"),
        "{agent}"
    );
}

#[test]
fn redirects_may_not_leave_an_approved_docs_path() {
    let url = |text: &str| reqwest::Url::parse(text).expect("url");
    // Same host, same approved prefix: followed.
    assert!(redirect_allowed(
        &url("https://github.com/anthropics/claude-code/a"),
        &url("https://github.com/anthropics/claude-code/b")
    ));
    // Leaving the approved prefix on the same host is reported, not followed.
    assert!(!redirect_allowed(
        &url("https://github.com/anthropics/claude-code/a"),
        &url("https://github.com/login?return_to=x")
    ));
    // A host outside the preapproved list follows an ordinary same-origin
    // redirect; a scheme, port, credential or host change does not.
    assert!(redirect_allowed(&url("https://example.com/a"), &url("https://example.com/b")));
    assert!(!redirect_allowed(&url("https://example.com/a"), &url("http://example.com/b")));
    assert!(!redirect_allowed(&url("https://example.com/a"), &url("https://example.com:8443/b")));
    assert!(!redirect_allowed(
        &url("https://example.com/a"),
        &url("https://user:pass@example.com/b")
    ));
    assert!(!redirect_allowed(&url("https://example.com/a"), &url("https://other.com/b")));
    assert!(redirect_allowed(&url("https://www.example.com/a"), &url("https://example.com/b")));
}

#[test]
fn the_cache_stores_pages_with_a_ttl_and_a_size_cap() {
    let page =
        |size: usize, inserted: std::time::Instant, last_used: std::time::Instant| CachedPage {
            bytes: size as u64,
            content: "page".to_owned(),
            content_type: "text/html".to_owned(),
            code: 200,
            code_text: "OK".to_owned(),
            persisted: None,
            size,
            inserted,
            last_used,
        };
    let now = std::time::Instant::now();
    // The TTL is passed explicitly, so an ambient
    // CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS cannot change the test.
    let ttl = FETCH_CACHE_TTL_MS;
    let mut cache = std::collections::HashMap::new();
    cache.insert("live".to_owned(), page(10, now, now));
    assert!(cached_page(&mut cache, "live", ttl).is_some());
    // An entry past the TTL reads as a miss and is dropped.
    let expired = now.checked_sub(std::time::Duration::from_secs(3600)).expect("past instant");
    cache.insert("expired".to_owned(), page(10, expired, expired));
    assert!(cached_page(&mut cache, "expired", ttl).is_none());
    assert!(!cache.contains_key("expired"));
    // The size cap evicts the least-recently-used entry, and a hit moves an
    // entry to the tail: after touching `old`, the newer-inserted `new` is
    // the one evicted.
    let recent = now.checked_sub(std::time::Duration::from_secs(10)).expect("past instant");
    let older = now.checked_sub(std::time::Duration::from_secs(20)).expect("past instant");
    let mut cache = std::collections::HashMap::new();
    cache.insert("old".to_owned(), page(40 * 1024 * 1024, older, older));
    cache.insert("new".to_owned(), page(40 * 1024 * 1024, recent, recent));
    assert!(cached_page(&mut cache, "old", ttl).is_some());
    evict_cache(&mut cache);
    assert!(cache.contains_key("old"));
    assert!(!cache.contains_key("new"));
}

#[test]
fn the_shown_content_type_preserves_the_reference_match() {
    // Case preserved, parameters outside the match, >64 subtype truncated.
    assert_eq!(shown_content_type("Text/HTML; charset=utf-8"), "Text/HTML");
    assert_eq!(shown_content_type("application/pdf"), "application/pdf");
    assert_eq!(
        shown_content_type(&format!("text/{}", "a".repeat(80))),
        format!("text/{}", "a".repeat(64))
    );
    assert_eq!(shown_content_type("garbage"), "unknown content type");
    assert_eq!(shown_content_type(""), "unknown content type");
}

#[test]
fn a_binary_body_persists_with_the_reference_name_and_sentence() {
    // `Hpt`: text-like types are not persisted; everything else is.
    for (content_type, binary) in [
        ("text/html", false),
        ("text/plain; charset=utf-8", false),
        ("application/json", false),
        ("application/vnd.api+json", false),
        ("application/xml", false),
        ("application/atom+xml", false),
        ("application/javascript; charset=utf-8", false),
        ("application/x-www-form-urlencoded", false),
        ("application/pdf", true),
        ("application/octet-stream", true),
        ("image/png", true),
        ("", false),
    ] {
        assert_eq!(is_binary_content_type(content_type), binary, "{content_type}");
    }
    // `A8t`: the extension table.
    assert_eq!(persisted_extension("application/pdf"), "pdf");
    assert_eq!(persisted_extension("image/jpeg; q=1"), "jpg");
    assert_eq!(persisted_extension("application/octet-stream"), "bin");
    // `Dt`: byte sizes.
    assert_eq!(byte_size(500), "500 bytes");
    assert_eq!(byte_size(1024), "1KB");
    assert_eq!(byte_size(1536), "1.5KB");
    assert_eq!(byte_size(1024 * 1024), "1MB");
    assert_eq!(byte_size(1024 * 1024 * 1024), "1GB");
    // `uTe`: the named content type falls back for a malformed value.
    assert_eq!(shown_content_type("application/pdf; q=1"), "application/pdf");
    assert_eq!(shown_content_type("garbage"), "unknown content type");
    // The saved file carries the bytes under the tool-results directory, and
    // the sentence names it; a subagent gets the caller-path wording.
    let dir = std::env::temp_dir().join(format!("hp-webfetch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let body = [0u8, 1, 2, 250, 251, 252];
    let saved = write_persisted(&dir, "application/pdf", &body).expect("saved");
    assert!(
        std::path::Path::new(&saved.0).extension().is_some_and(|extension| extension == "pdf"),
        "{}",
        saved.0
    );
    assert_eq!(std::fs::read(&saved.0).expect("bytes"), body);
    let sentence = binary_suffix(Some(&saved), "application/pdf", false);
    assert!(
        sentence.starts_with("\n\n[Binary content (application/pdf, 6 bytes) also saved to "),
        "{sentence}"
    );
    let subagent = binary_suffix(Some(&saved), "application/pdf", true);
    assert!(subagent.contains("was saved to a local file for the caller"), "{subagent}");
    assert!(!subagent.contains(&saved.0), "{subagent}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A mock host for the web tools: canned API answers, recorded requests and
/// no network.
struct MockWebHost {
    env: std::collections::HashMap<String, String>,
    settings_env: std::collections::HashMap<String, String>,
    month: String,
    session_id: String,
    requests: Mutex<Vec<Value>>,
    usages: Mutex<Vec<Value>>,
    stream_content: Vec<Value>,
    stream_usage: Option<Value>,
    skip_preflight: bool,
    output_config: Value,
    search_calls: std::sync::atomic::AtomicU64,
    json_string_override: Option<fn(&Value) -> String>,
}

impl MockWebHost {
    fn new() -> Self {
        Self {
            env: std::collections::HashMap::new(),
            settings_env: std::collections::HashMap::new(),
            month: "December 2026".to_owned(),
            session_id: "session-id".to_owned(),
            requests: Mutex::new(Vec::new()),
            usages: Mutex::new(Vec::new()),
            stream_content: Vec::new(),
            stream_usage: None,
            skip_preflight: true,
            output_config: Value::Null,
            search_calls: std::sync::atomic::AtomicU64::new(0),
            json_string_override: None,
        }
    }
}

#[async_trait::async_trait]
impl WebHost for MockWebHost {
    fn fetch_client(
        &self,
        _target: &url::Url,
        _timeout: Duration,
    ) -> Result<reqwest::Client, String> {
        Err("the mock host makes no HTTP requests".to_owned())
    }

    fn certificate_text_code(&self, _text: &str) -> Option<&'static str> {
        None
    }

    async fn stream_messages(
        &self,
        request: &Value,
    ) -> Result<(Vec<Value>, Option<Value>), String> {
        self.requests.lock().expect("the mock request log").push(request.clone());
        Ok((self.stream_content.clone(), self.stream_usage.clone()))
    }

    fn sdk_identity(&self) -> &'static str {
        "You are Forge, an AI coding agent."
    }

    fn model_wire(&self) -> &'static str {
        "claude-test-model"
    }

    fn max_output_tokens(&self) -> u64 {
        4096
    }

    fn session_output_config(&self) -> Value {
        self.output_config.clone()
    }

    fn is_agent_fetch(&self) -> bool {
        false
    }

    fn record_auxiliary_usage(&self, usage: &Value) {
        self.usages.lock().expect("the mock usage log").push(usage.clone());
    }

    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn skip_web_fetch_preflight(&self) -> bool {
        self.skip_preflight
    }

    fn env_value(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }

    fn settings_env_value(&self, name: &str) -> Option<String> {
        self.settings_env.get(name).cloned()
    }

    fn current_month(&self) -> String {
        self.month.clone()
    }

    fn json_string(&self, value: &Value) -> String {
        match self.json_string_override {
            Some(formatter) => formatter(value),
            None => serde_json::to_string(value).unwrap_or_default(),
        }
    }

    fn next_web_search_call(&self) -> u64 {
        self.search_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    fn tool_results_dir(&self) -> Option<PathBuf> {
        None
    }
}

#[test]
fn web_tool_descriptions_carry_the_live_month_and_cache_ttl() {
    let host = MockWebHost::new();
    let advertised = tools(&host);
    assert_eq!(
        advertised.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        vec!["WebFetch", "WebSearch"]
    );
    let search = &advertised[1];
    assert!(
        search.description.contains("The current month is December 2026 \u{2014} use this"),
        "{}",
        search.description
    );
    assert!(!search.description.contains("November 2026"));
    assert_eq!(search.input_schema["properties"]["query"]["minLength"], 2);

    let mut host = MockWebHost::new();
    host.settings_env.insert("CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS".to_owned(), "1".to_owned());
    let fetch_tool = web_fetch_tool(&host);
    assert!(
        fetch_tool.description.contains("Responses are cached for 1 minute per URL."),
        "{}",
        fetch_tool.description
    );
    assert_eq!(fetch_tool.input_schema["required"], json!(["url", "prompt"]));
}

#[test]
fn the_webfetch_description_reads_the_settings_env_not_the_process_env() {
    let mut host = MockWebHost::new();
    host.settings_env.insert("CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS".to_owned(), "2".to_owned());
    host.env.insert("CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS".to_owned(), "90000".to_owned());
    let fetch_tool = web_fetch_tool(&host);
    assert!(
        fetch_tool.description.contains("Responses are cached for 1 minute per URL."),
        "{}",
        fetch_tool.description
    );
    assert!(!fetch_tool.description.contains("2 minutes"), "{}", fetch_tool.description);
    // The runtime TTL still reads the process environment.
    assert_eq!(cache_ttl_ms(&host), 90_000);
    // A process-environment value alone does not retime the description.
    let mut process_only = MockWebHost::new();
    process_only.env.insert("CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS".to_owned(), "90000".to_owned());
    let fetch_tool = web_fetch_tool(&process_only);
    assert!(
        fetch_tool.description.contains("Responses are cached for 15 minutes per URL."),
        "{}",
        fetch_tool.description
    );
}

/// The description reads `CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS` as milliseconds
/// through the int accessor (`min: 1`, digits only) and renders
/// `Math.max(1, Math.round(ms / 60000))` minutes, singular for 1.
#[test]
fn the_webfetch_description_renders_milliseconds_as_rounded_minutes() {
    let mut host = MockWebHost::new();
    for (value, line) in [
        ("1", "1 minute"),
        ("2", "1 minute"),
        ("1000", "1 minute"),
        ("29999", "1 minute"),
        ("30000", "1 minute"),
        ("60000", "1 minute"),
        ("89999", "1 minute"),
        ("90000", "2 minutes"),
        ("900000", "15 minutes"),
        ("0", "15 minutes"),
        ("-60000", "15 minutes"),
        ("1.5", "15 minutes"),
        (" 60000 ", "1 minute"),
        ("+60000", "1 minute"),
        ("0060000", "1 minute"),
        ("60000abc", "15 minutes"),
        ("1e5", "15 minutes"),
        ("0x10000", "15 minutes"),
        ("Infinity", "15 minutes"),
        ("\u{85}60000", "15 minutes"),
        ("\u{a0}60000", "1 minute"),
        ("\u{feff}60000", "1 minute"),
        ("999999999999999999999", "16666666666666666 minutes"),
    ] {
        host.settings_env.insert("CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS".to_owned(), value.to_owned());
        let description = web_fetch_tool(&host).description;
        let expected = format!("Responses are cached for {line} per URL.");
        assert!(description.contains(&expected), "{value:?}: {description}");
    }
}

#[tokio::test]
async fn fetch_reports_pre_transport_failures_from_the_moved_checks() {
    let host = MockWebHost::new();
    let outcome = fetch(&host, &json!({"url": "http://localhost/x", "prompt": "what"})).await;
    assert_eq!(
        outcome_text(&outcome),
        "WebFetch cannot fetch localhost or other hostnames without a dot. To reach a local server, use Bash with curl instead."
    );
    let outcome = fetch(&host, &json!({"url": "not a url", "prompt": "what"})).await;
    assert_eq!(outcome_text(&outcome), "Invalid URL");
    let outcome = fetch(&host, &json!({"url": "ftp://example.com/x", "prompt": "what"})).await;
    assert_eq!(outcome_text(&outcome), "Unsupported protocol ftp:");
    let NativeOutcome::Answered(result) = outcome else {
        panic!("a failed fetch answers an error result");
    };
    assert!(result.is_error);
    assert_eq!(result.tool_use_result, None);
}

fn outcome_text(outcome: &NativeOutcome) -> String {
    match outcome {
        NativeOutcome::Answered(result) => result.text(),
        other @ (NativeOutcome::Invalid(_) | NativeOutcome::Interrupted { .. }) => {
            panic!("a tool answer, got {other:?}")
        }
    }
}

#[tokio::test]
async fn search_maps_the_nested_request_and_result_through_the_host() {
    let mut host = MockWebHost::new();
    host.output_config = json!({"effort": "low"});
    host.stream_usage = Some(json!({"input_tokens": 5}));
    host.stream_content = vec![
        json!({"type": "server_tool_use"}),
        json!({
            "type": "web_search_tool_result",
            "tool_use_id": "t",
            "content": [{"title": "T", "url": "https://e.com"}],
        }),
        json!({"type": "text", "text": "answer"}),
    ];
    let input = json!({"query": "rust", "allowed_domains": ["docs.rs"]});
    let outcome = search(&host, &input).await;
    let NativeOutcome::Answered(result) = outcome else {
        panic!("search answers a result, got {outcome:?}");
    };
    assert!(!result.is_error);
    assert!(result.text().contains("Web search results for query: \"rust\""));
    assert!(result.text().contains("Links: [{\"title\":\"T\",\"url\":\"https://e.com\"}]"));
    assert!(result.text().contains("REMINDER: You MUST include the sources"));
    let data = result.tool_use_result.expect("the structured search result");
    assert_eq!(data["searchCount"], 1);
    assert_eq!(data["query"], "rust");
    {
        let requests = host.requests.lock().expect("the mock request log");
        let request = requests.last().expect("the nested search request");
        assert_eq!(request["model"], "claude-test-model");
        assert_eq!(request["max_tokens"], 4096);
        assert_eq!(request["stream"], true);
        assert_eq!(request["tool_choice"], json!({"type": "auto"}));
        assert_eq!(request["tools"][0]["allowed_domains"], json!(["docs.rs"]));
        assert_eq!(request["output_config"], json!({"effort": "low"}));
        assert_eq!(request["system"][0]["text"], "You are Forge, an AI coding agent.");
    }
    let usages = host.usages.lock().expect("the mock usage log").clone();
    assert_eq!(usages, vec![json!({"input_tokens": 5})]);

    host.env.insert("CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION".to_owned(), "0".to_owned());
    let outcome = search(&host, &input).await;
    assert!(outcome_text(&outcome).contains("this session has used its web search budget"));
}

#[tokio::test]
async fn web_search_call_counts_are_per_host() {
    let input = json!({"query": "rust"});
    let mut host_a = MockWebHost::new();
    host_a.env.insert("CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION".to_owned(), "1".to_owned());
    // The mock streams no content, so neither call touches the network.
    let first = search(&host_a, &input).await;
    assert!(!outcome_text(&first).contains("web search budget"), "{}", outcome_text(&first));
    let second = search(&host_a, &input).await;
    assert!(
        outcome_text(&second).contains("this session has used its web search budget"),
        "{}",
        outcome_text(&second)
    );
    // A fresh host carries its own counter: another host's exhausted budget
    // does not block its first search.
    let mut host_b = MockWebHost::new();
    host_b.env.insert("CLAUDE_CODE_MAX_WEB_SEARCHES_PER_SESSION".to_owned(), "1".to_owned());
    let fresh = search(&host_b, &input).await;
    assert!(!outcome_text(&fresh).contains("web search budget"), "{}", outcome_text(&fresh));
}

#[test]
fn web_search_results_omit_absent_tool_use_ids_and_keep_explicit_nulls() {
    let content = vec![json!({
        "type": "web_search_tool_result",
        "content": [{"title": "T", "url": "https://e.com"}],
    })];
    let built = search_results(&content, "q", 0.0).expect("valid search result");
    let entry = built["results"][0].as_object().expect("a result entry");
    assert!(!entry.contains_key("tool_use_id"), "{built}");
    assert_eq!(entry["content"], json!([{"title": "T", "url": "https://e.com"}]));
    let explicit = vec![json!({
        "type": "web_search_tool_result",
        "tool_use_id": null,
        "content": [],
    })];
    let built = search_results(&explicit, "q", 0.0).expect("valid search result");
    assert_eq!(built["results"][0]["tool_use_id"], Value::Null);
    assert_eq!(built["results"][0]["content"], json!([]));
}

#[tokio::test]
async fn a_null_outer_search_block_throws_the_reference_sentence() {
    let mut host = MockWebHost::new();
    host.stream_content = vec![json!({"type": "text", "text": "answer"}), Value::Null];
    let outcome = search(&host, &json!({"query": "q"})).await;
    let NativeOutcome::Answered(result) = outcome else {
        panic!("a thrown result shape answers a failed result, got {outcome:?}");
    };
    assert!(result.is_error);
    assert_eq!(result.text(), "null is not an object (evaluating 'T.type')");
    assert_eq!(result.tool_use_result, None);
}
