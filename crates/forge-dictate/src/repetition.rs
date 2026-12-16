//! Repetition-loop detection and collapse for raw recognition output.
//!
//! The recognition runtime's token-level guard stops a decode when a block
//! repeats verbatim many times (eight copies for a block of twenty-odd
//! tokens, with an exact periodic tail). Shorter loops can reach
//! end-of-stream and return clean text; the normalizer cannot repair a
//! looped input and falls back to the raw chunk. This module is the text
//! complement: find a consecutive repeated block in raw recognition output,
//! collapse it to its first copy, and report its evidence so the engine can
//! retry that window in smaller pieces before accepting the collapse.

use std::borrow::Cow;

/// Total words in the repeated span a multi-word loop needs.
const MIN_REPEATED_WORDS: usize = 24;
/// Fewest copies a multi-word loop needs, whatever its span.
const MIN_COPIES: usize = 3;
/// Longest block looked for, in words.
const MAX_BLOCK_WORDS: usize = 64;
/// A short block needs this many copies: "no, no, no" is emphasis, eight
/// copies of the same short block are a stuck decoder.
const SHORT_BLOCK_WORDS: usize = 3;
const SHORT_BLOCK_COPIES: usize = 8;
/// Fewest leading words of a trailing partial copy that mark it as part of
/// the loop rather than a deliberately repeated fragment.
const PARTIAL_MIN_WORDS: usize = 4;

/// What collapsing a loop produced and the evidence it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Collapse {
    pub(crate) text: String,
    pub(crate) block_words: usize,
    pub(crate) copies: usize,
}

#[derive(Debug)]
struct Token {
    start: usize,
    end: usize,
    sentence_end: bool,
    closer: bool,
}

#[derive(Clone, Copy)]
enum TokenMode {
    Words,
    Chars,
}

#[derive(Debug)]
struct LoopSpan {
    first_end: usize,
    drop_end: usize,
    block_words: usize,
    copies: usize,
}

/// Collapse every consecutive repetition loop in `text`, returning `None`
/// when the text has none. Passes repeat until no qualifying loop remains;
/// each splice strictly shortens the text, so the scan terminates.
pub(crate) fn collapse_loops(text: &str) -> Option<Collapse> {
    let mut current = Cow::Borrowed(text);
    let mut evidence: Option<(usize, usize)> = None;
    loop {
        let span = {
            let words = tokenize(current.as_ref());
            if let Some(span) = find_loop(current.as_ref(), &words, TokenMode::Words) {
                Some((span, TokenMode::Words))
            } else if contains_cjk(current.as_ref()) {
                let chars = tokenize_chars(current.as_ref());
                find_loop(current.as_ref(), &chars, TokenMode::Chars)
                    .map(|span| (span, TokenMode::Chars))
            } else {
                None
            }
        };
        let Some((span, mode)) = span else { break };
        evidence.get_or_insert((span.block_words, span.copies));
        current = Cow::Owned(splice(current.as_ref(), &span, mode));
    }
    evidence.map(|(block_words, copies)| Collapse {
        text: current.into_owned(),
        block_words,
        copies,
    })
}

fn find_loop(text: &str, tokens: &[Token], mode: TokenMode) -> Option<LoopSpan> {
    for start in 0..tokens.len() {
        let max_block = MAX_BLOCK_WORDS.min((tokens.len() - start) / 2);
        for block in 1..=max_block {
            let first = &tokens[start..start + block];
            if matches!(mode, TokenMode::Chars)
                && !first.iter().any(|token| contains_cjk(&text[token.start..token.end]))
            {
                continue;
            }
            if !same_block(text, mode, first, &tokens[start + block..start + 2 * block]) {
                continue;
            }
            let mut copies = 2;
            while start + (copies + 1) * block <= tokens.len()
                && same_block(
                    text,
                    mode,
                    first,
                    &tokens[start + copies * block..start + (copies + 1) * block],
                )
            {
                copies += 1;
            }
            if !is_loop(block, copies) {
                continue;
            }
            let mut region_start = start;
            while region_start > 0
                && same_token(
                    text,
                    mode,
                    &tokens[region_start - 1],
                    &tokens[region_start - 1 + block],
                )
            {
                region_start -= 1;
            }
            let canonical = canonical_phase(tokens, region_start, block);
            if let Some(span) = recount_from(text, mode, tokens, canonical, block) {
                return Some(span);
            }
        }
    }
    None
}

/// Earliest sentence-aligned phase in the periodic region, falling back to
/// the region start when no phase is aligned. A phase is aligned at text
/// start, at the region start when its token does not end a sentence, or when
/// the block's last token ends a sentence and either the preceding token ends
/// a sentence or the phase token itself does; a phase starting on a closing
/// quote or bracket is never aligned.
fn canonical_phase(tokens: &[Token], region_start: usize, block: usize) -> usize {
    (0..block)
        .map(|phase| region_start + phase)
        .find(|&index| {
            let phase_token = &tokens[index];
            if starts_on_closer(phase_token) {
                return false;
            }
            if index == 0 {
                return true;
            }
            if index == region_start && !phase_token.sentence_end {
                return true;
            }
            let block_last = &tokens[index + block - 1];
            if !block_last.sentence_end {
                return false;
            }
            let preceding_ends = if index == region_start {
                // The block wraps: phase 0's predecessor in the repeated run
                // is the block's last token, even when the prefix before the
                // region ends mid-sentence.
                block_last.sentence_end
                    || (region_start > 0 && tokens[region_start - 1].sentence_end)
            } else {
                tokens[index - 1].sentence_end
            };
            preceding_ends || phase_token.sentence_end
        })
        .unwrap_or(region_start)
}

fn starts_on_closer(token: &Token) -> bool {
    token.closer
}

fn is_closing_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '"' | '\''
            | ')'
            | ']'
            | '}'
            | '\u{201d}'
            | '\u{2019}'
            | '\u{ff02}'
            | '\u{ff07}'
            | '\u{300d}'
            | '\u{300f}'
            | '\u{ff09}'
            | '\u{3011}'
            | '\u{300b}'
            | '\u{3009}'
            | '\u{3015}'
            | '\u{ff3d}'
            | '\u{ff5d}'
    )
}

/// Copies and trailing partial counted from the anchored phase; the run only
/// qualifies when the anchored copy count clears [`is_loop`].
fn recount_from(
    text: &str,
    mode: TokenMode,
    tokens: &[Token],
    start: usize,
    block: usize,
) -> Option<LoopSpan> {
    if start + 2 * block > tokens.len() {
        return None;
    }
    let first = &tokens[start..start + block];
    if !same_block(text, mode, first, &tokens[start + block..start + 2 * block]) {
        return None;
    }
    let mut copies = 2;
    while start + (copies + 1) * block <= tokens.len()
        && same_block(
            text,
            mode,
            first,
            &tokens[start + copies * block..start + (copies + 1) * block],
        )
    {
        copies += 1;
    }
    if !is_loop(block, copies) {
        return None;
    }
    let mut partial = 0;
    while partial < block
        && start + copies * block + partial < tokens.len()
        && same_token(text, mode, &first[partial], &tokens[start + copies * block + partial])
    {
        partial += 1;
    }
    let drops_partial = partial >= (block / 2).max(PARTIAL_MIN_WORDS);
    let dropped_through =
        if drops_partial { start + copies * block + partial } else { start + copies * block };
    Some(LoopSpan {
        first_end: tokens[start + block - 1].end,
        drop_end: tokens[dropped_through - 1].end,
        block_words: block,
        copies,
    })
}

fn same_block(text: &str, mode: TokenMode, a: &[Token], b: &[Token]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(left, right)| same_token(text, mode, left, right))
}

fn same_token(text: &str, mode: TokenMode, left: &Token, right: &Token) -> bool {
    let left_raw = &text[left.start..left.end];
    let right_raw = &text[right.start..right.end];
    match mode {
        TokenMode::Words => normalized_word(left_raw).eq(normalized_word(right_raw)),
        TokenMode::Chars => normalized_char(left_raw).eq(normalized_char(right_raw)),
    }
}

fn normalized_word(raw: &str) -> impl Iterator<Item = char> + '_ {
    raw.chars().filter(|ch| ch.is_alphanumeric()).flat_map(char::to_lowercase)
}

fn normalized_char(raw: &str) -> impl Iterator<Item = char> + '_ {
    raw.chars().flat_map(char::to_lowercase)
}

fn is_loop(block_words: usize, copies: usize) -> bool {
    (copies >= MIN_COPIES && block_words.saturating_mul(copies) >= MIN_REPEATED_WORDS)
        || (block_words <= SHORT_BLOCK_WORDS && copies >= SHORT_BLOCK_COPIES)
}

fn splice(text: &str, span: &LoopSpan, mode: TokenMode) -> String {
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..span.first_end]);
    let rest = &text[span.drop_end..];
    if !rest.trim().is_empty() {
        let glue = matches!(mode, TokenMode::Words)
            && !out.chars().last().is_some_and(char::is_whitespace)
            && !rest.chars().next().is_some_and(char::is_whitespace);
        if glue {
            out.push(' ');
        }
        out.push_str(rest);
    }
    let len = out.trim_end().len();
    out.truncate(len);
    out
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::with_capacity(text.split_whitespace().count());
    let mut start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(token_start) = start.take() {
                push_token(text, token_start, index, &mut tokens);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(token_start) = start {
        push_token(text, token_start, text.len(), &mut tokens);
    }
    tokens
}

fn push_token(text: &str, start: usize, end: usize, out: &mut Vec<Token>) {
    let raw = &text[start..end];
    if raw.chars().any(char::is_alphanumeric) {
        out.push(Token { start, end, sentence_end: ends_sentence(raw), closer: false });
    }
}

/// Whether `text` carries a Hiragana/Katakana (including halfwidth), CJK
/// Unified or its Extensions B-F, or Hangul (syllables and compatibility
/// jamo) codepoint, the scripts whose loops are measured per character
/// because they do not separate words with whitespace.
fn contains_cjk(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            ch,
            '\u{3040}'..='\u{30ff}'
                | '\u{3130}'..='\u{318f}'
                | '\u{3400}'..='\u{9fff}'
                | '\u{ac00}'..='\u{d7af}'
                | '\u{ff66}'..='\u{ff9d}'
                | '\u{20000}'..='\u{2fa1f}'
        )
    })
}

/// Tokenize at non-whitespace character boundaries. Each character is its own
/// token, punctuation included, so collapsing preserves what it repeated. A
/// closing quote or bracket trailing a sentence end carries the sentence end
/// so the closer does not read as a sentence start. Ambiguous quotes toggle
/// open/close state: an opening quote is neither a closer-start nor a sentence
/// end, and only a matching closing quote after a terminator carries one.
fn tokenize_chars(text: &str) -> Vec<Token> {
    let mut tokens = Vec::with_capacity(text.chars().filter(|ch| !ch.is_whitespace()).count());
    let mut after_sentence_end = false;
    let mut open_quotes = [false; 4];
    for (index, ch) in text.char_indices() {
        if ch.is_whitespace() {
            continue;
        }
        let end = index + ch.len_utf8();
        let mut closer = false;
        let sentence_end = if is_sentence_terminator(ch) {
            after_sentence_end = true;
            true
        } else if let Some(quote) = ambiguous_quote_index(ch) {
            if open_quotes[quote] {
                open_quotes[quote] = false;
                closer = true;
                if after_sentence_end {
                    true
                } else {
                    after_sentence_end = false;
                    false
                }
            } else {
                open_quotes[quote] = true;
                after_sentence_end = false;
                false
            }
        } else if is_closing_punctuation(ch) {
            closer = true;
            if after_sentence_end {
                true
            } else {
                after_sentence_end = false;
                false
            }
        } else {
            after_sentence_end = false;
            false
        };
        tokens.push(Token { start: index, end, sentence_end, closer });
    }
    tokens
}

fn ambiguous_quote_index(ch: char) -> Option<usize> {
    match ch {
        '"' => Some(0),
        '\'' => Some(1),
        '\u{ff02}' => Some(2),
        '\u{ff07}' => Some(3),
        _ => None,
    }
}

fn ends_sentence(raw: &str) -> bool {
    for ch in raw.chars().rev() {
        if is_closing_punctuation(ch) {
            continue;
        }
        return is_sentence_terminator(ch);
    }
    false
}

fn is_sentence_terminator(ch: char) -> bool {
    matches!(ch, '.' | '?' | '!' | '\u{3002}' | '\u{ff01}' | '\u{ff1f}' | '\u{ff61}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looped_sentence() -> String {
        // 8-word block, 5 copies, 4-word partial tail.
        format!(
            "{} {}",
            ["alpha beta gamma delta epsilon zeta eta theta."; 5].join(" "),
            "alpha beta gamma delta"
        )
    }

    fn distinct_words(count: usize) -> String {
        (0..count).map(|index| format!("w{index}")).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_looped_sentence_collapses_to_one_copy_and_drops_a_partial_tail() {
        let collapsed = collapse_loops(&looped_sentence()).expect("a loop must be detected");
        assert_eq!(collapsed.text, "alpha beta gamma delta epsilon zeta eta theta.");
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 5));
    }

    #[test]
    fn clean_text_and_human_repetition_survive() {
        assert_eq!(collapse_loops("A plain sentence with nothing repeated."), None);
        assert_eq!(collapse_loops("no, no, no."), None);
        assert_eq!(collapse_loops("I don't know, I don't know, I don't know."), None);
        assert_eq!(
            collapse_loops(
                "one two three four five six seven eight. one two three four five six seven eight."
            ),
            None
        );
        assert_eq!(
            collapse_loops("in in in in in in in"),
            None,
            "seven short copies is below the short-block bar"
        );
    }

    #[test]
    fn a_short_block_eight_times_is_a_loop() {
        let text = "in ".repeat(8);
        let collapsed = collapse_loops(&text).expect("eight short copies must be detected");
        assert_eq!(collapsed.text, "in");
        assert_eq!((collapsed.block_words, collapsed.copies), (1, 8));
    }

    #[test]
    fn a_long_block_three_times_is_a_loop() {
        let block = "one two three four five six seven eight.";
        let text = format!("{block} {block} {block}");
        let collapsed =
            collapse_loops(&text).expect("three copies of eight words must be detected");
        assert_eq!(collapsed.text, block);
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 3));
    }

    #[test]
    fn repetitions_below_the_bar_are_not_loops() {
        let block12 = distinct_words(12);
        assert_eq!(
            collapse_loops(&format!("{block12} {block12}")),
            None,
            "two copies of a twelve-word block are under the three-copy bar"
        );
        let block7 = distinct_words(7);
        assert_eq!(
            collapse_loops(&format!("{block7} {block7} {block7}")),
            None,
            "three copies of a seven-word block span only twenty-one words"
        );
        assert_eq!(
            collapse_loops(&["alpha beta"; 7].join(" ")),
            None,
            "seven two-word copies are one short of the short-block bar"
        );
    }

    #[test]
    fn a_two_word_block_eight_times_is_a_loop() {
        let text = ["alpha beta"; 8].join(" ");
        let collapsed = collapse_loops(&text).expect("eight two-word copies must be detected");
        assert_eq!(collapsed.text, "alpha beta");
        assert_eq!((collapsed.block_words, collapsed.copies), (2, 8));
    }

    #[test]
    fn a_three_word_partial_of_an_eight_word_block_is_kept() {
        let block = "alpha beta gamma delta epsilon zeta eta theta.";
        let text = format!("{} alpha beta gamma", [block; 4].join(" "));
        let collapsed = collapse_loops(&text).expect("the four copies are a loop");
        assert_eq!(collapsed.text, format!("{block} alpha beta gamma"));
    }

    #[test]
    fn a_four_word_block_six_times_keeps_a_three_word_partial() {
        let block = "one two three four.";
        let text = format!("{} one two three", [block; 6].join(" "));
        let collapsed = collapse_loops(&text).expect("six copies of a four-word block are a loop");
        assert_eq!(collapsed.text, format!("{block} one two three"));
        assert_eq!((collapsed.block_words, collapsed.copies), (4, 6));
    }

    #[test]
    fn a_mid_text_loop_keeps_the_words_after_it() {
        let block = "alpha beta gamma delta epsilon zeta eta theta.";
        let text = format!("Before. {} After.", [block; 4].join(" "));
        let collapsed = collapse_loops(&text).expect("a mid-text loop must be detected");
        assert_eq!(collapsed.text, format!("Before. {block} After."));
    }

    #[test]
    fn two_loops_collapse_in_one_call() {
        let one = "alpha beta gamma delta epsilon zeta eta theta.";
        let two = "one two three four five six seven eight.";
        let text = format!("{} and {}", [one; 4].join(" "), [two; 4].join(" "));
        let collapsed = collapse_loops(&text).expect("both loops must be detected");
        assert_eq!(collapsed.text, format!("{one} and {two}"));
    }

    #[test]
    fn two_disjoint_loops_keep_the_first_loops_evidence() {
        let first = "alpha beta gamma delta epsilon zeta eta theta.";
        let second = "one two three.";
        let text = format!("{} and {}", [first; 4].join(" "), [second; 8].join(" "));
        let collapsed = collapse_loops(&text).expect("both loops must be detected");
        assert_eq!(collapsed.text, format!("{first} and {second}"));
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 4));
    }

    #[test]
    fn collapse_is_a_fixed_point() {
        let collapsed = collapse_loops(&format!("{} trailing words", looped_sentence()))
            .expect("the loop must be detected");
        assert_eq!(
            collapse_loops(&collapsed.text),
            None,
            "a collapsed result must have no qualifying run left"
        );
    }

    #[test]
    fn five_separate_loops_all_collapse_to_a_fixed_point() {
        let blocks = [
            "alpha beta gamma delta epsilon zeta eta theta.",
            "one two three four five six seven eight.",
            "red orange yellow green blue indigo violet white.",
            "north south east west up down left right.",
            "spring summer autumn winter morning noon evening night.",
        ];
        let bridges = ["After one.", "After two.", "After three.", "After four."];
        let mut text = String::new();
        let mut expected = String::new();
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                let bridge = bridges[index - 1];
                text.push(' ');
                text.push_str(bridge);
                text.push(' ');
                expected.push(' ');
                expected.push_str(bridge);
                expected.push(' ');
            }
            for copy in 0..3 {
                if copy > 0 {
                    text.push(' ');
                }
                text.push_str(block);
            }
            expected.push_str(block);
        }
        let collapsed = collapse_loops(&text).expect("all five loops must be detected");
        assert_eq!(collapsed.text, expected);
        assert_eq!(collapse_loops(&collapsed.text), None);
    }

    #[test]
    fn case_and_punctuation_differences_still_match_but_the_first_copy_is_kept() {
        let text = "Alpha beta gamma delta epsilon zeta eta theta. alpha beta gamma delta epsilon zeta eta theta. Alpha beta gamma delta epsilon zeta eta theta. ALPHA BETA GAMMA DELTA EPSILON ZETA ETA THETA.";
        let collapsed = collapse_loops(text).expect("case differences must not hide a loop");
        assert_eq!(collapsed.text, "Alpha beta gamma delta epsilon zeta eta theta.");
    }

    #[test]
    fn a_loop_with_differing_attached_punctuation_keeps_the_first_copy_exactly() {
        let text = "alpha beta gamma delta epsilon zeta eta theta. alpha beta gamma delta epsilon zeta eta theta, alpha beta gamma delta epsilon zeta eta theta? alpha beta gamma delta epsilon zeta eta theta.";
        let collapsed = collapse_loops(text).expect("differing punctuation must not hide a loop");
        assert_eq!(
            collapsed.text, "alpha beta gamma delta epsilon zeta eta theta.",
            "the first copy's exact bytes are kept"
        );
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 4));
    }

    #[test]
    fn punctuation_only_tokens_are_not_loop_tokens() {
        assert_eq!(
            collapse_loops("-- -- -- -- -- -- -- --"),
            None,
            "punctuation-only tokens do not tokenize"
        );
        let text = ["alpha --"; 8].join(" ");
        let collapsed =
            collapse_loops(&text).expect("eight one-word copies separated by punctuation collapse");
        assert_eq!(collapsed.text, "alpha --");
        assert_eq!((collapsed.block_words, collapsed.copies), (1, 8));
    }

    #[test]
    fn a_trailing_fragment_below_the_partial_bar_is_kept() {
        let block = "alpha beta gamma delta epsilon zeta eta theta.";
        let text = format!("{} alpha beta", [block; 4].join(" "));
        let collapsed = collapse_loops(&text).expect("the four copies are a loop");
        assert_eq!(collapsed.text, format!("{block} alpha beta"));
    }

    #[test]
    fn a_rotated_loop_whose_anchored_phase_is_below_the_bar_is_not_a_loop() {
        let text = "I am still here. and now we are going to stop here. and now we are going to stop here. and now we are going to stop.";
        assert_eq!(
            collapse_loops(text),
            None,
            "two full copies and a seven-word partial from the sentence-anchored phase are below the bar"
        );
    }

    #[test]
    fn a_rotated_loop_anchors_at_the_sentence_boundary_and_keeps_the_first_copy_whole() {
        let text = "I am still here. and now we are going to stop here. and now we are going to stop here. and now we are going to stop here. and now we are going to stop here. and now we are going.";
        let collapsed = collapse_loops(text).expect("a loop must be detected");
        assert_eq!(collapsed.text, "I am still here. and now we are going to stop here.");
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 4));
    }

    #[test]
    fn an_unpunctuated_loop_anchors_at_its_periodic_start() {
        let phrase = "alpha beta gamma delta epsilon zeta eta theta";
        let text = format!("so then {phrase} {phrase} {phrase}");
        let collapsed = collapse_loops(&text).expect("an unpunctuated loop must still be detected");
        assert_eq!(collapsed.text, format!("so then {phrase}"));
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 3));
    }

    #[test]
    fn a_looped_cjk_sentence_collapses_at_character_granularity() {
        let text = "これはテストです。".repeat(5);
        let collapsed = collapse_loops(&text).expect("a looped Japanese sentence must be detected");
        assert_eq!(collapsed.text, "これはテストです。");
        assert_eq!((collapsed.block_words, collapsed.copies), (9, 5));
    }

    #[test]
    fn clean_japanese_sentences_survive() {
        assert_eq!(collapse_loops("これはテストです。"), None);
        assert_eq!(collapse_loops("今日はいい天気ですね。明日も散歩に行きます。"), None);
    }

    #[test]
    fn unicode_lowercase_expansion_distinguishes_its_letters() {
        // 'İ' lowercases to "i\u{307}", which must not equal plain "i".
        assert_eq!(collapse_loops("İ i i i i i i i"), None);
    }

    #[test]
    fn the_block_cap_is_a_boundary() {
        let words = |count: usize| {
            (0..count).map(|index| format!("w{index}")).collect::<Vec<_>>().join(" ")
        };
        let at_cap = words(64);
        let text = format!("{at_cap} {at_cap} {at_cap}");
        let collapsed = collapse_loops(&text).expect("a 64-word block three times qualifies");
        assert_eq!(collapsed.text, at_cap);
        let over_cap = words(65);
        let text = format!("{over_cap} {over_cap} {over_cap}");
        assert_eq!(
            collapse_loops(&text),
            None,
            "blocks longer than the 64-word cap are not searched"
        );
    }

    #[test]
    fn a_loop_with_an_internal_sentence_boundary_anchors_at_the_block_start() {
        let text = format!("So I said {}", ["Okay. let us go."; 7].join(" "));
        let collapsed = collapse_loops(&text).expect("the loop must be detected");
        assert_eq!(collapsed.text, "So I said Okay. let us go.");
        assert_eq!((collapsed.block_words, collapsed.copies), (4, 7));
    }

    #[test]
    fn a_loop_whose_prefix_shares_the_block_tail_keeps_its_partial_and_words() {
        let block = "one two three four five six seven eight.";
        let text = format!("We are done. eight. {} one two three", [block; 3].join(" "));
        let collapsed = collapse_loops(&text).expect("the loop must be detected");
        assert_eq!(collapsed.text, format!("We are done. eight. {block} one two three"));
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 3));
    }

    #[test]
    fn a_loop_with_mixed_sentence_punctuation_keeps_the_first_copy() {
        let text =
            format!("We said alpha beta. gamma delta {}", ["alpha beta, gamma delta"; 6].join(" "));
        let collapsed = collapse_loops(&text).expect("the loop must be detected");
        assert_eq!(collapsed.text, "We said alpha beta. gamma delta");
        assert_eq!((collapsed.block_words, collapsed.copies), (4, 7));
    }

    #[test]
    fn short_sentence_loops_anchor_at_the_block_start() {
        let yes = format!("We said {}", ["Yes. sir."; 8].join(" "));
        let collapsed = collapse_loops(&yes).expect("the two-word loop must be detected");
        assert_eq!(collapsed.text, "We said Yes. sir.");
        assert_eq!((collapsed.block_words, collapsed.copies), (2, 8));

        let three = format!("We said {}", ["One. Two. Three."; 8].join(" "));
        let collapsed = collapse_loops(&three).expect("the three-word loop must be detected");
        assert_eq!(collapsed.text, "We said One. Two. Three.");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));
    }

    #[test]
    fn a_rotated_phase_below_the_bar_does_not_fall_back_to_a_non_aligned_phase() {
        let mut words: Vec<String> = (0..64).map(|index| format!("w{index}")).collect();
        words[0].push('.');
        let block = words.join(" ");
        let text = format!("We said {}", [block.as_str(); 3].join(" "));
        assert_eq!(
            collapse_loops(&text),
            None,
            "the earliest aligned phase drops below the copy bar and does not fall back"
        );
    }

    #[test]
    fn an_unpunctuated_prefix_before_a_multi_sentence_block_anchors_at_the_block_start() {
        let short = format!("prefix {}", ["Hello. World."; 8].join(" "));
        let collapsed = collapse_loops(&short).expect("the short loop must be detected");
        assert_eq!(collapsed.text, "prefix Hello. World.");
        assert_eq!((collapsed.block_words, collapsed.copies), (2, 8));

        let block = "alpha beta. gamma delta epsilon zeta eta theta.";
        let three = format!("prefix {}", [block; 3].join(" "));
        let collapsed = collapse_loops(&three).expect("the three-copy loop must be detected");
        assert_eq!(collapsed.text, format!("prefix {block}"));
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 3));

        let four = format!("prefix {}", [block; 4].join(" "));
        let collapsed = collapse_loops(&four).expect("the four-copy loop must be detected");
        assert_eq!(collapsed.text, format!("prefix {block}"));
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 4));
    }

    #[test]
    fn a_prefixed_unpunctuated_block_anchors_at_the_region_start() {
        let block = "one two three. four five six seven eight";
        for copies in [3, 4, 5] {
            let text = format!("intro {}", vec![block; copies].join(" "));
            let collapsed = collapse_loops(&text).expect("the loop must be detected");
            assert_eq!(collapsed.text, format!("intro {block}"));
            assert_eq!((collapsed.block_words, collapsed.copies), (8, copies));
        }
    }

    #[test]
    fn a_prefixed_sentence_block_anchors_at_the_region_start() {
        let block = "alpha beta. gamma delta";
        for copies in [6, 7, 8] {
            let text = format!("prefix words. {}", vec![block; copies].join(" "));
            let collapsed = collapse_loops(&text).expect("the loop must be detected");
            assert_eq!(collapsed.text, format!("prefix words. {block}"));
            assert_eq!((collapsed.block_words, collapsed.copies), (4, copies));
        }
    }

    #[test]
    fn a_prefixed_cjk_block_anchors_at_the_region_start() {
        let block = "これはテストです。次の文";
        for copies in [3, 4] {
            let text = format!("前置き{}", block.repeat(copies));
            let collapsed = collapse_loops(&text).expect("the loop must be detected");
            assert_eq!(collapsed.text, format!("前置き{block}"));
            assert_eq!((collapsed.block_words, collapsed.copies), (12, copies));
        }
    }

    #[test]
    fn a_quoted_prefix_and_quoted_sentence_loops_anchor_at_the_block_start() {
        let block = "and ran. He said \"stop.\"";
        let text = format!("then {}", [block; 5].join(" "));
        let collapsed = collapse_loops(&text).expect("the quoted loop must be detected");
        assert_eq!(collapsed.text, format!("then {block}"));
        assert_eq!((collapsed.block_words, collapsed.copies), (5, 5));

        let repeated = ["He said \"stop.\" and left."; 5].join(" ");
        let collapsed = collapse_loops(&repeated).expect("the repeated sentence must be detected");
        assert_eq!(collapsed.text, "He said \"stop.\" and left.");

        let quoted_short = format!("We said {}", ["\"Yes.\" sir."; 8].join(" "));
        let collapsed =
            collapse_loops(&quoted_short).expect("the quoted short loop must be detected");
        assert_eq!(collapsed.text, "We said \"Yes.\" sir.");
    }

    #[test]
    fn ambiguous_quotes_track_open_and_close_state_in_char_mode() {
        let quoted = "\"これはテストです。\"";
        for copies in [3, 4] {
            let text = format!("前置き。{}", quoted.repeat(copies));
            let collapsed = collapse_loops(&text).expect("the quoted CJK loop must be detected");
            assert_eq!(collapsed.text, format!("前置き。{quoted}"));
            assert_eq!((collapsed.block_words, collapsed.copies), (11, copies));
        }

        let english = "前置き。 \"This is a test.\"";
        let collapsed =
            collapse_loops(&english.repeat(3)).expect("the quoted English loop must be detected");
        assert_eq!(collapsed.text, english);
        assert_eq!((collapsed.block_words, collapsed.copies), (18, 3));
    }

    #[test]
    fn single_and_fullwidth_quotes_track_open_and_close_state_in_char_mode() {
        for quote in ['\'', '\u{ff02}', '\u{ff07}'] {
            let quoted = format!("{quote}これはテストです。{quote}");
            let text = format!("前置き。{}", quoted.repeat(4));
            let collapsed = collapse_loops(&text).expect("the quoted CJK loop must be detected");
            assert_eq!(collapsed.text, format!("前置き。{quoted}"));
            assert_eq!((collapsed.block_words, collapsed.copies), (11, 4));
        }
    }

    #[test]
    fn a_cjk_loop_ending_with_a_closing_bracket_collapses_to_one_copy() {
        let text = format!("そう言った{}", "「これはテストです。」".repeat(5));
        let collapsed = collapse_loops(&text).expect("the quoted Japanese loop must be detected");
        assert_eq!(collapsed.text, "そう言った「これはテストです。」");
        assert_eq!((collapsed.block_words, collapsed.copies), (11, 5));

        let prefix = format!("前置き{}", "今日はいい天気です。」".repeat(3));
        let collapsed = collapse_loops(&prefix).expect("the bracket-closed loop must be detected");
        assert_eq!(collapsed.text, "前置き今日はいい天気です。」");
        assert_eq!((collapsed.block_words, collapsed.copies), (11, 3));

        let four = format!("前置き{}", "今日はいい天気です。」".repeat(4));
        let collapsed = collapse_loops(&four).expect("the four-copy loop must be detected");
        assert_eq!(collapsed.text, "前置き今日はいい天気です。」");
        assert_eq!((collapsed.block_words, collapsed.copies), (11, 4));

        let quoted_prefix = format!("「前置き。」{}", "「今日はいい天気です。」".repeat(3));
        let collapsed =
            collapse_loops(&quoted_prefix).expect("the quoted-prefix loop must be detected");
        assert_eq!(collapsed.text, "「前置き。」「今日はいい天気です。」");
        assert_eq!((collapsed.block_words, collapsed.copies), (12, 3));
    }

    #[test]
    fn sentence_end_skips_cjk_closing_quotes_and_brackets() {
        assert!(ends_sentence("テストです。」"));
        assert!(ends_sentence("テストです。』"));
        assert!(ends_sentence("テストです。）"));
        assert!(ends_sentence("テストです。】"));
        assert!(ends_sentence("テストです。》"));
        assert!(ends_sentence("テストです。\u{201d}"));
        assert!(ends_sentence("テストです。\u{2019}"));
        assert!(ends_sentence("テストです。\u{ff02}"));
        assert!(ends_sentence("テストです。\u{ff07}"));
        assert!(!ends_sentence("テストです」"));
        assert!(!ends_sentence("テストです\u{201d}"));
    }

    #[test]
    fn a_word_mode_loop_ending_with_a_cjk_closer_anchors_at_the_block_start() {
        let text = format!("We said {}", ["Okay. テストです。」"; 8].join(" "));
        let collapsed = collapse_loops(&text).expect("the mixed-script loop must be detected");
        assert_eq!(collapsed.text, "We said Okay. テストです。」");
        assert_eq!((collapsed.block_words, collapsed.copies), (2, 8));
    }

    #[test]
    fn a_cjk_collapse_splices_without_inserting_a_space() {
        let partial = format!("{}テス", "テスト".repeat(8));
        let collapsed = collapse_loops(&partial).expect("the loop with a partial must be detected");
        assert_eq!(collapsed.text, "テストテス");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));

        let mid_text = format!("まえ{}あと", "テスト".repeat(8));
        let collapsed = collapse_loops(&mid_text).expect("the mid-text loop must be detected");
        assert_eq!(collapsed.text, "まえテストあと");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));

        let tail = format!("{}そのあと", "テスト".repeat(8));
        let collapsed =
            collapse_loops(&tail).expect("the loop before trailing text must be detected");
        assert_eq!(collapsed.text, "テストそのあと");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));
    }

    #[test]
    fn loops_in_halfwidth_katakana_ext_b_and_hangul_jamo_collapse_per_character() {
        let halfwidth = "ｱｲｳ".repeat(8);
        let collapsed = collapse_loops(&halfwidth).expect("halfwidth katakana must collapse");
        assert_eq!(collapsed.text, "ｱｲｳ");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));

        let extension_b = "\u{20000}\u{20001}\u{20002}".repeat(8);
        let collapsed = collapse_loops(&extension_b).expect("CJK extension B must collapse");
        assert_eq!(collapsed.text, "\u{20000}\u{20001}\u{20002}");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));

        let jamo = "ㅏㅑㅓ".repeat(8);
        let collapsed = collapse_loops(&jamo).expect("Hangul compatibility jamo must collapse");
        assert_eq!(collapsed.text, "ㅏㅑㅓ");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));
    }

    #[test]
    fn a_halfwidth_katakana_loop_with_an_ideographic_full_stop_collapses_per_character() {
        let halfwidth = "ｱｲｳ｡".repeat(8);
        let collapsed =
            collapse_loops(&halfwidth).expect("halfwidth katakana with ｡ must collapse");
        assert_eq!(collapsed.text, "ｱｲｳ｡");
        assert_eq!((collapsed.block_words, collapsed.copies), (4, 8));
    }

    #[test]
    fn cjk_extension_c_d_e_f_samples_collapse_per_character() {
        for sample in [
            "\u{2a700}\u{2a701}\u{2a702}",
            "\u{2b740}\u{2b741}\u{2b742}",
            "\u{2b820}\u{2b821}\u{2b822}",
            "\u{2ceb0}\u{2ceb1}\u{2ceb2}",
        ] {
            let collapsed =
                collapse_loops(&sample.repeat(8)).expect("CJK extension samples must collapse");
            assert_eq!(collapsed.text, sample);
            assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));
        }
    }

    #[test]
    fn the_cjk_extension_range_includes_2fa1f_and_excludes_2fa20() {
        assert!(contains_cjk("\u{2fa1f}"));
        let top = "\u{2fa1f}\u{2fa1e}\u{2fa1d}".repeat(8);
        let collapsed = collapse_loops(&top).expect("U+2FA1F is inside the CJK range");
        assert_eq!(collapsed.text, "\u{2fa1f}\u{2fa1e}\u{2fa1d}");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));

        assert!(!contains_cjk("\u{2fa20}"));
        assert_eq!(collapse_loops(&"\u{2fa20}\u{2fa21}\u{2fa22}".repeat(8)), None);
    }

    #[test]
    fn a_twelve_word_block_keeps_a_five_word_partial_and_drops_a_six_word_partial() {
        let block = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu.";
        let kept = format!("{} alpha beta gamma delta epsilon", [block; 3].join(" "));
        let collapsed = collapse_loops(&kept).expect("the three-copy loop must be detected");
        assert_eq!(collapsed.text, format!("{block} alpha beta gamma delta epsilon"));
        assert_eq!((collapsed.block_words, collapsed.copies), (12, 3));

        let dropped = format!("{} alpha beta gamma delta epsilon zeta", [block; 3].join(" "));
        let collapsed = collapse_loops(&dropped).expect("the three-copy loop must be detected");
        assert_eq!(collapsed.text, block);
        assert_eq!((collapsed.block_words, collapsed.copies), (12, 3));
    }

    #[test]
    fn a_six_word_block_keeps_a_three_word_partial() {
        let block = "one two three four five six.";
        let text = format!("{} one two three", [block; 4].join(" "));
        let collapsed = collapse_loops(&text).expect("the four-copy loop must be detected");
        assert_eq!(collapsed.text, format!("{block} one two three"));
        assert_eq!((collapsed.block_words, collapsed.copies), (6, 4));
    }

    #[test]
    fn sentence_end_skips_trailing_quotes_and_brackets() {
        assert!(ends_sentence("\"done.\""));
        assert!(ends_sentence("(done.)"));
        assert!(ends_sentence("'done.'"));
        assert!(ends_sentence("[done.]"));
        assert!(ends_sentence("done."));
        assert!(!ends_sentence("\"done\""));
        assert!(!ends_sentence("(done)"));
    }

    #[test]
    fn sentence_end_recognizes_question_and_exclamation_terminators() {
        for terminator in ['?', '!', '\u{ff01}', '\u{ff1f}'] {
            assert!(ends_sentence(&format!("done{terminator}")));
            assert!(ends_sentence(&format!("\"done{terminator}\"")));
            assert!(ends_sentence(&format!("(done{terminator})")));
            assert!(ends_sentence(&format!("テストです{terminator}」")));
            assert!(!ends_sentence(&format!("done{terminator} and")));
        }
    }

    #[test]
    fn halfwidth_ideographic_full_stop_is_a_sentence_terminator() {
        assert!(ends_sentence("テストです｡"));
        assert!(ends_sentence("テストです｡」"));
        assert!(!ends_sentence("テストです」"));

        let text = "I am still here｡ and now we are going to stop here｡ and now we are going to stop here｡ and now we are going to stop here｡ and now we are going to stop here｡ and now we are going.";
        let collapsed = collapse_loops(text).expect("a loop must be detected");
        assert_eq!(collapsed.text, "I am still here｡ and now we are going to stop here｡");
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 4));
    }

    #[test]
    fn a_rotated_question_or_exclamation_loop_anchors_at_the_sentence_boundary() {
        for terminator in ['?', '!'] {
            let text = format!(
                "I am still here{terminator} and now we are going to stop here{terminator} and now we are going to stop here{terminator} and now we are going to stop here{terminator} and now we are going to stop here{terminator} and now we are going."
            );
            let collapsed = collapse_loops(&text).expect("a loop must be detected");
            assert_eq!(
                collapsed.text,
                format!(
                    "I am still here{terminator} and now we are going to stop here{terminator}"
                )
            );
            assert_eq!((collapsed.block_words, collapsed.copies), (8, 4));
        }
    }

    #[test]
    fn a_cjk_loop_after_a_period_anchors_at_the_following_phase() {
        let repeated = "前置き。これはテストです。".repeat(4);
        let collapsed = collapse_loops(&repeated).expect("the repeated text must be detected");
        assert_eq!(collapsed.text, "前置き。これはテストです。");
        assert_eq!((collapsed.block_words, collapsed.copies), (13, 4));

        let prefixed = format!("前置き。{}", "これはテストです。".repeat(4));
        let collapsed = collapse_loops(&prefixed).expect("the prefixed loop must be detected");
        assert_eq!(collapsed.text, "前置き。これはテストです。");
        assert_eq!((collapsed.block_words, collapsed.copies), (9, 4));
    }

    #[test]
    fn char_mode_skips_latin_only_spans_in_mixed_script_text() {
        let mixed = format!("これは {}", ["I love you"; 3].join(" "));
        assert_eq!(collapse_loops(&mixed), None);
        assert_eq!(collapse_loops(&["I love you"; 3].join(" ")), None);

        let cjk = "これは".repeat(8);
        let collapsed = collapse_loops(&cjk).expect("a pure CJK loop must still collapse");
        assert_eq!(collapsed.text, "これは");
        assert_eq!((collapsed.block_words, collapsed.copies), (3, 8));
    }

    #[test]
    fn chinese_and_hangul_loops_collapse_per_character() {
        let chinese = "我们今天去公园。".repeat(5);
        let collapsed = collapse_loops(&chinese).expect("the Chinese loop must be detected");
        assert_eq!(collapsed.text, "我们今天去公园。");
        assert_eq!((collapsed.block_words, collapsed.copies), (8, 5));

        let hangul = "안녕하세요.".repeat(5);
        let collapsed = collapse_loops(&hangul).expect("the Hangul loop must be detected");
        assert_eq!(collapsed.text, "안녕하세요.");
        assert_eq!((collapsed.block_words, collapsed.copies), (6, 5));
    }
}
