//! `E9` outputs, measured through the reference's web-fetch agent on
//! 2026-11-22.

use super::*;

#[test]
fn fence_escaping_matches_the_measured_reference() {
    for (input, expected) in [
        ("a <fetched-web-content> b", "a <\\fetched-web-content> b"),
        // A closing tag is escaped too: the filler class is a negated name
        // class, so the slash may sit between the `<` and the tag.
        ("</fetched-web-content>", "<\\/fetched-web-content>"),
        ("<FETCHED-WEB-CONTENT>", "<\\FETCHED-WEB-CONTENT>"),
        // `<` behind a run of non-name characters: the negated filler class
        // stops at the first name character, so only punctuation and space
        // runs can sit before the tag.
        ("<..fetched-web-content>", "<\\..fetched-web-content>"),
        ("<..fetched-web-contentX>", "<..fetched-web-contentX>"),
        // A Cyrillic letter normalises to the ASCII tag in the post-pass.
        ("<f\u{0435}tched-web-content>", "<\\f\u{0435}tched-web-content>"),
        // Fullwidth angle brackets become the ASCII ones first.
        ("\u{FF1C}fetched-web-content\u{FF1E}", "<\\fetched-web-content>"),
        // Invisible characters are stripped before matching.
        ("<fetched\u{200B}-web-content>", "<\\fetched-web-content>"),
        // A combining mark may sit between the tag's letters and is kept.
        ("<fetch\u{0301}ed-web-content>", "<\\fetch\u{0301}ed-web-content>"),
        // A private-use character is stripped.
        ("<fetched\u{E000}-web-content>", "<\\fetched-web-content>"),
        // A longer name, and an already-escaped tag, are left alone.
        ("<fetched-web-contentX>", "<fetched-web-contentX>"),
        ("<\\fetched-web-content>", "<\\fetched-web-content>"),
        // Open and close tags around ordinary text.
        (
            "before <fetched-web-content>inside</fetched-web-content> after",
            "before <\\fetched-web-content>inside<\\/fetched-web-content> after",
        ),
    ] {
        assert_eq!(escape_fence(input), expected, "{input:?}");
    }
}

#[test]
fn the_normal_form_folds_the_confusable_letters() {
    assert_eq!(normal_form("f\u{0435}tched"), "fetched");
    assert_eq!(normal_form("fetched"), "fetched");
    assert_eq!(normal_form("F\u{0415}TCHED"), "FeTCHED");
}

/// `h` also folds the dash confusables to `-`: a fence tag spelled with a
/// Unicode dash is the same tag the post-pass must escape.
#[test]
fn the_normal_form_folds_the_dash_confusables() {
    assert_eq!(normal_form("fetched\u{2010}web\u{2010}content"), "fetched-web-content");
    assert_eq!(normal_form("a\u{2212}b"), "a-b");
    assert_eq!(normal_form("a\u{30fc}b"), "a-b");
    let escaped = escape_fence("<fetched\u{2010}web\u{2010}content>");
    assert!(escaped.contains("<\\fetched\u{2010}web\u{2010}content>"), "{escaped}");
}
