//! The turndown corpus, measured on the reference's own bundle
//! (`chunk-34se82wk.js`, turndown with `remove(["style","script","noscript",
//! "iframe"])`) on 2026-11-22.

use super::*;

const CORPUS: &[(&str, &str, &str)] = &[
    (
        "headings",
        "<h1>One</h1><h2>Two</h2><h3>Three</h3><h4>Four</h4><h5>Five</h5><h6>Six</h6>",
        "One\n===\n\nTwo\n---\n\n### Three\n\n#### Four\n\n##### Five\n\n###### Six",
    ),
    ("paragraph", "<p>First</p><p>Second</p>", "First\n\nSecond"),
    ("breaks", "a<br>b<br/>c", "a  \nb  \nc"),
    ("unordered", "<ul><li>a</li><li>b</li></ul>", "*   a\n*   b"),
    (
        "nested",
        "<ul><li>a<ul><li>b</li><li>c</li></ul></li><li>d</li></ul>",
        "*   a\n    *   b\n    *   c\n*   d",
    ),
    (
        "ordered",
        "<ol><li>one</li><li>two</li></ol><ol start=\"3\"><li>three</li><li>four</li></ol>",
        "1.  one\n2.  two\n\n3.  three\n4.  four",
    ),
    (
        "list_paragraph",
        "<ul><li><p>para one</p><p>para two</p></li></ul>",
        "*   para one\n    \n    para two",
    ),
    (
        "blockquote",
        "<blockquote><p>quoted</p><blockquote>inner</blockquote></blockquote>",
        "> quoted\n> \n> > inner",
    ),
    (
        "codeblock",
        "<pre><code class=\"language-js\">let a = 1;\nlet b = 2;</code></pre>",
        "    let a = 1;\n    let b = 2;",
    ),
    ("codeblock_plain", "<pre><code>x\ny</code></pre>", "    x\n    y"),
    (
        "inline_code",
        "<p>Use <code>a ` b</code> and <code>`tick`</code>.</p>",
        "Use ``a ` b`` and `` `tick` ``.",
    ),
    // Inline code is arbitrary Unicode; the rule must never slice bytes.
    ("inline_code_unicode_1", "<code>aé</code>", "`aé`"),
    ("inline_code_unicode_2", "<code>\u{2014}</code>", "`\u{2014}`"),
    ("inline_code_unicode_3", "<code>xα</code>", "`xα`"),
    // The fence grows only while it exactly equals one of the content's
    // backtick runs.
    ("inline_code_ticks", "<code>a``b</code>", "`a``b`"),
    ("inline_code_triple", "<code>```</code>", "` ``` `"),
    ("inline_code_leading_tick", "<code>`a</code>", "`` `a ``"),
    ("inline_code_spaces", "<code> a </code>", "`a`"),
    ("inline_code_newline", "<code>a\nb</code>", "`a b`"),
    ("inline_code_blank", "<code>  </code>", ""),
    (
        "links",
        "<p><a href=\"/x\">link</a> <a href=\"https://e.com/a(b)\" title=\"T &quot;q&quot;\">titled</a></p>",
        "[link](/x) [titled](https://e.com/a\\(b\\) \"T \\\"q\\\"\")",
    ),
    ("no_href_anchor", "<p><a name=\"x\">anchor</a></p>", "anchor"),
    ("images", "<p><img src=\"i.png\" alt=\"pic\"><img alt=\"no src\"></p>", "![pic](i.png)"),
    ("hr", "<p>a</p><hr><p>b</p>", "a\n\n* * *\n\nb"),
    (
        "emphasis",
        "<p><strong>bold</strong> <em>italic</em> <b>b</b> <i>i</i> <strong> </strong><em></em></p>",
        "**bold** _italic_ **b** _i_",
    ),
    (
        "entities",
        "<p>&amp; &lt; &gt; &quot; &apos; &nbsp; &#169; &#x1F600;</p>",
        "& < > \" ' \u{a0} © 😀",
    ),
    ("whitespace", "<p>  a   b \n c  </p><p>\n\n</p><div>  </div>", "a b c"),
    (
        "scripts",
        "<p>keep</p><script>drop()</script><style>.x{}</style><noscript>no</noscript><iframe src=\"x\"></iframe><p>after</p>",
        "keep\n\nafter",
    ),
    (
        "table",
        "<table><thead><tr><th>H</th><th>J</th></tr></thead><tbody><tr><td>a</td><td>b</td></tr></tbody></table>",
        "H\n\nJ\n\na\n\nb",
    ),
    (
        "malformed",
        "<p>one<p>two<div>three</div><b>bold<i>both</b>italic</i>",
        "one\n\ntwo\n\nthree\n\n**bold_both_**_italic_",
    ),
    ("unclosed", "<div><p>a<div>b", "a\n\nb"),
    ("comments", "<p>a<!-- comment -->b</p>", "ab"),
    ("code_blank", "<pre><code>\n  x\n\n  y\n</code></pre>", "    \n      x\n    \n      y"),
    (
        "escape_text",
        "<p>*star* _under_ [brack] back\\\\slash #hash -dash +plus ~~~tick =eq 1. num &gt;quote</p>",
        "\\*star\\* \\_under\\_ \\[brack\\] back\\\\\\\\slash #hash -dash +plus ~~~tick =eq 1. num >quote",
    ),
    (
        "escape_lines",
        "<p># heading-ish\n- dash\n+ plus\n1. one\n= eq\n&gt; quote</p>",
        "\\# heading-ish - dash + plus 1. one = eq > quote",
    ),
    ("attributes_text", "<p title=\"x\">text</p>", "text"),
    ("svg", "<p>a</p><svg><text>svg text</text></svg><p>b</p>", "a\n\nsvg text\n\nb"),
    ("nested_li_block", "<ul><li>a<blockquote>q</blockquote></li></ul>", "*   a\n    \n    > q"),
    ("heading_inline", "<h2>a <em>b</em></h2>", "a _b_\n-----"),
    ("pre_no_code", "<pre>raw text</pre>", "raw text"),
    ("empty", "", ""),
    ("text_only", "plain text", "plain text"),
    ("mixed_blank", "<div><span> </span></div><p>a</p>", "a"),
    ("a_block", "<a href=\"/x\"><div>block</div></a>", "[\n\nblock\n\n](/x)"),
    ("select", "<select><option>one</option><option>two</option></select>", "onetwo"),
    ("details", "<details><summary>sum</summary>body</details>", "sumbody"),
    ("dl", "<dl><dt>term</dt><dd>def</dd></dl>", "term\n\ndef"),
    (
        "html_wrapper",
        "<!doctype html><html><head><title>T</title></head><body><p>body</p></body></html>",
        "T\n\nbody",
    ),
    ("fullwidth", "<p>＜tag＞ ＡＢＣ</p>", "＜tag＞ ＡＢＣ"),
];

/// The ordered-list rule's numbering: element children only (a text node
/// between items does not shift the count) and the reference's
/// `Number(start)` parse (hex, exponent, fraction).
#[test]
fn ordered_lists_number_elements_and_parse_js_starts() {
    let text_node = turndown("<ol><li>a</li>x<li>b</li></ol>").expect("the wrapped root");
    assert!(text_node.contains("1.  a"), "{text_node}");
    assert!(text_node.contains("2.  b"), "the second element child is item two: {text_node}");
    assert!(!text_node.contains("3.  b"), "{text_node}");
    for (start, marker) in [
        ("0x10", "16.  a"),
        ("1e2", "100.  a"),
        ("3.5", "3.5.  a"),
        // JS truthiness: a blank attribute is truthy and Number(" ") is 0.
        (" ", "0.  a"),
        // Number("abc") is NaN, and the marker spells it out.
        ("abc", "NaN.  a"),
        // JS Number("inf") is NaN (`Infinity` is the spelled-out form).
        ("inf", "NaN.  a"),
        ("Infinity", "Infinity.  a"),
        // A sign inside a radix literal is NaN.
        ("0x+10", "NaN.  a"),
    ] {
        let list =
            turndown(&format!("<ol start=\"{start}\"><li>a</li></ol>")).expect("the wrapped root");
        assert!(list.contains(marker), "{start}: {list}");
    }
}

/// A page with thousands of nested block elements must convert without
/// growing the stack. Every `<div>` is a block, so the text joins through
/// each level and the trailing newlines strip at the top; the 10,000-deep
/// case overflowed a 2 MiB worker stack when the DOM walk recursed.
#[test]
fn deeply_nested_elements_convert_without_a_stack_overflow() {
    assert_eq!(turndown("<div>hello</div>").as_deref(), Some("hello"));
    let depth = 10_000;
    let html = format!("{}hello{}", "<div>".repeat(depth), "</div>".repeat(depth));
    assert_eq!(turndown(&html).as_deref(), Some("hello"));
}

/// The reference's inlineLink filter tests `getAttribute("href")` for JS
/// truthiness: an empty href string is falsy, so the anchor falls to the
/// default rule and renders plain text, while a whitespace href stays truthy.
#[test]
fn an_empty_anchor_href_falls_to_plain_text() {
    assert_eq!(
        turndown(r#"<p><a href="">empty</a> <a href="/x" title="  ">sp</a></p>"#).as_deref(),
        Some(r#"empty [sp](/x "  ")"#)
    );
    assert_eq!(turndown(r#"<p><a href=" ">sp</a></p>"#).as_deref(), Some("[sp]( )"));
}

/// ECMAScript's whitespace set keeps U+0085 (NEL), which Rust's Unicode
/// `is_whitespace` includes: a paragraph holding only U+0085 is not blank.
#[test]
fn a_paragraph_of_u_0085_only_is_not_blank() {
    assert_eq!(turndown("<p>\u{0085}</p>").as_deref(), Some("\u{0085}"));
}

/// The reference's inlineLink filter compares `nodeName === "A"`: only an
/// HTML element carries the uppercased name, so an anchor inside SVG or
/// MathML foreign content renders as plain text while an anchor inside an
/// HTML integration point (`foreignObject`) stays a link. The SVG
/// style/script removal matches on the lowercased name and still fires.
#[test]
fn foreign_content_anchors_render_as_plain_text() {
    assert_eq!(turndown(r#"<svg><a href="/x">t</a></svg>"#).as_deref(), Some("t"));
    assert_eq!(turndown(r#"<math><a href="/x">t</a></math>"#).as_deref(), Some("t"));
    assert_eq!(
        turndown(r#"<svg><foreignObject><a href="/x">t</a></foreignObject></svg>"#).as_deref(),
        Some("[t](/x)")
    );
    assert_eq!(turndown(r"<svg><style>s</style><text>t</text></svg>").as_deref(), Some("t"));
    assert_eq!(turndown(r"<svg><script>s</script><text>t</text></svg>").as_deref(), Some("t"));
}

/// The reference's block, void and blank-exempt checks compare `nodeName`
/// case-sensitively against uppercase tag lists, and only HTML-namespace
/// elements carry the uppercase name. A foreign block tag (SVG `<audio>`)
/// stays inline, and a foreign void tag (SVG `<input>`) does not reset the
/// whitespace collapse's after-void state.
#[test]
fn foreign_content_block_and_void_tags_keep_their_own_treatment() {
    assert_eq!(turndown(r"<svg><audio>a</audio><text>b</text></svg>").as_deref(), Some("ab"));
    assert_eq!(turndown(r"<svg><input> x</svg>").as_deref(), Some("x"));
    // HTML-namespace controls keep the block and void treatment.
    assert_eq!(turndown("<audio>a</audio><div>d</div>").as_deref(), Some("a\n\nd"));
    assert_eq!(turndown("<p><input> x</p>").as_deref(), Some(" x"));
}

/// The reference's blank check looks up descendants through
/// `getElementsByTagName` with uppercase tag lists: an HTML context node
/// matches its HTML-namespace descendants only, and a foreign context node
/// matches nothing. A foreign void or blank-exempt descendant therefore does
/// not rescue a blank ancestor, and a foreign ancestor ignores HTML
/// descendants inside an integration point.
#[test]
fn foreign_content_void_and_blank_exempt_descendants_do_not_rescue_a_blank_node() {
    assert_eq!(turndown("<ul><li><svg><input></svg></li></ul>").as_deref(), Some(""));
    assert_eq!(turndown("<ul><li><svg><audio></audio> </svg></li></ul>").as_deref(), Some(""));
    assert_eq!(
        turndown("<svg><foreignObject><br></br> </foreignObject></svg>tail").as_deref(),
        Some("tail")
    );
    assert_eq!(turndown("<svg><foreignObject><hr></foreignObject></svg>").as_deref(), Some(""));
    assert_eq!(turndown("<math><mtext><hr></mtext></math>").as_deref(), Some(""));
    // HTML-namespace descendants still keep their ancestors non-blank.
    assert_eq!(turndown("<ul><li><br></li></ul>").as_deref(), Some("*"));
    assert_eq!(turndown("<ul><li><hr></li></ul>").as_deref(), Some("*   * * *"));
}

/// A frameset-first page makes the HTML parser replace the body and detach
/// the `turndown-root` wrapper, so the root lookup finds nothing and the
/// conversion reports no result; content before a frameset leaves the
/// wrapper in place and a lone `<frame>` is ignored.
#[test]
fn a_detached_root_reports_no_conversion() {
    assert_eq!(turndown(r#"<frameset><frame src="x"></frameset><p>after</p>"#), None);
    assert_eq!(turndown("<frameset></frameset>"), None);
    assert_eq!(turndown(r"<frameset><p>x</p></frameset>"), None);
    assert_eq!(turndown(r#"<frameset cols="1"><frame src="x"></frameset>"#), None);
    assert_eq!(turndown(r#"<html><head></head><frameset><frame src="x"></frameset></html>"#), None);
    assert_eq!(turndown("<frameset><noframes>nf</noframes></frameset>"), None);
    assert_eq!(
        turndown(r#"<p>before</p><frameset><frame src="x"></frameset>"#).as_deref(),
        Some("before")
    );
    assert_eq!(turndown(r#"<frame src="x"><p>after</p>"#).as_deref(), Some("after"));
}

#[test]
fn the_measured_turndown_corpus_matches_the_reference() {
    // A dropped case must not shrink the corpus silently.
    assert_eq!(CORPUS.len(), 49);
    let mut failures = Vec::new();
    for (name, html, expected) in CORPUS {
        let actual = turndown(html);
        if actual.as_deref() != Some(*expected) {
            failures.push(format!("{name}:\n  expected {expected:?}\n  actual   {actual:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} corpus case(s) diverged:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
