//! `E9`: the untrusted-content fence escape. The reference normalises its
//! confusable characters, then puts a backslash between a `<` and the fence
//! tag that follows it (directly or behind any run of non-name characters),
//! so page text cannot close the `<fetched-web-content>` wrapper it rides in.

use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

/// The fence tag the m2n result wraps its page text in (`WEe`).
pub const FENCE_TAG: &str = "fetched-web-content";

/// `Gp`: strip control, format, private and unassigned characters, repeated
/// while it keeps changing (the reference caps the loop at ten passes).
fn strip_format_characters(text: &str) -> String {
    static CATEGORIES: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"[\p{Cf}\p{Co}\p{Cn}]").ok());
    static EXPLICIT: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new("[\u{200B}-\u{200F}\u{202A}-\u{202E}\u{2066}-\u{2069}\u{FEFF}\u{E000}-\u{F8FF}]")
            .ok()
    });
    let (Some(categories), Some(explicit)) = (CATEGORIES.as_ref(), EXPLICIT.as_ref()) else {
        return text.to_owned();
    };
    let mut current = text.to_owned();
    for _ in 0..10 {
        let next = explicit.replace_all(&categories.replace_all(&current, ""), "").into_owned();
        if next == current {
            return current;
        }
        current = next;
    }
    current
}

/// `fNn`: the default-ignorable set the reference strips by name.
fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{16FE4}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// `w`: the combining-mark ranges the fence matcher may skip between a tag's
/// letters.
fn is_skippable_mark(character: char) -> bool {
    matches!(
        character,
        '\u{0300}'..='\u{0344}'
            | '\u{0346}'..='\u{036F}'
            | '\u{0483}'..='\u{0489}'
            | '\u{0591}'..='\u{05BD}'
            | '\u{05BF}'
            | '\u{05C1}'..='\u{05C2}'
            | '\u{05C4}'..='\u{05C5}'
            | '\u{05C7}'
            | '\u{0610}'..='\u{061A}'
            | '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06DC}'
            | '\u{06DF}'..='\u{06E4}'
            | '\u{06E7}'..='\u{06E8}'
            | '\u{06EA}'..='\u{06ED}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{3099}'..='\u{309A}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// The matcher's filler class (`L`): invisibles, combining marks, controls
/// and the two line separators.
fn is_fence_filler(character: char) -> bool {
    is_invisible(character)
        || is_skippable_mark(character)
        || matches!(character, '\u{0000}'..='\u{0008}' | '\u{000B}'..='\u{000C}' | '\u{000E}'..='\u{001F}' | '\u{007F}'..='\u{009F}' | '\u{2028}'..='\u{2029}')
}

/// The punctuation map `_`: fullwidth and lookalike angle brackets to `<`/`>`
/// and the slash lookalikes to `/`.
fn punctuation_confusable(character: char) -> Option<char> {
    Some(match character {
        '\u{FF1C}' | '\u{FE64}' | '\u{2329}' | '\u{27E8}' | '\u{3008}' | '\u{2039}'
        | '\u{02C2}' | '\u{1438}' | '\u{276C}' | '\u{276E}' | '\u{2770}' | '\u{29FC}'
        | '\u{226E}' | '\u{227A}' | '\u{22D6}' => '<',
        '\u{FF1E}' | '\u{FE65}' | '\u{232A}' | '\u{27E9}' | '\u{3009}' | '\u{203A}'
        | '\u{02C3}' | '\u{1433}' | '\u{276D}' | '\u{276F}' | '\u{2771}' | '\u{29FD}'
        | '\u{226F}' | '\u{227B}' | '\u{22D7}' => '>',
        '\u{FF0F}' | '\u{2215}' | '\u{2044}' => '/',
        _ => return None,
    })
}

/// `o2`.
fn map_punctuation(text: &str) -> String {
    text.chars().map(|character| punctuation_confusable(character).unwrap_or(character)).collect()
}

/// The letter-confusable table `C`, used only by the post-pass's normal form.
const CONFUSABLES: &[(char, char)] = &[
    ('\u{0430}', 'a'),
    ('\u{0435}', 'e'),
    ('\u{043E}', 'o'),
    ('\u{0440}', 'p'),
    ('\u{0441}', 'c'),
    ('\u{0443}', 'y'),
    ('\u{0445}', 'x'),
    ('\u{043A}', 'k'),
    ('\u{0456}', 'i'),
    ('\u{0458}', 'j'),
    ('\u{0455}', 's'),
    ('\u{0501}', 'd'),
    ('\u{051B}', 'q'),
    ('\u{051D}', 'w'),
    ('\u{04BB}', 'h'),
    ('\u{04CF}', 'l'),
    ('\u{0412}', 'b'),
    ('\u{041C}', 'm'),
    ('\u{041D}', 'h'),
    ('\u{0422}', 't'),
    ('\u{03B1}', 'a'),
    ('\u{03B5}', 'e'),
    ('\u{03B9}', 'i'),
    ('\u{03BA}', 'k'),
    ('\u{03BD}', 'v'),
    ('\u{03BF}', 'o'),
    ('\u{03C1}', 'p'),
    ('\u{03C4}', 't'),
    ('\u{03C5}', 'u'),
    ('\u{03C7}', 'x'),
    ('\u{03F3}', 'j'),
    ('\u{0392}', 'b'),
    ('\u{0396}', 'z'),
    ('\u{0397}', 'h'),
    ('\u{039C}', 'm'),
    ('\u{039D}', 'n'),
    ('\u{03A5}', 'y'),
    ('\u{1D00}', 'a'),
    ('\u{0299}', 'b'),
    ('\u{1D04}', 'c'),
    ('\u{1D05}', 'd'),
    ('\u{1D07}', 'e'),
    ('\u{A730}', 'f'),
    ('\u{0262}', 'g'),
    ('\u{029C}', 'h'),
    ('\u{026A}', 'i'),
    ('\u{1D0A}', 'j'),
    ('\u{1D0B}', 'k'),
    ('\u{029F}', 'l'),
    ('\u{1D0D}', 'm'),
    ('\u{0274}', 'n'),
    ('\u{1D0F}', 'o'),
    ('\u{1D18}', 'p'),
    ('\u{0280}', 'r'),
    ('\u{A731}', 's'),
    ('\u{1D1B}', 't'),
    ('\u{1D1C}', 'u'),
    ('\u{1D20}', 'v'),
    ('\u{1D21}', 'w'),
    ('\u{028F}', 'y'),
    ('\u{1D22}', 'z'),
    ('\u{0251}', 'a'),
    ('\u{0261}', 'g'),
    ('\u{0131}', 'i'),
    ('\u{0475}', 'v'),
    ('\u{0442}', 't'),
    ('\u{043C}', 'm'),
    ('\u{AB70}', 'd'),
    ('\u{AB71}', 'r'),
    ('\u{AB72}', 't'),
    ('\u{AB79}', 'y'),
    ('\u{AB7A}', 'a'),
    ('\u{AB7B}', 'j'),
    ('\u{AB7C}', 'e'),
    ('\u{AB83}', 'w'),
    ('\u{AB87}', 'm'),
    ('\u{AB8B}', 'h'),
    ('\u{AB90}', 'g'),
    ('\u{AB92}', 'h'),
    ('\u{AB93}', 'z'),
    ('\u{AB9C}', 'u'),
    ('\u{AB9F}', 'b'),
    ('\u{ABA2}', 'r'),
    ('\u{ABA4}', 'w'),
    ('\u{ABA9}', 'v'),
    ('\u{ABAA}', 's'),
    ('\u{ABAE}', 'l'),
    ('\u{ABAF}', 'c'),
    ('\u{ABB2}', 'p'),
    ('\u{ABB6}', 'k'),
    ('\u{ABB7}', 'd'),
    ('\u{13FC}', 'b'),
    ('\u{A4D0}', 'b'),
    ('\u{A4D1}', 'p'),
    ('\u{A4D3}', 'd'),
    ('\u{A4D4}', 't'),
    ('\u{A4D6}', 'g'),
    ('\u{A4D7}', 'k'),
    ('\u{A4D9}', 'j'),
    ('\u{A4DA}', 'c'),
    ('\u{A4DC}', 'z'),
    ('\u{A4DD}', 'f'),
    ('\u{A4DF}', 'm'),
    ('\u{A4E0}', 'n'),
    ('\u{A4E1}', 'l'),
    ('\u{A4E2}', 's'),
    ('\u{A4E3}', 'r'),
    ('\u{A4E6}', 'v'),
    ('\u{A4E7}', 'h'),
    ('\u{A4EA}', 'w'),
    ('\u{A4EB}', 'x'),
    ('\u{A4EC}', 'y'),
    ('\u{A4EE}', 'a'),
    ('\u{A4F0}', 'e'),
    ('\u{A4F2}', 'i'),
    ('\u{A4F3}', 'o'),
    ('\u{A4F4}', 'u'),
    ('\u{0566}', 'q'),
    ('\u{0570}', 'h'),
    ('\u{0578}', 'n'),
    ('\u{057D}', 'u'),
    ('\u{0581}', 'g'),
    ('\u{0585}', 'o'),
    ('\u{03F2}', 'c'),
    ('\u{2CA5}', 'c'),
    ('\u{0269}', 'i'),
    ('\u{2C81}', 'a'),
    ('\u{2C83}', 'b'),
    ('\u{2C89}', 'e'),
    ('\u{2C8F}', 'h'),
    ('\u{2C93}', 'i'),
    ('\u{2C95}', 'k'),
    ('\u{2C99}', 'm'),
    ('\u{2C9B}', 'n'),
    ('\u{2C9F}', 'o'),
    ('\u{2CA3}', 'p'),
    ('\u{2CA7}', 't'),
    ('\u{2CA9}', 'y'),
    ('\u{2CAD}', 'x'),
    ('\u{2C8D}', 'z'),
];

/// The table `z` built from `C`: each letter plus its simple uppercase when
/// that uppercase is a single non-ASCII character not already mapped.
fn letter_table() -> &'static std::collections::HashMap<char, char> {
    static TABLE: LazyLock<std::collections::HashMap<char, char>> = LazyLock::new(|| {
        let mut table: std::collections::HashMap<char, char> =
            CONFUSABLES.iter().copied().collect();
        for (from, mapped) in CONFUSABLES {
            let mut upper = from.to_uppercase();
            if let (Some(uppercase), None) = (upper.next(), upper.next())
                && uppercase != *from
                && !uppercase.is_ascii()
            {
                table.entry(uppercase).or_insert(*mapped);
            }
        }
        table
    });
    &TABLE
}

fn map_letters(text: &str) -> String {
    let table = letter_table();
    text.chars().map(|character| table.get(&character).copied().unwrap_or(character)).collect()
}

/// `h`: `uEr` with the dash confusables folded to `-`, the form the post-pass
/// compares segments by. `\p{Pd}` plus the reference's extra dash-like
/// codepoints (`rze`).
fn normal_form(text: &str) -> String {
    let mapped = map_letters(text);
    let decomposed: String = mapped.nfkd().filter(|character| !is_mark(*character)).collect();
    let normal = map_letters(&decomposed.nfkc().collect::<String>());
    normal
        .chars()
        .map(|character| if is_dash_confusable(character) { '-' } else { character })
        .collect()
}

/// The `[...]` class of `t.dashPattern`: `\p{Pd}` and eight more codepoints.
fn is_dash_confusable(character: char) -> bool {
    static DASHES: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{Pd}").ok());
    matches!(
        character,
        '\u{2212}'
            | '\u{207b}'
            | '\u{208b}'
            | '\u{02d7}'
            | '\u{2796}'
            | '\u{2043}'
            | '\u{30fc}'
            | '\u{ff70}'
    ) || DASHES.as_ref().is_some_and(|dashes| dashes.is_match(&character.to_string()))
}

/// `\p{M}`: the general category for combining marks.
fn is_mark(character: char) -> bool {
    static MARKS: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{M}").ok());
    MARKS.as_ref().is_some_and(|marks| marks.is_match(&character.to_string()))
}

/// Whether `chars[at..]` spells the fence tag, allowing fence fillers
/// between letters and requiring a non-name boundary after it.
fn tag_at(chars: &[char], mut at: usize) -> bool {
    for (index, expected) in FENCE_TAG.chars().enumerate() {
        if index > 0 {
            while chars.get(at).is_some_and(|character| is_fence_filler(*character)) {
                at += 1;
            }
        }
        let Some(actual) = chars.get(at) else {
            return false;
        };
        if !actual.eq_ignore_ascii_case(&expected) {
            return false;
        }
        at += 1;
    }
    chars.get(at).is_none_or(|character| {
        !(character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
    })
}

/// The negated filler class `[^A-Za-z0-9_\-<lookalikes>]`: a character that
/// may sit between a `<` and the fence tag.
fn is_leading_filler(character: char) -> bool {
    !(character.is_ascii_alphanumeric()
        || matches!(character, '_' | '-')
        || matches!(character, '<' | '>'))
}

/// `W$`: escape every `<` that a fence tag follows, directly or behind any
/// run of leading fillers.
fn escape_matches(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        let character = chars[at];
        if character == '<' && chars.get(at + 1) != Some(&'\\') {
            // The lookahead consumes a run of fillers, then the tag; the
            // engine may end that run at any point, so try every length up to
            // the filler run's end.
            let mut candidate = at + 1;
            let mut matched = false;
            loop {
                if tag_at(&chars, candidate) {
                    matched = true;
                    break;
                }
                let continues = chars
                    .get(candidate)
                    .is_some_and(|inner| is_leading_filler(*inner) && !matches!(inner, '<' | '>'));
                if !continues {
                    break;
                }
                candidate += 1;
            }
            if matched {
                out.push('<');
                out.push('\\');
                at += 1;
                continue;
            }
        }
        out.push(character);
        at += 1;
    }
    out
}

/// Whether a segment (the text after a `<`) begins the fence after its
/// leading fillers, in the reference's `"< " + segment` search.
fn segment_starts_fence(segment: &str) -> bool {
    let chars: Vec<char> = segment.chars().collect();
    let mut at = 0;
    while chars.get(at).is_some_and(|character| {
        is_leading_filler(*character) && *character != '<' && *character != '>'
    }) {
        at += 1;
    }
    tag_at(&chars, at)
}

/// `E9`.
pub fn escape_fence(content: &str) -> String {
    let mut text = strip_format_characters(content);
    text.retain(|character| !is_invisible(character));
    let text = escape_matches(&map_punctuation(&text));
    if normal_form(&text) == text {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for (index, segment) in text.split('<').enumerate() {
        if index > 0 {
            out.push('<');
        }
        if index == 0 || segment.starts_with('\\') {
            out.push_str(segment);
            continue;
        }
        let normal = normal_form(segment);
        if normal != segment && segment_starts_fence(&normal) {
            out.push('\\');
        }
        out.push_str(segment);
    }
    out
}

#[cfg(test)]
mod tests;
