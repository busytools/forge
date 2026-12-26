//! `Byt`: the reference's turndown conversion, ported rule for rule.
//!
//! Turndown parses the fragment into a DOM through domino, collapses
//! whitespace, then reduces the tree through its rule table. The port uses
//! `html5ever`'s parser and mirrors turndown's traversal, whitespace,
//! flanking and escaping rules; the measured corpus in the tests pins the
//! outputs against the reference.

use std::rc::Rc;

use html5ever::tendril::TendrilSink;
use html5ever::{ParseOpts, parse_document};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use regex::Regex;

use crate::native::js::{is_js_space, js_trim};

/// Turndown's block-level tag set.
const BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "audio",
    "blockquote",
    "body",
    "canvas",
    "center",
    "dd",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "html",
    "isindex",
    "li",
    "main",
    "menu",
    "nav",
    "noframes",
    "noscript",
    "ol",
    "output",
    "p",
    "pre",
    "section",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

/// Turndown's void tag set.
const VOID_TAGS: &[&str] = &[
    "area", "base", "br", "col", "command", "embed", "hr", "img", "input", "keygen", "link",
    "meta", "param", "source", "track", "wbr",
];

/// Tags that keep a whitespace-only node from being blank.
const BLANK_EXEMPT: &[&str] =
    &["a", "table", "thead", "tbody", "tfoot", "th", "td", "iframe", "script", "audio", "video"];

/// The instance's `remove` list, in the order `remove` unshifts them.
const REMOVED_TAGS: &[&str] = &["iframe", "noscript", "script", "style"];

/// `wa`'s defaults for the options this instance uses.
const HR: &str = "* * *";
const BULLET: &str = "*";
const EM: &str = "_";
const STRONG: &str = "**";
const BR: &str = "  ";

/// Parses the wrapped fragment. The `RcDom` must outlive the conversion:
/// rcdom's `Drop` empties every node's children, so a detached subtree would
/// lose its contents.
fn parse(html: &str) -> RcDom {
    let wrapped = format!("<x-turndown id=\"turndown-root\">{html}</x-turndown>");
    parse_document(RcDom::default(), ParseOpts::default()).from_utf8().one(wrapped.as_bytes())
}

fn find_by_id(node: &Handle, id: &str) -> Option<Handle> {
    let mut stack: Vec<Handle> = vec![node.clone()];
    while let Some(current) = stack.pop() {
        let matches_id = match &current.data {
            NodeData::Element { attrs, .. } => attrs
                .borrow()
                .iter()
                .any(|attribute| &*attribute.name.local == "id" && attribute.value.as_ref() == id),
            _ => false,
        };
        if matches_id {
            return Some(current);
        }
        let children = current.children.borrow();
        stack.extend(children.iter().rev().cloned());
    }
    None
}

/// JavaScript's `Number(string)`: whitespace-trimmed, with the 0x/0o/0b
/// literals and the infinities; anything else unparseable is NaN (the
/// reference's rule renders it as `NaN.  `).
#[allow(clippy::cast_precision_loss, reason = "JavaScript's Number(u64) is an f64 by definition")]
fn js_number(value: &str) -> f64 {
    let trimmed = value.trim_matches(crate::native::js::is_js_space);
    if trimmed.is_empty() {
        return 0.0;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Rust's radix parser accepts a leading sign the JS literal does not
    // (`Number("0x+10")` is NaN); the digit run must be unsigned.
    let radix = |digits: &str, base: u32| {
        if digits.starts_with('+') || digits.starts_with('-') {
            return f64::NAN;
        }
        u64::from_str_radix(digits, base).map_or(f64::NAN, |value| value as f64)
    };
    if let Some(hex) = lower.strip_prefix("0x") {
        return radix(hex, 16);
    }
    if let Some(octal) = lower.strip_prefix("0o") {
        return radix(octal, 8);
    }
    if let Some(binary) = lower.strip_prefix("0b") {
        return radix(binary, 2);
    }
    match lower.as_str() {
        "infinity" | "+infinity" => f64::INFINITY,
        "-infinity" => f64::NEG_INFINITY,
        _ => js_decimal(trimmed).unwrap_or(f64::NAN),
    }
}

/// Rust's `f64` parser also accepts `inf`, `+inf`, `-inf` and case variants
/// that JavaScript's `Number` reads as NaN; this accepts only the JS decimal
/// grammar (optional sign, digits with an optional fraction, an optional
/// exponent).
fn js_decimal(value: &str) -> Option<f64> {
    let bytes = value.as_bytes();
    let mut at = 0;
    if at < bytes.len() && (bytes[at] == b'+' || bytes[at] == b'-') {
        at += 1;
    }
    let integer_start = at;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
    }
    let integer_digits = at - integer_start;
    let mut fraction_digits = 0;
    if at < bytes.len() && bytes[at] == b'.' {
        at += 1;
        let fraction_start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        fraction_digits = at - fraction_start;
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return None;
    }
    if at < bytes.len() && (bytes[at] == b'e' || bytes[at] == b'E') {
        at += 1;
        if at < bytes.len() && (bytes[at] == b'+' || bytes[at] == b'-') {
            at += 1;
        }
        let exponent_start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        if at == exponent_start {
            return None;
        }
    }
    if at != bytes.len() {
        return None;
    }
    value.parse::<f64>().ok()
}

fn tag(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Element { name, .. } => Some(name.local.to_string().to_ascii_lowercase()),
        _ => None,
    }
}

/// The DOM's `nodeName` check for rules that compare it directly: only an
/// HTML element carries the uppercased name, while a foreign element (SVG,
/// MathML) keeps its lowercase local name.
fn is_html_element(node: &Handle) -> bool {
    matches!(&node.data, NodeData::Element { name, .. } if name.ns == html5ever::ns!(html))
}

/// Membership in the reference's uppercase `nodeName` lists: only an HTML
/// element carries the uppercased name, so a foreign element never matches.
fn is_html_tag(node: &Handle, tags: &[&str]) -> bool {
    is_html_element(node) && tag(node).is_some_and(|name| tags.contains(&name.as_str()))
}

fn attribute(node: &Handle, name: &str) -> Option<String> {
    let NodeData::Element { attrs, .. } = &node.data else {
        return None;
    };
    attrs
        .borrow()
        .iter()
        .find(|attribute| &*attribute.name.local == name)
        .map(|attribute| attribute.value.to_string())
}

fn parent(node: &Handle) -> Option<Handle> {
    node.parent.take().and_then(|weak| weak.upgrade()).inspect(|upgraded| {
        node.parent.set(Some(Rc::downgrade(upgraded)));
    })
}

fn siblings(node: &Handle) -> (Option<Handle>, Option<Handle>) {
    let Some(parent) = parent(node) else {
        return (None, None);
    };
    let children = parent.children.borrow();
    let Some(at) = children.iter().position(|child| Rc::ptr_eq(child, node)) else {
        return (None, None);
    };
    (at.checked_sub(1).map(|index| children[index].clone()), children.get(at + 1).cloned())
}

fn previous_sibling(node: &Handle) -> Option<Handle> {
    siblings(node).0
}

fn next_sibling(node: &Handle) -> Option<Handle> {
    siblings(node).1
}

fn first_child(node: &Handle) -> Option<Handle> {
    node.children.borrow().first().cloned()
}

fn text_data(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Text { contents } => Some(contents.borrow().to_string()),
        _ => None,
    }
}

fn set_text_data(node: &Handle, text: String) {
    if let NodeData::Text { contents } = &node.data {
        *contents.borrow_mut() = text.into();
    }
}

fn is_text(node: &Handle) -> bool {
    matches!(&node.data, NodeData::Text { .. })
}

fn text_content(node: &Handle) -> String {
    let mut out = String::new();
    collect_text(node, &mut out);
    out
}

fn collect_text(node: &Handle, out: &mut String) {
    let mut stack: Vec<Handle> = vec![node.clone()];
    while let Some(current) = stack.pop() {
        if let NodeData::Text { contents } = &current.data {
            out.push_str(&contents.borrow());
            continue;
        }
        let children = current.children.borrow();
        stack.extend(children.iter().rev().cloned());
    }
}

/// The reference's `getElementsByTagName` lookup over the uppercase tag
/// lists: an HTML context node matches its HTML-namespace descendants only,
/// and a foreign context node matches nothing. Callers pass only an HTML
/// node, so each candidate descendant must be an HTML element.
fn has_descendant_in(node: &Handle, tags: &[&str]) -> bool {
    let mut stack: Vec<Handle> = node.children.borrow().iter().rev().cloned().collect();
    while let Some(current) = stack.pop() {
        if is_html_tag(&current, tags) {
            return true;
        }
        let children = current.children.borrow();
        stack.extend(children.iter().rev().cloned());
    }
    false
}

fn is_block(node: &Handle) -> bool {
    is_html_tag(node, BLOCK_TAGS)
}

fn is_void(node: &Handle) -> bool {
    is_html_tag(node, VOID_TAGS)
}

fn is_pre(node: &Handle) -> bool {
    tag(node).as_deref() == Some("pre")
}

fn is_code(node: &Handle) -> bool {
    if tag(node).as_deref() == Some("code") {
        return true;
    }
    let mut current = parent(node);
    while let Some(ancestor) = current {
        if tag(&ancestor).as_deref() == Some("code") {
            return true;
        }
        current = parent(&ancestor);
    }
    false
}

fn is_blank(node: &Handle) -> bool {
    !is_void(node)
        && !is_html_tag(node, BLANK_EXEMPT)
        && js_trim(&text_content(node)).is_empty()
        // A foreign context node's `getElementsByTagName` matches nothing.
        && (!is_html_element(node)
            || (!has_descendant_in(node, VOID_TAGS)
                && !has_descendant_in(node, BLANK_EXEMPT)))
}

/// A text node's leading and trailing whitespace split like `Kf`.
struct Flanking {
    leading: String,
    leading_ascii: String,
    leading_non_ascii: String,
    trailing: String,
    trailing_non_ascii: String,
    trailing_ascii: String,
}

fn flanking_parts(text: &str) -> Flanking {
    let chars: Vec<char> = text.chars().collect();
    // `Kf`: group2 is the maximal ASCII-whitespace prefix, group3 the rest of
    // the whitespace run (which may itself contain ASCII once a non-ASCII
    // whitespace character came first).
    let mut at = 0;
    let mut leading_ascii = String::new();
    while at < chars.len() && matches!(chars[at], ' ' | '\t' | '\r' | '\n') {
        leading_ascii.push(chars[at]);
        at += 1;
    }
    let mut leading_non_ascii = String::new();
    while at < chars.len() && is_js_space(chars[at]) {
        leading_non_ascii.push(chars[at]);
        at += 1;
    }
    // The trailing groups mirror that: group6 is the maximal ASCII suffix,
    // group5 the whitespace run before it.
    let mut end = chars.len();
    let mut trailing_ascii = String::new();
    while end > 0 && matches!(chars[end - 1], ' ' | '\t' | '\r' | '\n') {
        end -= 1;
        trailing_ascii.insert(0, chars[end]);
    }
    let mut trailing_non_ascii = String::new();
    while end > 0 && is_js_space(chars[end - 1]) {
        end -= 1;
        trailing_non_ascii.insert(0, chars[end]);
    }
    let mut leading = leading_ascii.clone();
    leading.push_str(&leading_non_ascii);
    let mut trailing = trailing_non_ascii.clone();
    trailing.push_str(&trailing_ascii);
    Flanking {
        leading,
        leading_ascii,
        leading_non_ascii,
        trailing,
        trailing_non_ascii,
        trailing_ascii,
    }
}

/// `Uc`: whether the neighbour on `side` ends (left) or starts (right) with a
/// space.
fn neighbor_space(node: &Handle, left: bool) -> bool {
    let neighbor = if left { previous_sibling(node) } else { next_sibling(node) };
    let Some(neighbor) = neighbor else {
        return false;
    };
    if is_text(&neighbor) {
        let data = text_data(&neighbor).unwrap_or_default();
        return if left { data.ends_with(' ') } else { data.starts_with(' ') };
    }
    if tag(&neighbor).is_some() && !is_block(&neighbor) {
        let content = text_content(&neighbor);
        return if left { content.ends_with(' ') } else { content.starts_with(' ') };
    }
    false
}

fn flanking_whitespace(node: &Handle) -> (String, String) {
    if is_block(node) {
        return (String::new(), String::new());
    }
    let parts = flanking_parts(&text_content(node));
    let mut leading = parts.leading;
    let mut trailing = parts.trailing;
    if !parts.leading_ascii.is_empty() && neighbor_space(node, true) {
        leading = parts.leading_non_ascii;
    }
    if !parts.trailing_ascii.is_empty() && neighbor_space(node, false) {
        trailing = parts.trailing_non_ascii;
    }
    (leading, trailing)
}

/// `Yc`: join two chunks with up to two newlines, one for each newline the
/// boundary lost.
fn join(acc: &str, piece: &str) -> String {
    let left = acc.trim_end_matches('\n');
    let right = piece.trim_start_matches('\n');
    let lost = (acc.len() - left.len()).max(piece.len() - right.len());
    let mut out = String::with_capacity(left.len() + lost.min(2) + right.len());
    out.push_str(left);
    out.push_str(&"\n\n"[..lost.min(2)]);
    out.push_str(right);
    out
}

/// `Qf`: the escape table, in the reference's order.
fn escape_text(text: &str) -> String {
    static LINE: std::sync::LazyLock<Vec<(Option<Regex>, &'static str)>> =
        std::sync::LazyLock::new(|| {
            vec![
                (Regex::new(r"^-").ok(), "\\-"),
                (Regex::new(r"^\+ ").ok(), "\\+ "),
                (Regex::new(r"^(=+)").ok(), "\\$1"),
                (Regex::new(r"^(#{1,6}) ").ok(), "\\$1 "),
                (Regex::new(r"^~~~").ok(), "\\~~~"),
                (Regex::new(r"^>").ok(), "\\>"),
                (Regex::new(r"^(\d+)\. ").ok(), "$1\\. "),
            ]
        });
    // The reference's order: backslash, star, the line-start rules, then the
    // inline characters.
    let mut out = text.replace('\\', "\\\\").replace('*', "\\*");
    for (pattern, replacement) in LINE.iter() {
        if let Some(pattern) = pattern {
            out = pattern.replace(&out, *replacement).into_owned();
        }
    }
    out.replace('`', "\\`").replace('[', "\\[").replace(']', "\\]").replace('_', "\\_")
}

/// Turndown's `remove` pass for comments and emptied text nodes.
fn remove_node(node: &Handle) {
    let Some(parent) = parent(node) else {
        return;
    };
    let mut children = parent.children.borrow_mut();
    if let Some(at) = children.iter().position(|child| Rc::ptr_eq(child, node)) {
        children.remove(at);
    }
}

/// `Pc`: the next node in turndown's traversal.
fn next_node(previous: Option<&Handle>, current: &Handle) -> Option<Handle> {
    let descended_from_previous = previous.is_some_and(|previous| {
        parent(previous).is_some_and(|parent| Rc::ptr_eq(&parent, current))
    });
    if descended_from_previous || is_pre(current) {
        return next_sibling(current).or_else(|| parent(current));
    }
    first_child(current).or_else(|| next_sibling(current)).or_else(|| parent(current))
}

/// `ci`: remove the node and continue at its next sibling or its parent.
fn remove_and_next(node: &Handle) -> Option<Handle> {
    let next = next_sibling(node).or_else(|| parent(node));
    remove_node(node);
    next
}

/// `Ff`: turndown's whitespace collapse over the root's text nodes.
fn collapse_whitespace(root: &Handle) {
    static SPACES: std::sync::LazyLock<Option<Regex>> =
        std::sync::LazyLock::new(|| Regex::new(r"[ \r\n\t]+").ok());
    if first_child(root).is_none() || is_pre(root) {
        return;
    }
    let Some(spaces) = SPACES.as_ref() else {
        return;
    };
    let mut last_text: Option<Handle> = None;
    let mut after_void = false;
    // The traversal's `m`: the node processed before `current`.
    let mut previous: Option<Handle> = None;
    let mut current = first_child(root);
    while let Some(node) = current.clone() {
        if Rc::ptr_eq(&node, root) {
            break;
        }
        if let Some(data) = text_data(&node) {
            let mut collapsed = spaces.replace_all(&data, " ").into_owned();
            let last_ends_space =
                last_text.as_ref().and_then(text_data).is_some_and(|text| text.ends_with(' '));
            let strip_leading = (last_text.is_none() || last_ends_space)
                && !after_void
                && collapsed.starts_with(' ');
            if strip_leading {
                collapsed.remove(0);
            }
            if collapsed.is_empty() {
                current = remove_and_next(&node);
                continue;
            }
            set_text_data(&node, collapsed);
            last_text = Some(node.clone());
        } else if tag(&node).is_some() {
            if is_block(&node) || (is_html_element(&node) && tag(&node).as_deref() == Some("br")) {
                if let Some(text) = &last_text {
                    let data = text_data(text).unwrap_or_default();
                    if data.ends_with(' ') {
                        set_text_data(text, data.trim_end_matches(' ').to_owned());
                    }
                }
                last_text = None;
                after_void = false;
            } else if is_void(&node) || is_pre(&node) {
                last_text = None;
                after_void = true;
            } else if last_text.is_some() {
                after_void = false;
            }
        } else {
            current = remove_and_next(&node);
            continue;
        }
        current = next_node(previous.as_ref(), &node);
        previous = Some(node);
    }
    if let Some(text) = last_text {
        let data = text_data(&text).unwrap_or_default();
        if data.ends_with(' ') {
            set_text_data(&text, data.trim_end_matches(' ').to_owned());
        }
        if text_data(&text).unwrap_or_default().is_empty() {
            remove_node(&text);
        }
    }
}

/// One matched replacement rule.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Blank,
    Paragraph,
    LineBreak,
    Heading,
    Blockquote,
    List,
    ListItem,
    IndentedCodeBlock,
    Horizontal,
    InlineLink,
    Emphasis,
    Strong,
    Code,
    Image,
    Remove,
    Default,
}

fn rule_for(node: &Handle) -> Rule {
    if is_blank(node) {
        return Rule::Blank;
    }
    let Some(name) = tag(node) else {
        return Rule::Default;
    };
    match name.as_str() {
        "p" => Rule::Paragraph,
        "br" => Rule::LineBreak,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Rule::Heading,
        "blockquote" => Rule::Blockquote,
        "ul" | "ol" => Rule::List,
        "li" => Rule::ListItem,
        "pre" if first_child(node).is_some_and(|child| tag(&child).as_deref() == Some("code")) => {
            Rule::IndentedCodeBlock
        }
        "hr" => Rule::Horizontal,
        // JS truthiness: `getAttribute("href")` is falsy for an empty string,
        // so the reference's inlineLink filter falls through to plain text.
        // The filter also compares `nodeName === "A"`, which a foreign
        // SVG/MathML anchor does not carry: it renders as plain text.
        "a" if is_html_element(node)
            && attribute(node, "href").is_some_and(|href| !href.is_empty()) =>
        {
            Rule::InlineLink
        }
        "em" | "i" => Rule::Emphasis,
        "strong" | "b" => Rule::Strong,
        "code" => {
            let sibling = previous_sibling(node).or_else(|| next_sibling(node));
            let in_bare_pre = parent(node)
                .is_some_and(|parent| tag(&parent).as_deref() == Some("pre"))
                && sibling.is_none();
            if in_bare_pre { Rule::Default } else { Rule::Code }
        }
        "img" => Rule::Image,
        _ if REMOVED_TAGS.contains(&name.as_str()) => Rule::Remove,
        _ => Rule::Default,
    }
}

fn repeated(character: &str, count: usize) -> String {
    character.repeat(count)
}

/// One element's pending child list in the iterative DOM walk: the element
/// (with the rule selected for it, `None` for the synthetic root), its
/// children, and the output joined so far.
struct WalkFrame {
    node: Handle,
    rule: Option<Rule>,
    children: Vec<Handle>,
    next: usize,
    out: String,
}

/// `Zf`: render one element through its rule, joining its already-rendered
/// children.
fn finish_element(node: &Handle, rule: Rule, mut inner: String) -> String {
    let (leading, trailing) = flanking_whitespace(node);
    if !leading.is_empty() || !trailing.is_empty() {
        inner = js_trim(&inner).to_owned();
    }
    format!("{leading}{}{trailing}", replacement(rule, &inner, node))
}

/// `Zf`'s child walk, iterative so a deeply nested page cannot overflow the
/// stack: children are collected and processed in order, and an element's
/// frame is popped and finished once its children are done.
fn process_children(node: &Handle) -> String {
    let mut stack = vec![WalkFrame {
        node: node.clone(),
        rule: None,
        children: node.children.borrow().iter().cloned().collect(),
        next: 0,
        out: String::new(),
    }];
    loop {
        let Some(frame) = stack.last_mut() else {
            return String::new();
        };
        if frame.next < frame.children.len() {
            let child = frame.children[frame.next].clone();
            frame.next += 1;
            if let Some(data) = text_data(&child) {
                let piece = if is_code(&child) { data } else { escape_text(&data) };
                frame.out = join(&frame.out, &piece);
            } else if tag(&child).is_some() {
                let rule = Some(rule_for(&child));
                let children = child.children.borrow().iter().cloned().collect();
                stack.push(WalkFrame { node: child, rule, children, next: 0, out: String::new() });
            } else {
                frame.out = join(&frame.out, "");
            }
        } else {
            let Some(done) = stack.pop() else {
                return String::new();
            };
            if stack.is_empty() {
                return done.out;
            }
            let Some(rule) = done.rule else {
                return done.out;
            };
            let piece = finish_element(&done.node, rule, done.out);
            if let Some(parent) = stack.last_mut() {
                parent.out = join(&parent.out, &piece);
            }
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "ordered-list numbering is JavaScript f64 arithmetic over a usize child index"
)]
fn replacement(rule: Rule, content: &str, node: &Handle) -> String {
    match rule {
        Rule::Blank => {
            if is_block(node) {
                "\n\n".to_owned()
            } else {
                String::new()
            }
        }
        Rule::Paragraph => format!("\n\n{content}\n\n"),
        Rule::LineBreak => format!("{BR}\n"),
        Rule::Heading => {
            let level: usize = tag(node)
                .and_then(|name| name.chars().nth(1))
                .and_then(|digit| digit.to_digit(10))
                .unwrap_or(1) as usize;
            if level < 3 {
                let marker = if level == 1 { "=" } else { "-" };
                format!("\n\n{content}\n{}\n\n", repeated(marker, content.encode_utf16().count()))
            } else {
                format!("\n\n{} {content}\n\n", repeated("#", level))
            }
        }
        Rule::Blockquote => {
            let trimmed = content.trim_matches('\n');
            let mut quoted = String::new();
            for (at, line) in trimmed.split('\n').enumerate() {
                if at > 0 {
                    quoted.push('\n');
                }
                quoted.push_str("> ");
                quoted.push_str(line);
            }
            format!("\n\n{quoted}\n\n")
        }
        Rule::List => {
            let parent_is_last_li = parent(node).is_some_and(|parent| {
                tag(&parent).as_deref() == Some("li")
                    && parent
                        .children
                        .borrow()
                        .iter()
                        .rev()
                        .find(|child| tag(child).is_some())
                        .is_some_and(|last| Rc::ptr_eq(last, node))
            });
            if parent_is_last_li { format!("\n{content}") } else { format!("\n\n{content}\n\n") }
        }
        Rule::ListItem => {
            let mut text = content.trim_start_matches('\n').to_owned();
            let without_trailing = text.trim_end_matches('\n').to_owned();
            let had_trailing = without_trailing.len() != text.len();
            text = without_trailing;
            if had_trailing {
                text.push('\n');
            }
            text = text.replace('\n', "\n    ");
            let parent_node = parent(node);
            let ordered =
                parent_node.as_ref().is_some_and(|parent| tag(parent).as_deref() == Some("ol"));
            let prefix = if ordered {
                // `c ? Number(c) + f : f + 1`: the attribute's JS
                // truthiness decides (an empty value is falsy, a blank one
                // is not), and Number reads hex/exponent/fraction literals,
                // whitespace as 0 and junk as NaN (0x10 is 16, 1e2 is 100,
                // 3.5 stays 3.5).
                let start = parent_node
                    .as_ref()
                    .and_then(|parent| attribute(parent, "start"))
                    .filter(|value| !value.is_empty())
                    .map(|value| js_number(&value));
                // Turndown numbers by the element children: a text node
                // between items does not shift the count.
                let index = parent_node.as_ref().and_then(|parent| {
                    parent
                        .children
                        .borrow()
                        .iter()
                        .filter(|child| tag(child).is_some())
                        .position(|child| Rc::ptr_eq(child, node))
                });
                let number = match (start, index) {
                    (Some(start), Some(index)) => start + index as f64,
                    (None, Some(index)) => index as f64 + 1.0,
                    _ => 1.0,
                };
                // JavaScript's String(number): NaN and the infinities spell
                // out.
                let number_text = if number.is_nan() {
                    "NaN".to_owned()
                } else if number.is_infinite() {
                    if number.is_sign_negative() {
                        "-Infinity".to_owned()
                    } else {
                        "Infinity".to_owned()
                    }
                } else {
                    crate::native::js::js_float_string(number)
                };
                format!("{number_text}.  ")
            } else {
                format!("{BULLET}   ")
            };
            let next = next_sibling(node);
            let needs_newline = next.is_some() && !text.ends_with('\n');
            format!("{prefix}{text}{}", if needs_newline { "\n" } else { "" })
        }
        Rule::IndentedCodeBlock => {
            let code = first_child(node).map(|child| text_content(&child)).unwrap_or_default();
            format!("\n\n    {}\n\n", code.replace('\n', "\n    "))
        }
        Rule::Horizontal => format!("\n\n{HR}\n\n"),
        Rule::InlineLink => {
            let href = attribute(node, "href").unwrap_or_default();
            let href = href.replace('(', "\\(").replace(')', "\\)");
            let title = attribute(node, "title").map(|title| collapse_title(&title));
            let title = title
                .filter(|title| !title.is_empty())
                .map(|title| format!(" \"{}\"", title.replace('"', "\\\"")))
                .unwrap_or_default();
            format!("[{content}]({href}{title})")
        }
        Rule::Emphasis => {
            if content.trim().is_empty() {
                String::new()
            } else {
                format!("{EM}{content}{EM}")
            }
        }
        Rule::Strong => {
            if content.trim().is_empty() {
                String::new()
            } else {
                format!("{STRONG}{content}{STRONG}")
            }
        }
        Rule::Code => {
            // The fence grows only while it exactly equals one of the
            // content's backtick runs (`a.indexOf(r) !== -1`), not while the
            // content merely contains it.
            static RUNS: std::sync::LazyLock<Option<Regex>> =
                std::sync::LazyLock::new(|| Regex::new("`+").ok());
            if content.is_empty() {
                return String::new();
            }
            let content = content.replace('\n', " ");
            // `/^`|^ .*?[^ ].* $|`$/`: pad when the content starts or ends
            // with a backtick, or is space-wrapped around real text. Compare
            // characters, never bytes: the content is arbitrary Unicode.
            let characters: Vec<char> = content.chars().collect();
            let Some(&first) = characters.first() else {
                return String::new();
            };
            let Some(&last) = characters.last() else {
                return String::new();
            };
            let middle_has_text = characters.len() > 2
                && characters[1..characters.len() - 1].iter().any(|character| *character != ' ');
            let pad = if first == '`'
                || last == '`'
                || (first == ' ' && last == ' ' && middle_has_text)
            {
                " "
            } else {
                ""
            };
            let runs: Vec<&str> = RUNS
                .as_ref()
                .map(|runs| runs.find_iter(&content).map(|run| run.as_str()).collect())
                .unwrap_or_default();
            let mut fence = "`".to_owned();
            while runs.iter().any(|run| *run == fence) {
                fence.push('`');
            }
            format!("{fence}{pad}{content}{pad}{fence}")
        }
        Rule::Image => {
            let alt = attribute(node, "alt").map(|alt| collapse_title(&alt)).unwrap_or_default();
            let src = attribute(node, "src").unwrap_or_default();
            if src.is_empty() {
                return String::new();
            }
            let title = attribute(node, "title")
                .map(|title| collapse_title(&title))
                .filter(|title| !title.is_empty())
                .map(|title| format!(" \"{title}\""))
                .unwrap_or_default();
            format!("![{alt}]({src}{title})")
        }
        Rule::Remove => String::new(),
        Rule::Default => {
            if is_block(node) {
                format!("\n\n{content}\n\n")
            } else {
                content.to_owned()
            }
        }
    }
}

/// `Na`: a title or alt's newline runs become one newline.
fn collapse_title(text: &str) -> String {
    static RUN: std::sync::LazyLock<Option<Regex>> =
        std::sync::LazyLock::new(|| Regex::new(r"(\n+\s*)+").ok());
    RUN.as_ref().map_or_else(|| text.to_owned(), |run| run.replace_all(text, "\n").into_owned())
}

/// `turndown`'s conversion (the caller applies the 1 MiB slice and its
/// suffix). `None` when the parser detached the `turndown-root` wrapper - a
/// frameset-first page replaces the body with the frameset - because the
/// reference's root lookup is null and its turndown throws.
pub fn turndown(html: &str) -> Option<String> {
    if html.is_empty() {
        return Some(String::new());
    }
    let dom = parse(html);
    let root = find_by_id(&dom.document, "turndown-root")?;
    collapse_whitespace(&root);
    let body = process_children(&root);
    let trimmed = body.trim_start_matches(['\t', '\r', '\n']);
    Some(trimmed.trim_end_matches(is_js_space).to_owned())
}

#[cfg(test)]
mod tests;
