//! AS-IS transcription of the extracted Bash parser
//! (`ref/js/modules/chunk-vjmsyfyw.js`): the lexer state (`Ne`), the
//! character classes (`Ie`, `Ee`, `ge`, `oe`, `O`, `B`, `E`, `Oe`, `Re`,
//! `De`), the position helpers (`n`, `L`, `ye`, `x`, `Ae`, `T`, `v`, `Ce`),
//! the tokenizer (`g`), the word parser and the statement parser. The JS
//! names are kept in comments against each item so the transcription can be
//! diffed against the source.

/// A heredoc tracked by the lexer (`e.L.heredocs` entries): the delimiter,
/// the `<<-` tab flag, whether the delimiter was quoted, and the body/end
/// byte offsets filled in by `Le`.
#[derive(Debug, Clone)]
pub(crate) struct HeredocSpec {
    pub(crate) delimiter: Vec<u16>,
    pub(crate) strip_tabs: bool,
    pub(crate) quoted: bool,
    pub(crate) body_start: usize,
    pub(crate) body_end: usize,
    pub(crate) end_start: usize,
    pub(crate) end_end: usize,
}

/// The lexer state (`Ne`): the source as UTF-16 code units (JS string
/// semantics), the code-unit index `i`, the UTF-8 byte offset `b`, the pending
/// heredocs, the lazily built byte table and the zsh `[[ ( ...` flag.
pub(crate) struct Lexer {
    pub(crate) units: Vec<u16>,
    pub(crate) len: usize,
    pub(crate) i: usize,
    pub(crate) b: usize,
    pub(crate) heredocs: Vec<HeredocSpec>,
    pub(crate) byte_table: Option<Vec<u32>>,
    pub(crate) zsh_cond_paren_diff: bool,
}

/// One token from `g`: `type` is the JS token type, `value` its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) kind: &'static str,
    pub(crate) value: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// `g`'s mode argument: `cmd` (command position, keyword operators recognized)
/// or `arg` (word position).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Cmd,
    Arg,
}

fn text(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn unit_is(unit: Option<u16>, character: char) -> bool {
    unit == Some(character as u16)
}

impl Lexer {
    /// `Ne`.
    pub(crate) fn new(src: &str) -> Self {
        let units: Vec<u16> = src.encode_utf16().collect();
        let len = units.len();
        Self {
            units,
            len,
            i: 0,
            b: 0,
            heredocs: Vec::new(),
            byte_table: None,
            zsh_cond_paren_diff: false,
        }
    }

    /// `n`: advance one code unit, updating the byte offset. A high surrogate
    /// consumes its pair and counts four bytes; a lone low surrogate three.
    pub(crate) fn advance(&mut self) {
        if self.i >= self.len {
            return;
        }
        let unit = u32::from(self.units[self.i]);
        self.i += 1;
        if unit < 128 {
            self.b += 1;
        } else if unit < 2048 {
            self.b += 2;
        } else if (0xD800..=0xDBFF).contains(&unit) {
            self.b += 4;
            self.i += 1;
        } else {
            self.b += 3;
        }
    }

    /// `L`: the code unit at `i + off`, or none past the end.
    pub(crate) fn at(&self, off: usize) -> Option<u16> {
        self.i.checked_add(off).and_then(|index| self.units.get(index)).copied()
    }

    /// `Ie`: word characters.
    fn is_word(unit: u16) -> bool {
        let character = char::from_u32(u32::from(unit));
        let Some(character) = character else {
            return unit >= 0x80;
        };
        character.is_ascii_alphanumeric()
            || matches!(
                character,
                '_' | '/'
                    | '.'
                    | '-'
                    | '+'
                    | ':'
                    | '@'
                    | '%'
                    | ','
                    | '~'
                    | '^'
                    | '?'
                    | '*'
                    | '!'
                    | '='
                    | '['
                    | ']'
            )
            || unit >= 0x80
    }

    /// `Ee`: a word character or a backslash.
    fn is_escaped_word(unit: u16) -> bool {
        Self::is_word(unit) || unit_is(Some(unit), '\\')
    }

    /// `ge`: shell separators.
    fn is_separator(unit: Option<u16>) -> bool {
        match unit {
            None => true,
            Some(unit) => {
                let character = char::from_u32(u32::from(unit));
                match character {
                    Some(' ' | '\t' | '\n' | '\r' | ';' | '&' | '|' | '(' | ')' | '<' | '>') => {
                        true
                    }
                    Some(_) | None => false,
                }
            }
        }
    }

    /// `O`: an identifier start.
    fn is_letter(unit: Option<u16>) -> bool {
        match unit.and_then(|unit| char::from_u32(u32::from(unit))) {
            Some(character) => character.is_ascii_alphabetic() || character == '_',
            None => false,
        }
    }

    /// `B`: an identifier start or digit.
    fn is_name(unit: Option<u16>) -> bool {
        Self::is_letter(unit)
            || unit.is_some_and(|unit| {
                char::from_u32(u32::from(unit)).is_some_and(|c| c.is_ascii_digit())
            })
    }

    /// `E`: a digit.
    fn is_digit(unit: Option<u16>) -> bool {
        unit.is_some_and(|unit| char::from_u32(u32::from(unit)).is_some_and(|c| c.is_ascii_digit()))
    }

    /// `Oe`: a hex digit.
    fn is_hex(unit: Option<u16>) -> bool {
        unit.is_some_and(|unit| {
            char::from_u32(u32::from(unit)).is_some_and(|c| c.is_ascii_hexdigit())
        })
    }

    /// `Re`: an identifier start, a digit or `@`.
    fn is_name_or_at(unit: Option<u16>) -> bool {
        Self::is_name(unit) || unit_is(unit, '@')
    }

    /// `De`: heredoc delimiter characters.
    fn is_delimiter_char(unit: Option<u16>) -> bool {
        match unit {
            None => false,
            Some(unit) => {
                let character = char::from_u32(u32::from(unit));
                match character {
                    Some(
                        ' ' | '\t' | '\n' | '<' | '>' | '|' | '&' | ';' | '(' | ')' | '\'' | '"'
                        | '`' | '\\',
                    ) => false,
                    Some(_) | None => true,
                }
            }
        }
    }

    /// `x`: skip spaces, tabs and CRs, consuming escaped newlines.
    pub(crate) fn skip_blanks(&mut self) {
        while self.i < self.len {
            let unit = self.units[self.i];
            if unit_is(Some(unit), ' ') || unit_is(Some(unit), '\t') || unit_is(Some(unit), '\r') {
                self.advance();
            } else if unit_is(Some(unit), '\\') && unit_is(self.at(1), '\n') {
                self.advance();
                self.advance();
            } else {
                break;
            }
        }
    }

    /// `Ae`: skip spaces and tabs, consuming escaped newlines.
    pub(crate) fn skip_spaces(&mut self) {
        while self.i < self.len {
            let unit = self.units[self.i];
            if unit_is(Some(unit), ' ') || unit_is(Some(unit), '\t') {
                self.advance();
            } else if unit_is(Some(unit), '\\') && unit_is(self.at(1), '\n') {
                self.advance();
                self.advance();
            } else {
                break;
            }
        }
    }

    /// `ye`: the byte offset of a code-unit index, building the table once.
    pub(crate) fn byte_at(&mut self, index: usize) -> u32 {
        if self.byte_table.is_none() {
            let mut table = vec![0u32; self.len + 1];
            let mut bytes = 0u32;
            let mut at = 0usize;
            while at < self.len {
                table[at] = bytes;
                let unit = u32::from(self.units[at]);
                if unit < 128 {
                    bytes += 1;
                    at += 1;
                } else if unit < 2048 {
                    bytes += 2;
                    at += 1;
                } else if (0xD800..=0xDBFF).contains(&unit) {
                    table[at + 1] = bytes + 2;
                    bytes += 4;
                    at += 2;
                } else {
                    bytes += 3;
                    at += 1;
                }
            }
            table[self.len] = bytes;
            self.byte_table = Some(table);
        }
        let Some(table) = self.byte_table.as_ref() else {
            return 0;
        };
        table.get(index).copied().unwrap_or(*table.last().unwrap_or(&0))
    }

    /// `T`: the combined position (`b * 67108864 + i`).
    pub(crate) fn position(&self) -> u64 {
        self.b as u64 * 67_108_864 + self.i as u64
    }

    /// `v`: restore `i` and `b` from a combined position.
    pub(crate) fn restore(&mut self, position: u64) {
        let block = position / 67_108_864;
        self.i = usize::try_from(position - block * 67_108_864).unwrap_or_default();
        self.b = usize::try_from(block).unwrap_or_default();
    }

    /// `g`: the tokenizer.
    pub(crate) fn token(&mut self, mode: Mode) -> Token {
        self.skip_blanks();
        let start = self.b;
        if self.i >= self.len {
            let end = self.b;
            return Token { kind: "EOF", value: String::new(), start, end };
        }
        let s = self.at(0);
        let next = self.at(1);
        let second = self.at(2);
        if unit_is(s, '\n') {
            self.advance();
            return Token { kind: "NEWLINE", value: "\n".to_owned(), start, end: self.b };
        }
        if unit_is(s, '#') {
            let previous = if self.i > 0 { self.units.get(self.i - 1).copied() } else { None };
            let opens = match previous {
                None => true,
                Some(unit) => char::from_u32(u32::from(unit))
                    .is_some_and(|character| " \t\n;&|<>()`".contains(character)),
            };
            if opens {
                let begin = self.i;
                while self.i < self.len && !unit_is(self.at(0), '\n') {
                    self.advance();
                }
                return Token {
                    kind: "COMMENT",
                    value: text(&self.units[begin..self.i]),
                    start,
                    end: self.b,
                };
            }
        }
        let operator = |lexer: &mut Self, kind: &'static str, length: usize| {
            let begin = lexer.i;
            for _ in 0..length {
                lexer.advance();
            }
            Token { kind, value: text(&lexer.units[begin..lexer.i]), start, end: lexer.b }
        };
        if unit_is(s, '&') && unit_is(next, '&') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '|') && unit_is(next, '|') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '|') && unit_is(next, '&') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, ';') && unit_is(next, ';') && unit_is(second, '&') {
            return operator(self, "OP", 3);
        }
        if unit_is(s, ';') && unit_is(next, ';') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, ';') && unit_is(next, '&') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '>') && unit_is(next, '>') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '>') && unit_is(next, '&') && unit_is(second, '-') {
            return operator(self, "OP", 3);
        }
        if unit_is(s, '>') && unit_is(next, '&') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '>') && unit_is(next, '|') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '&') && unit_is(next, '>') && unit_is(second, '>') {
            return operator(self, "OP", 3);
        }
        if unit_is(s, '&') && unit_is(next, '>') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '<') && unit_is(next, '<') && unit_is(second, '<') {
            return operator(self, "OP", 3);
        }
        if unit_is(s, '<') && unit_is(next, '<') && unit_is(second, '-') {
            return operator(self, "OP", 3);
        }
        if unit_is(s, '<') && unit_is(next, '<') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '<') && unit_is(next, '&') && unit_is(second, '-') {
            return operator(self, "OP", 3);
        }
        if unit_is(s, '<') && unit_is(next, '&') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, '<') && unit_is(next, '(') {
            return operator(self, "LT_PAREN", 2);
        }
        if unit_is(s, '>') && unit_is(next, '(') {
            return operator(self, "GT_PAREN", 2);
        }
        if unit_is(s, '(') && unit_is(next, '(') {
            return operator(self, "OP", 2);
        }
        if unit_is(s, ')') && unit_is(next, ')') {
            return operator(self, "OP", 2);
        }
        if matches!(
            s.and_then(|unit| char::from_u32(u32::from(unit))),
            Some('|' | '&' | ';' | '>' | '<' | '(' | ')')
        ) {
            return operator(self, "OP", 1);
        }
        if mode == Mode::Cmd {
            // A `[[ ( ...` or `[ ( ...` condition sets the zsh flag.
            if unit_is(s, '[') {
                let escaped_newline = std::cell::Cell::new(false);
                let skip = |lexer: &Self, mut unit_index: usize| {
                    loop {
                        if lexer.units.get(unit_index) != Some(&u16::from(b'\\')) {
                            break;
                        }
                        if lexer.units.get(unit_index + 1) == Some(&u16::from(b'\n')) {
                            unit_index += 2;
                            escaped_newline.set(true);
                        } else if lexer.units.get(unit_index + 1) == Some(&u16::from(b'\r'))
                            && lexer.units.get(unit_index + 2) == Some(&u16::from(b'\n'))
                        {
                            unit_index += 3;
                            escaped_newline.set(true);
                        } else {
                            break;
                        }
                    }
                    unit_index
                };
                let first = skip(self, self.i + 1);
                if self.units.get(first) == Some(&u16::from(b'[')) {
                    let after = skip(self, first + 1);
                    if escaped_newline.get() && self.units.get(after) == Some(&u16::from(b'(')) {
                        self.zsh_cond_paren_diff = true;
                    }
                }
            }
            let spaced = is_space_tab_newline_or(self.at(2));
            if unit_is(s, '[') && unit_is(next, '[') && spaced {
                if unit_is(second, '(') {
                    self.zsh_cond_paren_diff = true;
                }
                return operator(self, "OP", 2);
            }
            if unit_is(s, '[') {
                return operator(self, "OP", 1);
            }
            if unit_is(s, '{') && is_space_tab_newline(self.at(1)) {
                return operator(self, "OP", 1);
            }
            if unit_is(s, '}') {
                return operator(self, "OP", 1);
            }
            if unit_is(s, '!') && is_space_tab(self.at(1)) {
                return operator(self, "OP", 1);
            }
        }
        if unit_is(s, '"') {
            return operator(self, "DQUOTE", 1);
        }
        if unit_is(s, '\'') {
            let begin = self.i;
            self.advance();
            while self.i < self.len && !unit_is(self.at(0), '\'') {
                self.advance();
            }
            if self.i < self.len {
                self.advance();
            }
            return Token {
                kind: "SQUOTE",
                value: text(&self.units[begin..self.i]),
                start,
                end: self.b,
            };
        }
        if unit_is(s, '$') {
            if unit_is(next, '(') && unit_is(second, '(') {
                return operator(self, "DOLLAR_DPAREN", 3);
            }
            if unit_is(next, '(') {
                return operator(self, "DOLLAR_PAREN", 2);
            }
            if unit_is(next, '{') {
                return operator(self, "DOLLAR_BRACE", 2);
            }
            if unit_is(next, '\'') {
                let begin = self.i;
                self.advance();
                self.advance();
                while self.i < self.len && !unit_is(self.at(0), '\'') {
                    if unit_is(self.at(0), '\\') && self.i + 1 < self.len {
                        self.advance();
                    }
                    self.advance();
                }
                if self.i < self.len {
                    self.advance();
                }
                return Token {
                    kind: "ANSI_C",
                    value: text(&self.units[begin..self.i]),
                    start,
                    end: self.b,
                };
            }
            return operator(self, "DOLLAR", 1);
        }
        if unit_is(s, '`') {
            return operator(self, "BACKTICK", 1);
        }
        if Self::is_digit(s) {
            let mut end = self.i;
            while end < self.len && Self::is_digit(Some(self.units[end])) {
                end += 1;
            }
            let following = self.units.get(end).copied();
            if unit_is(following, '>') || unit_is(following, '<') {
                let begin = self.i;
                while self.i < end {
                    self.advance();
                }
                return Token {
                    kind: "WORD",
                    value: text(&self.units[begin..self.i]),
                    start,
                    end: self.b,
                };
            }
        }
        if matches!(s, Some(unit) if Self::is_escaped_word(unit))
            || unit_is(s, '{')
            || unit_is(s, '}')
        {
            let begin = self.i;
            while self.i < self.len {
                let unit = self.units[self.i];
                if unit_is(Some(unit), '\\') {
                    if self.i + 1 >= self.len {
                        break;
                    }
                    if unit_is(self.at(1), '\n') {
                        self.advance();
                        self.advance();
                        continue;
                    }
                    self.advance();
                    self.advance();
                    continue;
                }
                let character = char::from_u32(u32::from(unit));
                let word = Self::is_word(unit)
                    || unit_is(Some(unit), '{')
                    || unit_is(Some(unit), '}')
                    || unit_is(Some(unit), '#');
                if !word {
                    break;
                }
                let _ = character;
                self.advance();
            }
            if self.i > begin {
                let value = text(&self.units[begin..self.i]);
                let kinds = if is_number_text(&value) { "NUMBER" } else { "WORD" };
                return Token { kind: kinds, value, start, end: self.b };
            }
        }
        let begin = self.i;
        self.advance();
        Token { kind: "WORD", value: text(&self.units[begin..self.i]), start, end: self.b }
    }
}

fn is_space_tab(unit: Option<u16>) -> bool {
    unit_is(unit, ' ') || unit_is(unit, '\t')
}

fn is_space_tab_newline(unit: Option<u16>) -> bool {
    is_space_tab(unit) || unit_is(unit, '\n')
}

fn is_space_tab_newline_or(unit: Option<u16>) -> bool {
    is_space_tab_newline(unit) || unit.is_none()
}

/// `/^-?\d+$/` from the tokenizer.
fn is_number_text(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// A parsed node (`a`'s object): the JS kind string, the text between the
/// byte offsets, and the children.
///
/// `Drop`, `Clone`, `PartialEq` and `Debug` are iterative over an explicit
/// stack: a deeply nested command produces thousands of nested nodes, which
/// would overflow a 2 MiB worker stack in the derived recursive impls.
pub struct Node {
    pub kind: String,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub children: Vec<Node>,
}

impl Drop for Node {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.children);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.children);
            drop(node);
        }
    }
}

impl Clone for Node {
    fn clone(&self) -> Self {
        fn shell(node: &Node) -> Node {
            Node {
                kind: node.kind.clone(),
                text: node.text.clone(),
                start: node.start,
                end: node.end,
                children: Vec::new(),
            }
        }
        let mut nodes: Vec<Option<Node>> = vec![Some(shell(self))];
        let mut links: Vec<Vec<usize>> = vec![Vec::new()];
        let mut pending: Vec<(&Node, usize)> = vec![(self, 0)];
        while let Some((source, index)) = pending.pop() {
            let mut children = Vec::with_capacity(source.children.len());
            for child in &source.children {
                let child_index = nodes.len();
                nodes.push(Some(shell(child)));
                links.push(Vec::new());
                children.push(child_index);
                pending.push((child, child_index));
            }
            links[index] = children;
        }
        // Rebuild bottom-up: every child's index is larger than its parent's,
        // so processing in reverse moves each finished subtree into its one
        // parent exactly once.
        for index in (0..nodes.len()).rev() {
            let mut children = Vec::with_capacity(links[index].len());
            for child_index in links[index].iter().copied() {
                if let Some(child) = nodes[child_index].take() {
                    children.push(child);
                }
            }
            if let Some(node) = nodes[index].as_mut() {
                node.children = children;
            }
        }
        match nodes.first_mut().and_then(Option::take) {
            Some(node) => node,
            None => shell(self),
        }
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((left, right)) = stack.pop() {
            if left.kind != right.kind
                || left.text != right.text
                || left.start != right.start
                || left.end != right.end
                || left.children.len() != right.children.len()
            {
                return false;
            }
            for (left_child, right_child) in left.children.iter().zip(&right.children) {
                stack.push((left_child, right_child));
            }
        }
        true
    }
}

enum DebugTask<'a> {
    Node(&'a Node, usize),
    InlineList(&'a [Node], usize),
    InlineClose,
    AlternateList(&'a [Node], usize, usize),
    AlternateCloseChildren(usize),
}

fn debug_indent(f: &mut std::fmt::Formatter<'_>, depth: usize) -> std::fmt::Result {
    for _ in 0..depth {
        f.write_str("    ")?;
    }
    Ok(())
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let alternate = f.alternate();
        let mut stack = vec![DebugTask::Node(self, 0)];
        while let Some(task) = stack.pop() {
            match task {
                DebugTask::Node(node, depth) => {
                    if alternate {
                        f.write_str("Node {\n")?;
                        debug_indent(f, depth + 1)?;
                        f.write_str("kind: ")?;
                        std::fmt::Debug::fmt(&node.kind, f)?;
                        f.write_str(",\n")?;
                        debug_indent(f, depth + 1)?;
                        f.write_str("text: ")?;
                        std::fmt::Debug::fmt(&node.text, f)?;
                        f.write_str(",\n")?;
                        debug_indent(f, depth + 1)?;
                        f.write_str("start: ")?;
                        std::fmt::Debug::fmt(&node.start, f)?;
                        f.write_str(",\n")?;
                        debug_indent(f, depth + 1)?;
                        f.write_str("end: ")?;
                        std::fmt::Debug::fmt(&node.end, f)?;
                        f.write_str(",\n")?;
                        debug_indent(f, depth + 1)?;
                        if node.children.is_empty() {
                            f.write_str("children: [],\n")?;
                            debug_indent(f, depth)?;
                            f.write_str("}")?;
                        } else {
                            f.write_str("children: [\n")?;
                            stack.push(DebugTask::AlternateCloseChildren(depth));
                            stack.push(DebugTask::AlternateList(&node.children, depth + 2, 0));
                        }
                    } else {
                        f.write_str("Node { kind: ")?;
                        std::fmt::Debug::fmt(&node.kind, f)?;
                        f.write_str(", text: ")?;
                        std::fmt::Debug::fmt(&node.text, f)?;
                        f.write_str(", start: ")?;
                        std::fmt::Debug::fmt(&node.start, f)?;
                        f.write_str(", end: ")?;
                        std::fmt::Debug::fmt(&node.end, f)?;
                        f.write_str(", children: [")?;
                        stack.push(DebugTask::InlineClose);
                        stack.push(DebugTask::InlineList(&node.children, 0));
                    }
                }
                DebugTask::InlineList(children, index) => {
                    if let Some(child) = children.get(index) {
                        if index > 0 {
                            f.write_str(", ")?;
                        }
                        if index + 1 < children.len() {
                            stack.push(DebugTask::InlineList(children, index + 1));
                        }
                        stack.push(DebugTask::Node(child, 0));
                    }
                }
                DebugTask::InlineClose => f.write_str("] }")?,
                DebugTask::AlternateList(children, depth, index) => {
                    if index == 0 {
                        debug_indent(f, depth)?;
                    } else {
                        f.write_str(",\n")?;
                        if index < children.len() {
                            debug_indent(f, depth)?;
                        }
                    }
                    if let Some(child) = children.get(index) {
                        stack.push(DebugTask::AlternateList(children, depth, index + 1));
                        stack.push(DebugTask::Node(child, depth));
                    }
                }
                DebugTask::AlternateCloseChildren(depth) => {
                    debug_indent(f, depth + 1)?;
                    f.write_str("],\n")?;
                    debug_indent(f, depth)?;
                    f.write_str("}")?;
                }
            }
        }
        Ok(())
    }
}

/// The stack the recursive parser and analyzer run on. The reference's JS
/// stack handles thousands of nested constructs (measured: a removal inside
/// 1,000 nested subshells is still found); the default Rust stack does not.
const PARSER_STACK_SIZE: usize = 1024 * 1024 * 1024;

/// The parser worker could not be started, or a parse job could not be
/// delivered to it or read back. A safety gate must fail closed on this
/// rather than treating the command as unparsable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the bash parser worker is unavailable")]
pub struct ParserUnavailable;

/// One job the persistent parser worker runs: a closure that owns its input
/// and sends its result back to the caller on its own channel.
pub(crate) type ParserJob = Box<dyn FnOnce() + Send>;

/// One parser worker slot: the cached job sender and the spawner that fills
/// it. A worker is created either as the process-wide [`PARSER_WORKER`] or
/// locally so tests can drive the parser's failure paths without touching the
/// global worker.
pub(crate) struct ParserWorker {
    slot: std::sync::Mutex<Option<std::sync::mpsc::Sender<ParserJob>>>,
    spawn: Box<dyn Fn() -> Option<std::sync::mpsc::Sender<ParserJob>> + Send + Sync>,
}

impl ParserWorker {
    pub(crate) fn new(
        spawn: impl Fn() -> Option<std::sync::mpsc::Sender<ParserJob>> + Send + Sync + 'static,
    ) -> Self {
        Self { slot: std::sync::Mutex::new(None), spawn: Box::new(spawn) }
    }

    /// Sends one job to the cached worker, spawning it when absent and
    /// respawning it once when the cached worker thread has died. A spawn or
    /// second send failure is [`ParserUnavailable`].
    fn dispatch(&self, mut job: ParserJob) -> Result<(), ParserUnavailable> {
        let mut cached = match self.slot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        for attempt in 0..2 {
            if cached.is_none() {
                *cached = (self.spawn)();
            }
            let Some(sender) = cached.as_ref() else {
                return Err(ParserUnavailable);
            };
            match sender.send(job) {
                Ok(()) => return Ok(()),
                Err(std::sync::mpsc::SendError(returned)) => {
                    // The worker thread is gone: forget the dead sender and give
                    // a fresh worker one chance.
                    job = returned;
                    *cached = None;
                    if attempt == 1 {
                        return Err(ParserUnavailable);
                    }
                }
            }
        }
        Err(ParserUnavailable)
    }

    /// Runs a recursive parse or tree walk on this worker's thread, which
    /// carries the reference's depth budget. A panic inside the job is the
    /// reference's caught parser throw (`$e` returns null), so it yields
    /// `fallback` instead of escaping the worker. `Err(ParserUnavailable)`
    /// means no worker could run the job.
    pub(crate) fn run<T: Send + 'static>(
        &self,
        fallback: T,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, ParserUnavailable> {
        let (result_sender, result_receiver) =
            std::sync::mpsc::sync_channel::<std::thread::Result<T>>(1);
        let job: ParserJob = Box::new(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = result_sender.send(result);
        });
        self.dispatch(job)?;
        match result_receiver.recv() {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Ok(fallback),
            Err(_) => Err(ParserUnavailable),
        }
    }
}

/// The persistent parser worker's slot. The worker thread is spawned on the
/// first job and reused for every later parse or classify; when the thread
/// dies the cached sender's send fails and the next caller respawns it once.
pub(crate) static PARSER_WORKER: std::sync::LazyLock<ParserWorker> =
    std::sync::LazyLock::new(|| ParserWorker::new(spawn_parser_worker));

/// Spawns the persistent parser worker thread and returns its job sender.
pub(crate) fn spawn_parser_worker() -> Option<std::sync::mpsc::Sender<ParserJob>> {
    let (sender, receiver) = std::sync::mpsc::channel::<ParserJob>();
    let spawned = std::thread::Builder::new()
        .name("forge-bash-parser".to_owned())
        .stack_size(PARSER_STACK_SIZE)
        .spawn(move || {
            for job in receiver {
                job();
            }
        });
    match spawned {
        Ok(_handle) => Some(sender),
        Err(error) => {
            tracing::warn!(
                target: "forge_tools::native::bash",
                event_name = "bash_parser_worker_unavailable",
                %error,
                "the bash parser worker could not start"
            );
            None
        }
    }
}

/// Runs a recursive parse or tree walk on the persistent parser worker
/// thread, which carries the reference's depth budget. A panic inside the
/// job is the reference's caught parser throw (`$e` returns null), so it
/// yields `fallback` instead of escaping the worker. `Err(ParserUnavailable)`
/// means no worker could run the job.
pub(crate) fn with_parser_stack<T: Send + 'static>(
    fallback: T,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ParserUnavailable> {
    PARSER_WORKER.run(fallback, f)
}

/// [`with_parser_stack`] on an explicit worker.
pub(crate) fn with_parser_stack_on<T: Send + 'static>(
    worker: &ParserWorker,
    fallback: T,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ParserUnavailable> {
    worker.run(fallback, f)
}

/// [`Parser::parse`] on an explicit parser worker.
pub(crate) fn parse_with(worker: &ParserWorker, source: &str) -> Option<Node> {
    Parser::try_parse_with(worker, source).unwrap_or(None)
}

/// The parser state (`$e`'s object).
pub struct Parser {
    lexer: Lexer,
    src: String,
    src_bytes: usize,
    is_ascii: bool,
    node_count: usize,
    aborted: bool,
    in_backtick: usize,
    in_dquote: usize,
    stop_token: Option<&'static str>,
    zsh_brace_diff: bool,
}

/// The JS throw: `$e` catches it and returns null.
#[derive(Debug)]
pub(crate) struct Abort;

impl Parser {
    /// `Be`: the node budget. It is deterministic for a given input; a
    /// wall-clock limit would make the parser abort under load, which drops
    /// the removal guard (fail-open, measured 2026-11-16).
    fn budget(&mut self) -> Result<(), Abort> {
        self.node_count += 1;
        if self.node_count > 50_000 {
            self.aborted = true;
            return Err(Abort);
        }
        Ok(())
    }

    /// `a`: a node over a byte span.
    fn node(
        &mut self,
        kind: &str,
        start: usize,
        end: usize,
        children: Vec<Node>,
    ) -> Result<Node, Abort> {
        self.budget()?;
        let text = self.text(start, end);
        Ok(Node { kind: kind.to_owned(), text, start, end, children })
    }

    /// `y`: a node from a token's span.
    fn token_node(&mut self, kind: &str, token: &Token) -> Result<Node, Abort> {
        self.node(kind, token.start, token.end, Vec::new())
    }

    /// `K`: the source text between two byte offsets.
    fn text(&mut self, start: usize, end: usize) -> String {
        if self.is_ascii {
            return self.src.get(start..end).unwrap_or_default().to_owned();
        }
        self.lexer.byte_at(0);
        let Some(table) = self.lexer.byte_table.as_ref() else {
            return String::new();
        };
        let find = |byte: usize| -> usize {
            let mut low = 0usize;
            let mut high = table.len().saturating_sub(1);
            while low < high {
                let middle = usize::midpoint(low, high);
                if (table[middle] as usize) < byte {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            low
        };
        let first = find(start);
        let last = find(end).max(first);
        String::from_utf16_lossy(&self.lexer.units[first..last])
    }

    /// `x`.
    fn skip(&mut self) {
        self.lexer.skip_blanks();
    }

    /// `Ae`.
    fn skip_spaces(&mut self) {
        self.lexer.skip_spaces();
    }

    fn peek(&self, off: usize) -> Option<char> {
        self.lexer.at(off).and_then(|unit| char::from_u32(u32::from(unit)))
    }

    fn unit(&self, off: usize) -> Option<u16> {
        self.lexer.at(off)
    }

    fn position(&self) -> u64 {
        self.lexer.position()
    }

    fn restore(&mut self, position: u64) {
        self.lexer.restore(position);
    }

    fn byte_offset(&self) -> usize {
        self.lexer.b
    }

    fn next_token(&mut self, mode: Mode) -> Token {
        self.lexer.token(mode)
    }

    fn advance(&mut self) {
        self.lexer.advance();
    }

    fn at_end(&self) -> bool {
        self.lexer.i >= self.lexer.len
    }

    /// `V`: whether the cursor sits at a stop token.
    fn at_stop(&self, token: &str) -> bool {
        let current = self.peek(0);
        match token {
            "))" => current == Some(')') && self.peek(1) == Some(')'),
            ")" => current == Some(')'),
            ";" => current == Some(';'),
            ":" => current == Some(':'),
            "]" => current == Some(']'),
            "}" => current == Some('}'),
            ":}" => current == Some(':') || current == Some('}'),
            _ => current.is_none() || current == Some('\n'),
        }
    }

    /// The word parser alone, for the word-level oracle.
    #[cfg(test)]
    pub fn parse_word(source: &str) -> Option<Node> {
        let units: Vec<u16> = source.encode_utf16().collect();
        let src_bytes = byte_len(&units);
        let mut parser = Parser {
            lexer: Lexer::new(source),
            src: source.to_owned(),
            src_bytes,
            is_ascii: src_bytes == source.len(),
            node_count: 0,
            aborted: false,
            in_backtick: 0,
            in_dquote: 0,
            stop_token: None,
            zsh_brace_diff: false,
        };
        parser.skip();
        parser.word(Mode::Arg).ok().flatten()
    }

    /// `$e`: parse the source, failing closed when the parser worker cannot
    /// run the job.
    ///
    /// The reference's JS stack handles thousands of nested constructs; the
    /// default Rust stack does not. Parsing runs on the persistent parser
    /// worker thread with a large stack so the supported depth matches the
    /// reference. The parser is deterministic: its only abort is the node
    /// budget, like the reference's resource limit. A wall-clock deadline is
    /// not in the reference (its `parseCommandRaw` has no timer), and a
    /// load-induced deadline abort silently dropped the removal guard
    /// (measured 2026-11-16), so there is none here.
    ///
    /// `Ok(None)` is the parse abort; `Err(ParserUnavailable)` means the
    /// worker could not be started or reached, which a safety gate must treat
    /// as "the command could not be analyzed" rather than as a parse abort.
    pub fn try_parse(source: &str) -> Result<Option<Node>, ParserUnavailable> {
        let source = source.to_owned();
        with_parser_stack(None, move || Self::parse_inner(&source))
    }

    /// [`Self::try_parse`] on an explicit parser worker.
    pub(crate) fn try_parse_with(
        worker: &ParserWorker,
        source: &str,
    ) -> Result<Option<Node>, ParserUnavailable> {
        let source = source.to_owned();
        with_parser_stack_on(worker, None, move || Self::parse_inner(&source))
    }

    /// `$e`: parse the source, treating an unavailable parser as a parse
    /// abort. Textual callers use this; a safety gate must use
    /// [`Self::try_parse`].
    pub fn parse(source: &str) -> Option<Node> {
        parse_with(&PARSER_WORKER, source)
    }

    /// The parser proper, on the caller's stack.
    pub(crate) fn parse_inner(source: &str) -> Option<Node> {
        let units: Vec<u16> = source.encode_utf16().collect();
        let src_bytes = byte_len(&units);
        if src_bytes >= 67_108_864 {
            return None;
        }
        let mut parser = Parser {
            lexer: Lexer::new(source),
            src: source.to_owned(),
            src_bytes,
            is_ascii: src_bytes == source.len(),
            node_count: 0,
            aborted: false,
            in_backtick: 0,
            in_dquote: 0,
            stop_token: None,
            zsh_brace_diff: false,
        };
        let tree = parser.program().ok()?;
        if parser.aborted {
            return None;
        }
        if parser.zsh_brace_diff || parser.lexer.zsh_cond_paren_diff {
            let start = tree.start;
            let end = tree.end;
            return Some(Node {
                kind: "ERROR".to_owned(),
                text: parser.text(start, end),
                start,
                end,
                children: vec![tree],
            });
        }
        Some(tree)
    }

    /// `Me`: the program.
    fn program(&mut self) -> Result<Node, Abort> {
        let mut children = Vec::new();
        self.skip();
        loop {
            let position = self.position();
            let peeked = self.peek(0);
            let token = self.next_token(Mode::Cmd);
            if token.kind == "NEWLINE" {
                self.skip();
                continue;
            }
            self.restore(position);
            let _ = peeked;
            break;
        }
        let start = self.byte_offset();
        while !self.at_end() {
            let position = self.position();
            let token = self.next_token(Mode::Cmd);
            match token.kind {
                "EOF" => break,
                "NEWLINE" => continue,
                "COMMENT" => {
                    children.push(self.token_node("comment", &token)?);
                    continue;
                }
                _ => {}
            }
            self.restore(position);
            let statements = self.statement_list(None)?;
            if statements.is_empty() {
                let token = self.next_token(Mode::Cmd);
                if token.kind == "EOF" {
                    break;
                }
                if token.kind == "OP" && token.value == ";;" && !children.is_empty() {
                    continue;
                }
                children.push(self.node("ERROR", token.start, token.end, Vec::new())?);
                continue;
            }
            for statement in statements {
                children.push(statement);
            }
        }
        let end = if children.is_empty() {
            start
        } else {
            children.last().map_or(start, |child| child.end)
        };
        let end = if end == start { self.src_bytes } else { end };
        self.node("program", start, end, children)
    }

    /// `D`: statements until a stop token, with the `;`/`&` separators.
    fn statement_list(&mut self, until: Option<&'static str>) -> Result<Vec<Node>, Abort> {
        let mut children = Vec::new();
        loop {
            self.skip();
            let position = self.position();
            let token = self.next_token(Mode::Cmd);
            match token.kind {
                "EOF" => {
                    self.restore(position);
                    break;
                }
                "NEWLINE" => {
                    if !self.lexer.heredocs.is_empty() {
                        self.heredoc_bodies()?;
                    }
                    continue;
                }
                "COMMENT" => {
                    children.push(self.token_node("comment", &token)?);
                    continue;
                }
                _ => {}
            }
            if let Some(stop) = until
                && token.kind == "OP"
                && token.value == stop
            {
                self.restore(position);
                break;
            }
            if token.kind == "OP"
                && matches!(
                    token.value.as_str(),
                    ")" | "}" | ";;" | ";&" | ";;&" | "))" | "]]" | "]"
                )
            {
                self.restore(position);
                break;
            }
            if token.kind == "BACKTICK" && self.in_backtick > 0 {
                self.restore(position);
                break;
            }
            if token.kind == "WORD"
                && matches!(
                    token.value.as_str(),
                    "then" | "elif" | "else" | "fi" | "do" | "done" | "esac"
                )
            {
                self.restore(position);
                break;
            }
            self.restore(position);
            let Some(and_or) = self.and_or_list()? else {
                break;
            };
            children.push(and_or);
            self.skip();
            let after = self.position();
            let separator = self.next_token(Mode::Cmd);
            if separator.kind == "OP" && (separator.value == ";" || separator.value == "&") {
                let separator_node = self.token_node(&separator.value, &separator)?;
                let saved = self.position();
                let _ = self.next_token(Mode::Cmd);
                self.restore(saved);
                children.push(separator_node);
            } else if separator.kind == "NEWLINE" {
                if !self.lexer.heredocs.is_empty() {
                    self.heredoc_bodies()?;
                }
            } else {
                self.restore(after);
            }
        }
        Ok(children)
    }

    /// `Te`: an and-or list.
    fn and_or_list(&mut self) -> Result<Option<Node>, Abort> {
        let Some(mut first) = self.pipeline()? else {
            return Ok(None);
        };
        loop {
            let position = self.position();
            let token = self.next_token(Mode::Cmd);
            if token.kind == "OP" && (token.value == "&&" || token.value == "||") {
                let separator = self.token_node(&token.value, &token)?;
                self.skip_newlines();
                let Some(right) = self.pipeline()? else {
                    let end = separator.end;
                    let start = first.start;
                    first = self.node("ERROR", start, end, vec![first, separator])?;
                    break;
                };
                if right.kind == "redirected_statement" && right.children.len() >= 2 {
                    let start = first.start;
                    let command = right.children[0].clone();
                    let redirects = right.children[1..].to_vec();
                    let list = self.node(
                        "list",
                        start,
                        command.end,
                        vec![first, separator, command.clone()],
                    )?;
                    let tail = redirects.last().cloned().unwrap_or(command);
                    let mut children = vec![list];
                    children.extend(redirects);
                    first = self.node("redirected_statement", start, tail.end, children)?;
                } else {
                    let start = first.start;
                    first = self.node("list", start, right.end, vec![first, separator, right])?;
                }
            } else {
                self.restore(position);
                break;
            }
        }
        Ok(Some(first))
    }

    /// `z`: skip newlines.
    fn skip_newlines(&mut self) {
        loop {
            let position = self.position();
            let token = self.next_token(Mode::Cmd);
            if token.kind != "NEWLINE" {
                self.restore(position);
                break;
            }
        }
    }

    /// `fe`: a pipeline.
    fn pipeline(&mut self) -> Result<Option<Node>, Abort> {
        let Some(first) = self.command()? else {
            return Ok(None);
        };
        let mut elements = vec![first];
        loop {
            let position = self.position();
            let token = self.next_token(Mode::Cmd);
            if token.kind == "OP" && (token.value == "|" || token.value == "|&") {
                let separator = self.token_node(&token.value, &token)?;
                self.skip_newlines();
                let Some(right) = self.command()? else {
                    elements.push(separator);
                    break;
                };
                if right.kind == "redirected_statement"
                    && right.children.len() >= 2
                    && !elements.is_empty()
                {
                    let command = right.children[0].clone();
                    let redirects = right.children[1..].to_vec();
                    let mut pipeline_children = elements.clone();
                    pipeline_children.push(separator);
                    pipeline_children.push(command.clone());
                    let pipeline = self.node(
                        "pipeline",
                        pipeline_children[0].start,
                        command.end,
                        pipeline_children,
                    )?;
                    let last = redirects.last().cloned().unwrap_or(command);
                    let start = pipeline.start;
                    let mut children = vec![pipeline];
                    children.extend(redirects);
                    let statement = self.node("redirected_statement", start, last.end, children)?;
                    elements = vec![statement];
                    continue;
                }
                elements.push(separator);
                elements.push(right);
            } else {
                self.restore(position);
                break;
            }
        }
        if elements.len() == 1 {
            return Ok(elements.pop());
        }
        let start = elements[0].start;
        let end = elements.last().map_or(start, |node| node.end);
        self.node("pipeline", start, end, elements).map(Some)
    }

    /// `F`: a simple command or a compound form.
    fn command(&mut self) -> Result<Option<Node>, Abort> {
        self.skip();
        let position = self.position();
        let token = self.next_token(Mode::Cmd);
        if token.kind == "EOF" {
            self.restore(position);
            return Ok(None);
        }
        if token.kind == "OP" && token.value == "!" {
            let bang = self.token_node("!", &token)?;
            let Some(inner) = self.command()? else {
                let (start, end) = (bang.start, bang.end);
                return self.node("negated_command", start, end, vec![bang]).map(Some);
            };
            if inner.kind == "redirected_statement" && inner.children.len() >= 2 {
                let bang_start = bang.start;
                let command = inner.children[0].clone();
                let redirects = inner.children[1..].to_vec();
                let negated =
                    self.node("negated_command", bang_start, command.end, vec![bang, command])?;
                let last = redirects.last().cloned().unwrap_or(negated.clone());
                let mut children = vec![negated];
                children.extend(redirects);
                return self.node("redirected_statement", bang_start, last.end, children).map(Some);
            }
            return self
                .node("negated_command", bang.start, inner.end, vec![bang, inner])
                .map(Some);
        }
        if token.kind == "OP" && token.value == "(" {
            let open = self.token_node("(", &token)?;
            let inner = self.statement_list(Some(")"))?;
            let closing = self.next_token(Mode::Cmd);
            let close = if closing.kind == "OP" && closing.value == ")" {
                self.token_node(")", &closing)?
            } else {
                self.node(")", open.end, open.end, Vec::new())?
            };
            let mut children = vec![open];
            children.extend(inner);
            children.push(close.clone());
            let subshell = self.node("subshell", children[0].start, close.end, children)?;
            return self.redirects_after(subshell, false).map(Some);
        }
        if token.kind == "OP" && token.value == "((" {
            let open = self.token_node("((", &token)?;
            let expressions = self.expression_list("))", "var")?;
            let closing = self.next_token(Mode::Cmd);
            let close = if closing.value == "))" {
                self.token_node("))", &closing)?
            } else {
                self.node("))", open.end, open.end, Vec::new())?
            };
            let mut children = vec![open];
            children.extend(expressions);
            children.push(close.clone());
            return self
                .node("compound_statement", children[0].start, close.end, children)
                .map(Some);
        }
        if token.kind == "OP" && token.value == "{" {
            let open = self.token_node("{", &token)?;
            let inner = self.statement_list(Some("}"))?;
            let closing = self.next_token(Mode::Cmd);
            let close = if closing.kind == "OP" && closing.value == "}" {
                self.token_node("}", &closing)?
            } else {
                self.node("}", open.end, open.end, Vec::new())?
            };
            let mut children = vec![open];
            children.extend(inner);
            children.push(close.clone());
            let compound =
                self.node("compound_statement", children[0].start, close.end, children)?;
            return self.redirects_after(compound, false).map(Some);
        }
        if token.kind == "OP" && (token.value == "[" || token.value == "[[") {
            let open = self.token_node(&token.value, &token)?;
            let close_token = if token.value == "[" { "]" } else { "]]" };
            let saved = self.position();
            let mut test = self.test_expression(close_token);
            self.skip();
            if token.value == "[" && self.peek(0) != Some(']') {
                self.restore(saved);
                let previous = self.stop_token;
                self.stop_token = Some("]");
                let fallback = self.command()?;
                self.stop_token = previous;
                match fallback {
                    Some(node) if node.kind == "redirected_statement" => test = Some(node),
                    _ => {
                        self.restore(saved);
                        test = self.test_expression(close_token);
                        self.skip();
                    }
                }
            }
            let position = self.position();
            let closing = self.next_token(Mode::Arg);
            let follows_separator = self.unit(0).is_none_or(is_separator_except_paren_unit);
            let close = if closing.value == close_token && follows_separator {
                self.token_node(close_token, &closing)?
            } else {
                self.restore(position);
                self.node(close_token, open.end, open.end, Vec::new())?
            };
            let mut children = vec![open];
            if let Some(test) = test {
                children.push(test);
            }
            children.push(close.clone());
            let node = self.node("test_command", children[0].start, close.end, children)?;
            return self.redirects_after(node, false).map(Some);
        }
        if token.kind == "WORD" && Lexer::is_separator(self.unit(0)) {
            match token.value.as_str() {
                "if" => {
                    let node = self.if_statement(&token)?;
                    return self.redirects_after(node, true).map(Some);
                }
                "while" | "until" => {
                    let node = self.while_statement(&token)?;
                    return self.redirects_after(node, true).map(Some);
                }
                "for" | "select" => {
                    let node = self.for_statement(&token)?;
                    return self.redirects_after(node, true).map(Some);
                }
                "case" => {
                    let node = self.case_statement(&token)?;
                    return self.redirects_after(node, true).map(Some);
                }
                "function" => return self.function_keyword(&token),
                value if ["export", "declare", "typeset", "readonly", "local"].contains(&value) => {
                    return self.declaration(&token).map(Some);
                }
                "unset" | "unsetenv" => {
                    let saved = self.position();
                    self.skip();
                    let mut array = false;
                    if self.peek(0) == Some('(') {
                        let _ = self.next_token(Mode::Cmd);
                        self.skip();
                        array = self.peek(0) == Some(')');
                    }
                    self.restore(saved);
                    if !array {
                        return self.unset(&token).map(Some);
                    }
                }
                _ => {}
            }
        }
        self.restore(position);
        self.simple_command()
    }

    /// `We`: a simple command, its assignments and redirects.
    fn simple_command(&mut self) -> Result<Option<Node>, Abort> {
        let start = self.byte_offset();
        let mut assignments = Vec::new();
        let mut redirects = Vec::new();
        loop {
            self.skip();
            if let Some(assignment) = self.assignment()? {
                assignments.push(assignment);
                continue;
            }
            if let Some(redirect) = self.redirect(false)? {
                redirects.push(redirect);
                continue;
            }
            break;
        }
        self.skip();
        let position = self.position();
        let token = self.next_token(Mode::Cmd);
        let stops = token.kind == "EOF"
            || token.kind == "NEWLINE"
            || token.kind == "COMMENT"
            || token.kind == "BACKTICK"
            || (token.kind == "OP" && !matches!(token.value.as_str(), "{" | "[" | "[["))
            || (token.kind == "WORD" && is_shell_keyword(&token.value) && token.value != "in");
        if stops {
            self.restore(position);
            if assignments.len() == 1 && redirects.is_empty() {
                return Ok(assignments.pop());
            }
            if !redirects.is_empty() && assignments.is_empty() {
                let first = redirects[0].clone();
                let last = redirects.last().cloned().unwrap_or(first.clone());
                return self
                    .node("redirected_statement", first.start, last.end, redirects)
                    .map(Some);
            }
            if assignments.len() > 1 && redirects.is_empty() {
                let first = assignments[0].clone();
                let last = assignments.last().cloned().unwrap_or(first.clone());
                return self
                    .node("variable_assignments", first.start, last.end, assignments)
                    .map(Some);
            }
            if !assignments.is_empty() || !redirects.is_empty() {
                let mut children = assignments;
                children.extend(redirects);
                let last = children.last().map_or(start, |last| last.end);
                return self.node("command", start, last, children).map(Some);
            }
            return Ok(None);
        }
        self.restore(position);
        let name_position = self.position();
        let name = self.word(Mode::Cmd)?;
        if let Some(word) = &name
            && word.kind == "word"
        {
            self.skip();
            let mut is_function = false;
            if self.peek(0) == Some('(') {
                let saved = self.position();
                let _ = self.next_token(Mode::Cmd);
                self.skip();
                is_function = self.peek(0) == Some(')');
                self.restore(saved);
            }
            if is_function {
                let open_token = self.next_token(Mode::Cmd);
                self.skip();
                let close_token = self.next_token(Mode::Cmd);
                let open = self.token_node("(", &open_token)?;
                let close = self.token_node(")", &close_token)?;
                self.skip();
                self.skip_newlines();
                let Some(body) = self.command()? else {
                    return Ok(None);
                };
                let mut children = vec![word.clone(), open, close];
                if body.kind == "redirected_statement"
                    && body.children.len() >= 2
                    && body.children[0].kind == "compound_statement"
                {
                    children.extend(body.children.clone());
                } else {
                    children.push(body);
                }
                let last = children.last().map_or(word.start, |last| last.end);
                return self.node("function_definition", word.start, last, children).map(Some);
            }
        }
        self.restore(name_position);
        let Some(name) = self.word(Mode::Cmd)? else {
            if assignments.len() == 1 {
                return Ok(assignments.pop());
            }
            return Ok(None);
        };
        let command_name = self.node("command_name", name.start, name.end, vec![name.clone()])?;
        let mut arguments = Vec::new();
        let mut redirects_after = Vec::new();
        let mut heredoc: Option<Node> = None;
        loop {
            self.skip();
            if let Some(redirect) = self.redirect(true)? {
                if redirect.kind == "heredoc_redirect" {
                    heredoc = Some(redirect);
                } else if redirect.kind == "herestring_redirect" {
                    arguments.push(redirect);
                } else {
                    redirects_after.push(redirect);
                }
                continue;
            }
            if !redirects_after.is_empty() {
                break;
            }
            if self.stop_token == Some("]") && self.peek(0) == Some(']') {
                break;
            }
            let position = self.position();
            let token = self.next_token(Mode::Arg);
            let stops = token.kind == "EOF"
                || token.kind == "NEWLINE"
                || token.kind == "COMMENT"
                || (token.kind == "OP"
                    && matches!(
                        token.value.as_str(),
                        "|" | "|&"
                            | "&&"
                            | "||"
                            | ";"
                            | ";;"
                            | ";&"
                            | ";;&"
                            | "&"
                            | ")"
                            | "}"
                            | "))"
                    ));
            if stops {
                self.restore(position);
                break;
            }
            self.restore(position);
            if let Some(word) = self.word(Mode::Arg)? {
                if word.kind == "word" && word.text == "=" {
                    arguments.push(self.node("ERROR", word.start, word.end, vec![word])?);
                    continue;
                }
                if (word.kind == "word" || word.kind == "concatenation")
                    && self.peek(0) == Some('(')
                    && self.lexer.b == word.end
                {
                    arguments.push(self.node("ERROR", word.start, word.end, vec![word])?);
                    continue;
                }
                arguments.push(word);
            } else {
                if self.peek(0) == Some('(') {
                    let open_token = self.next_token(Mode::Cmd);
                    let open = self.token_node("(", &open_token)?;
                    let inner = self.statement_list(Some(")"))?;
                    let position = self.position();
                    let closing = self.next_token(Mode::Cmd);
                    let close = if closing.kind == "OP" && closing.value == ")" {
                        self.token_node(")", &closing)?
                    } else {
                        self.restore(position);
                        self.node(")", open.end, open.end, Vec::new())?
                    };
                    let mut children = vec![open];
                    children.extend(inner);
                    children.push(close.clone());
                    arguments.push(self.node(
                        "subshell",
                        children[0].start,
                        close.end,
                        children,
                    )?);
                    continue;
                }
                break;
            }
        }
        let mut children = assignments;
        children.extend(redirects);
        children.push(command_name);
        children.extend(arguments);
        let first_start = children[0].start;
        let end = children.last().map_or(name.end, |node| node.end);
        let command = self.node("command", first_start, end, children)?;
        if let Some(heredoc) = heredoc {
            self.heredoc_bodies()?;
            // The command consumes the first queued spec (`heredocs.shift()`),
            // so a newline inside this body's substitutions does not queue the
            // bodies a second time.
            let spec = if self.lexer.heredocs.is_empty() {
                None
            } else {
                Some(self.lexer.heredocs.remove(0))
            };
            if let (Some(spec), true) = (spec, heredoc.children.len() >= 2) {
                let mut heredoc = heredoc;
                let body = if spec.quoted {
                    Vec::new()
                } else {
                    self.heredoc_content(spec.body_start, spec.body_end)?
                };
                let body_node = self.node("heredoc_body", spec.body_start, spec.body_end, body)?;
                let end_node =
                    self.node("heredoc_end", spec.end_start, spec.end_end, Vec::new())?;
                heredoc.children.push(body_node);
                heredoc.children.push(end_node);
                heredoc.end = spec.end_end;
                heredoc.text = self.text(heredoc.start, spec.end_end);
                let mut children = vec![command.clone()];
                children.extend(redirects_after);
                children.push(heredoc);
                let start = children[0].start;
                let end = children.last().map_or(command.end, |node| node.end);
                return self.node("redirected_statement", start, end, children).map(Some);
            }
        }
        if !redirects_after.is_empty() {
            let first = command.clone();
            let last = redirects_after.last().cloned().unwrap_or(first);
            let mut children = vec![command];
            children.extend(redirects_after);
            let start = children[0].start;
            return self.node("redirected_statement", start, last.end, children).map(Some);
        }
        Ok(Some(command))
    }

    /// `M`: trailing redirects after a compound form.
    fn redirects_after(&mut self, node: Node, allow_herestring: bool) -> Result<Node, Abort> {
        let mut redirects = Vec::new();
        loop {
            self.skip();
            let position = self.position();
            let redirect = self.redirect(false)?;
            let Some(redirect) = redirect else { break };
            if redirect.kind == "herestring_redirect" && !allow_herestring {
                self.restore(position);
                break;
            }
            redirects.push(redirect);
        }
        if redirects.is_empty() {
            return Ok(node);
        }
        let last = redirects.last().map_or(node.end, |last| last.end);
        let mut children = vec![node];
        children.extend(redirects);
        let start = children[0].start;
        self.node("redirected_statement", start, last, children)
    }

    /// `we`: a leading variable assignment.
    fn assignment(&mut self) -> Result<Option<Node>, Abort> {
        let position = self.position();
        self.skip();
        let start = self.byte_offset();
        if !Lexer::is_letter(self.unit(0)) {
            self.restore(position);
            return Ok(None);
        }
        loop {
            let unit = self.unit(0);
            if !Lexer::is_name(unit) {
                break;
            }
            self.advance();
        }
        let name_end = self.byte_offset();
        let mut name_text_end = name_end;
        if self.peek(0) == Some('[') {
            self.advance();
            let mut depth = 1i32;
            while !self.at_end() && depth > 0 {
                match self.peek(0) {
                    Some('[') => depth += 1,
                    Some(']') => depth -= 1,
                    _ => {}
                }
                self.advance();
            }
            name_text_end = self.byte_offset();
        }
        let operator = match (self.peek(0), self.peek(1)) {
            (Some('='), Some('=')) => {
                self.restore(position);
                return Ok(None);
            }
            (Some('='), _) => "=",
            (Some('+'), Some('=')) => "+=",
            _ => {
                self.restore(position);
                return Ok(None);
            }
        };
        let name = self.node("variable_name", start, name_end, Vec::new())?;
        let subject = if name_text_end > name_end {
            let open = self.node("[", name_end, name_end + 1, Vec::new())?;
            let inner = self.subscript(name_end + 1, name_text_end - 1)?;
            let close = self.node("]", name_text_end - 1, name_text_end, Vec::new())?;
            let mut children = vec![name.clone(), open];
            if let Some(inner) = inner {
                children.push(inner);
            }
            children.push(close.clone());
            self.node("subscript", start, name_text_end, children)?
        } else {
            name
        };
        let operator_start = self.byte_offset();
        self.advance();
        if operator == "+=" {
            self.advance();
        }
        let operator_end = self.byte_offset();
        let operator_node = self.node(operator, operator_start, operator_end, Vec::new())?;
        let mut value = None;
        if self.peek(0) == Some('(') {
            let open_token = self.next_token(Mode::Cmd);
            let open = self.token_node("(", &open_token)?;
            let mut children = vec![open.clone()];
            loop {
                self.skip();
                if self.peek(0) == Some(')') {
                    break;
                }
                let Some(word) = self.word(Mode::Arg)? else {
                    break;
                };
                children.push(word);
            }
            let closing = self.next_token(Mode::Cmd);
            let close = if closing.value == ")" {
                self.token_node(")", &closing)?
            } else {
                self.node(")", open.end, open.end, Vec::new())?
            };
            children.push(close.clone());
            value = Some(self.node("array", open.start, close.end, children)?);
        } else {
            let next = self.peek(0);
            if next.is_some()
                && !matches!(next, Some(' ' | '\t' | '\n' | ';' | '&' | '|' | ')' | '}'))
            {
                value = self.word(Mode::Arg)?;
            }
        }
        let mut children = vec![subject, operator_node];
        if let Some(value) = &value {
            children.push(value.clone());
        }
        let end = children.last().map_or(operator_end, |node| node.end);
        self.node("variable_assignment", start, end, children).map(Some)
    }

    fn subscript(&mut self, start: usize, end: usize) -> Result<Option<Node>, Abort> {
        let text = self.text(start, end);
        if is_number_text(&text) {
            return self.node("number", start, end, Vec::new()).map(Some);
        }
        let dollar = text.strip_prefix('$');
        if let Some(name) = dollar
            && is_variable_name(name)
        {
            let dollar_node = self.node("$", start, start + 1, Vec::new())?;
            let name_node = self.node("variable_name", start + 1, end, Vec::new())?;
            return self
                .node("simple_expansion", start, end, vec![dollar_node, name_node])
                .map(Some);
        }
        if text.len() == 2 && text.starts_with('$') {
            let second = text.chars().nth(1).unwrap_or_default();
            if matches!(second, '?' | '$' | '@' | '*' | '#' | '-' | '!' | '_') {
                let dollar_node = self.node("$", start, start + 1, Vec::new())?;
                let name_node = self.node("special_variable_name", start + 1, end, Vec::new())?;
                return self
                    .node("simple_expansion", start, end, vec![dollar_node, name_node])
                    .map(Some);
            }
        }
        self.node("word", start, end, Vec::new()).map(Some)
    }
}

impl Parser {
    /// `Ze`: an `if` statement.
    fn if_statement(&mut self, token: &Token) -> Result<Node, Abort> {
        let keyword = self.token_node("if", token)?;
        let start = keyword.start;
        let mut children = vec![keyword];
        children.extend(self.statement_list(None)?);
        self.keyword("then", &mut children)?;
        children.extend(self.statement_list(None)?);
        loop {
            let position = self.position();
            let next = self.next_token(Mode::Cmd);
            if next.kind == "WORD" && next.value == "elif" {
                let elif = self.token_node("elif", &next)?;
                let condition = self.statement_list(None)?;
                let mut clause = vec![elif.clone()];
                clause.extend(condition);
                self.keyword("then", &mut clause)?;
                clause.extend(self.statement_list(None)?);
                let last = clause.last().cloned().unwrap_or(elif);
                children.push(self.node("elif_clause", last.start, last.end, clause)?);
            } else if next.kind == "WORD" && next.value == "else" {
                let otherwise = self.token_node("else", &next)?;
                let body = self.statement_list(None)?;
                let last = body.last().cloned().unwrap_or(otherwise.clone());
                let mut clause = vec![otherwise.clone()];
                clause.extend(body);
                children.push(self.node("else_clause", otherwise.start, last.end, clause)?);
            } else {
                self.restore(position);
                break;
            }
        }
        self.keyword("fi", &mut children)?;
        let last = children.last().map_or(start, |last| last.end);
        self.node("if_statement", start, last, children)
    }

    /// `Ve`: a `while`/`until` statement.
    fn while_statement(&mut self, token: &Token) -> Result<Node, Abort> {
        let keyword = self.token_node(&token.value, token)?;
        let mut children = vec![keyword.clone()];
        children.extend(self.statement_list(None)?);
        if let Some(group) = self.do_group()? {
            children.push(group);
        }
        let last = children.last().cloned().unwrap_or(keyword);
        self.node("while_statement", children[0].start, last.end, children)
    }

    /// `be`: a `for`/`select` statement, including the C-style form.
    fn for_statement(&mut self, token: &Token) -> Result<Node, Abort> {
        let keyword = self.token_node(&token.value, token)?;
        self.skip();
        if token.value == "for" && self.peek(0) == Some('(') && self.peek(1) == Some('(') {
            let open_token = self.next_token(Mode::Cmd);
            let open = self.token_node("((", &open_token)?;
            let mut children = vec![keyword.clone(), open.clone()];
            for part in 0..3 {
                self.skip();
                let stop = if part < 2 { ";" } else { "))" };
                children.extend(self.expression_list(stop, "assign")?);
                if part < 2 && self.peek(0) == Some(';') {
                    let start = self.byte_offset();
                    self.advance();
                    children.push(self.node(";", start, self.byte_offset(), Vec::new())?);
                }
            }
            self.skip();
            if self.peek(0) == Some(')') && self.peek(1) == Some(')') {
                let start = self.byte_offset();
                self.advance();
                self.advance();
                children.push(self.node("))", start, self.byte_offset(), Vec::new())?);
            }
            let position = self.position();
            let separator = self.next_token(Mode::Cmd);
            if separator.kind == "OP" && separator.value == ";" {
                children.push(self.token_node(";", &separator)?);
            } else if separator.kind != "NEWLINE" {
                self.restore(position);
            }
            if let Some(group) = self.do_group()? {
                children.push(group);
            } else {
                self.skip_newlines();
                self.skip();
                if self.peek(0) == Some('{') {
                    let start = self.byte_offset();
                    self.advance();
                    let open_brace = self.node("{", start, self.byte_offset(), Vec::new())?;
                    let inner = self.statement_list(Some("}"))?;
                    let close = if self.peek(0) == Some('}') {
                        let start = self.byte_offset();
                        self.advance();
                        self.node("}", start, self.byte_offset(), Vec::new())?
                    } else {
                        self.node("}", self.byte_offset(), self.byte_offset(), Vec::new())?
                    };
                    let mut compound = vec![open_brace.clone()];
                    compound.extend(inner);
                    compound.push(close.clone());
                    children.push(self.node(
                        "compound_statement",
                        open_brace.start,
                        close.end,
                        compound,
                    )?);
                }
            }
            let last = children.last().cloned().unwrap_or(keyword);
            return self.node("c_style_for_statement", children[0].start, last.end, children);
        }
        let mut children = vec![keyword.clone()];
        let name = self.next_token(Mode::Arg);
        if name.kind == "WORD"
            && name
                .value
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
            && name
                .value
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
        {
            children.push(self.node("variable_name", name.start, name.end, Vec::new())?);
        } else {
            children.push(self.node("ERROR", name.start, name.end, Vec::new())?);
        }
        self.skip();
        let position = self.position();
        let in_token = self.next_token(Mode::Arg);
        if in_token.kind == "WORD" && in_token.value == "in" {
            children.push(self.token_node("in", &in_token)?);
            loop {
                self.skip();
                let current = self.peek(0);
                if current == Some(';') || current == Some('\n') || current.is_none() {
                    break;
                }
                let Some(word) = self.word(Mode::Arg)? else {
                    break;
                };
                children.push(word);
            }
        } else {
            self.restore(position);
        }
        let position = self.position();
        let separator = self.next_token(Mode::Cmd);
        if separator.kind == "OP" && separator.value == ";" {
            children.push(self.token_node(";", &separator)?);
        } else if separator.kind != "NEWLINE" {
            self.restore(position);
        }
        if let Some(group) = self.do_group()? {
            children.push(group);
        }
        let last = children.last().cloned().unwrap_or(keyword);
        self.node("for_statement", children[0].start, last.end, children)
    }

    /// `ce`: a `do ... done` group.
    fn do_group(&mut self) -> Result<Option<Node>, Abort> {
        self.skip_newlines();
        let position = self.position();
        let token = self.next_token(Mode::Cmd);
        if token.kind != "WORD" || token.value != "do" {
            self.restore(position);
            return Ok(None);
        }
        let open = self.token_node("do", &token)?;
        let mut children = vec![open.clone()];
        children.extend(self.statement_list(None)?);
        self.keyword("done", &mut children)?;
        let last = children.last().cloned().unwrap_or(open.clone());
        self.node("do_group", open.start, last.end, children).map(Some)
    }

    /// `Ge`: a `case` statement.
    fn case_statement(&mut self, token: &Token) -> Result<Node, Abort> {
        let keyword = self.token_node("case", token)?;
        let mut children = vec![keyword.clone()];
        self.skip();
        if let Some(word) = self.word(Mode::Arg)? {
            children.push(word);
        }
        self.skip();
        self.keyword("in", &mut children)?;
        self.skip_newlines();
        loop {
            self.skip();
            self.skip_newlines();
            let position = self.position();
            let token = self.next_token(Mode::Arg);
            if token.kind == "WORD" && token.value == "esac" {
                children.push(self.token_node("esac", &token)?);
                break;
            }
            if token.kind == "EOF" {
                break;
            }
            self.restore(position);
            let Some(item) = self.case_item()? else {
                break;
            };
            children.push(item);
        }
        let last = children.last().cloned().unwrap_or(keyword);
        self.node("case_statement", children[0].start, last.end, children)
    }

    /// `Ye`: one case item.
    fn case_item(&mut self) -> Result<Option<Node>, Abort> {
        self.skip();
        let start = self.byte_offset();
        let mut children = Vec::new();
        if self.peek(0) == Some('(') {
            let start = self.byte_offset();
            self.advance();
            children.push(self.node("(", start, self.byte_offset(), Vec::new())?);
        }
        let mut first = true;
        loop {
            self.skip();
            let current = self.peek(0);
            if current == Some(')') || current.is_none() {
                break;
            }
            let patterns = self.pattern()?;
            if patterns.is_empty() {
                break;
            }
            if !first && patterns.len() > 1 {
                let mapped: Vec<Node> = patterns
                    .into_iter()
                    .map(|mut pattern| {
                        if pattern.kind == "extglob_pattern" {
                            Node {
                                kind: "word".to_owned(),
                                text: std::mem::take(&mut pattern.text),
                                start: pattern.start,
                                end: pattern.end,
                                children: Vec::new(),
                            }
                        } else {
                            pattern
                        }
                    })
                    .collect();
                let begin = mapped[0].start;
                let end = mapped.last().map_or(begin, |node| node.end);
                children.push(self.node("concatenation", begin, end, mapped)?);
            } else {
                children.extend(patterns);
            }
            first = false;
            self.skip();
            if self.peek(0) == Some('\\') && self.peek(1) == Some('\n') {
                self.advance();
                self.advance();
                self.skip();
            }
            if self.peek(0) == Some('|') {
                let start = self.byte_offset();
                self.advance();
                children.push(self.node("|", start, self.byte_offset(), Vec::new())?);
                if self.peek(0) == Some('\\') && self.peek(1) == Some('\n') {
                    self.advance();
                    self.advance();
                }
            } else {
                break;
            }
        }
        if self.peek(0) == Some(')') {
            let start = self.byte_offset();
            self.advance();
            children.push(self.node(")", start, self.byte_offset(), Vec::new())?);
        }
        let body = self.statement_list(None)?;
        children.extend(body.clone());
        let position = self.position();
        let separator = self.next_token(Mode::Cmd);
        if separator.kind == "OP" && matches!(separator.value.as_str(), ";;" | ";&" | ";;&") {
            children.push(self.token_node(&separator.value, &separator)?);
        } else {
            self.restore(position);
        }
        if children.is_empty() {
            return Ok(None);
        }
        if body.is_empty() {
            for node in &mut children {
                if node.kind != "extglob_pattern" {
                    continue;
                }
                if regex_glob_prefix(&node.text) && !node.text.contains(['*', '?', '(']) {
                    "word".clone_into(&mut node.kind);
                }
            }
        }
        let last = children.last().map_or(start, |last| last.end);
        self.node("case_item", start, last, children).map(Some)
    }

    /// `Je`: one case pattern word.
    fn pattern(&mut self) -> Result<Vec<Node>, Abort> {
        self.skip();
        let position = self.position();
        let start = self.byte_offset();
        let unit_start = self.lexer.i;
        let mut depth = 0i32;
        let mut dollar = false;
        let mut bracket = false;
        let mut quoted = false;
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('\\') && !self.at_end() {
                self.advance();
                self.advance();
                continue;
            }
            if let Some(quote @ ('"' | '\'')) = current {
                quoted = true;
                self.advance();
                while !self.at_end() && self.peek(0) != Some(quote) {
                    if self.peek(0) == Some('\\') {
                        self.advance();
                    }
                    self.advance();
                }
                if self.peek(0) == Some(quote) {
                    self.advance();
                }
                continue;
            }
            if current == Some('(') {
                depth += 1;
                self.advance();
                continue;
            }
            if depth > 0 {
                if current == Some(')') {
                    depth -= 1;
                    self.advance();
                    continue;
                }
                if current == Some('\n') {
                    break;
                }
                self.advance();
                continue;
            }
            if matches!(current, Some(')' | '|' | ' ' | '\t' | '\n')) {
                break;
            }
            if current == Some('$') {
                dollar = true;
            }
            if current == Some('[') {
                bracket = true;
            }
            self.advance();
        }
        if self.byte_offset() == start {
            return Ok(Vec::new());
        }
        let slice = String::from_utf16_lossy(&self.lexer.units[unit_start..self.lexer.i]);
        let extglob = regex_extglob(&slice);
        if quoted && !extglob {
            self.restore(position);
            return self.pattern_fallback();
        }
        if !extglob && (dollar || bracket) {
            self.restore(position);
            return Ok(self.word(Mode::Arg)?.into_iter().collect());
        }
        let kind = if extglob || slice.contains(['*', '?']) || regex_glob_prefix(&slice) {
            "extglob_pattern"
        } else {
            "word"
        };
        Ok(vec![self.node(kind, start, self.byte_offset(), Vec::new())?])
    }

    /// `Pe`: the quoted case pattern.
    fn pattern_fallback(&mut self) -> Result<Vec<Node>, Abort> {
        let mut children = Vec::new();
        let start = self.byte_offset();
        let unit_start = self.lexer.i;
        let flush = |parser: &mut Self,
                     children: &mut Vec<Node>,
                     start: usize,
                     unit_start: usize|
         -> Result<(), Abort> {
            if parser.lexer.i > unit_start {
                let slice =
                    String::from_utf16_lossy(&parser.lexer.units[unit_start..parser.lexer.i]);
                let kind = if slice.contains(['*', '?']) { "extglob_pattern" } else { "word" };
                children.push(parser.node(kind, start, parser.byte_offset(), Vec::new())?);
            }
            Ok(())
        };
        let mut start = start;
        let mut unit_start = unit_start;
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('\\') {
                self.advance();
                self.advance();
                continue;
            }
            if current == Some('"') {
                flush(self, &mut children, start, unit_start)?;
                children.push(self.double_string()?);
                start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            if current == Some('\'') {
                flush(self, &mut children, start, unit_start)?;
                let token = self.next_token(Mode::Arg);
                children.push(self.token_node("raw_string", &token)?);
                start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            if matches!(current, Some(')' | '|' | ' ' | '\t' | '\n')) {
                break;
            }
            self.advance();
        }
        flush(self, &mut children, start, unit_start)?;
        Ok(children)
    }

    /// `en`: the `function` keyword form.
    fn function_keyword(&mut self, token: &Token) -> Result<Option<Node>, Abort> {
        let keyword = self.token_node("function", token)?;
        let start = keyword.start;
        self.skip();
        let name_token = self.next_token(Mode::Arg);
        let name = self.node("word", name_token.start, name_token.end, Vec::new())?;
        let mut children = vec![keyword, name];
        self.skip();
        if self.peek(0) == Some('(') && self.peek(1) == Some(')') {
            let open_token = self.next_token(Mode::Cmd);
            children.push(self.token_node("(", &open_token)?);
            let start = self.byte_offset();
            self.advance();
            children.push(self.node(")", start, self.byte_offset(), Vec::new())?);
        }
        self.skip();
        self.skip_newlines();
        if let Some(body) = self.command()? {
            if body.kind == "redirected_statement"
                && body.children.len() >= 2
                && body.children[0].kind == "compound_statement"
            {
                children.extend(body.children.clone());
            } else {
                children.push(body);
            }
        }
        let last = children.last().map_or(start, |last| last.end);
        self.node("function_definition", start, last, children).map(Some)
    }

    /// `nn`: a declaration command (`export`, `local`, ...).
    fn declaration(&mut self, token: &Token) -> Result<Node, Abort> {
        let keyword = self.token_node(&token.value, token)?;
        let mut children = vec![keyword.clone()];
        let mut redirects = Vec::new();
        loop {
            self.skip();
            if let Some(redirect) = self.redirect(false)? {
                redirects.push(redirect);
                continue;
            }
            let current = self.peek(0);
            if current == Some('(') {
                children.push(self.node(
                    "variable_name",
                    self.byte_offset(),
                    self.byte_offset() + 1,
                    Vec::new(),
                )?);
                break;
            }
            if current.is_none()
                || matches!(current, Some('\n' | ';' | '&' | '|' | ')' | '<' | '>'))
            {
                break;
            }
            if let Some(assignment) = self.assignment()? {
                children.push(assignment);
                continue;
            }
            if matches!(current, Some('"' | '\'' | '$')) {
                if let Some(word) = self.word(Mode::Arg)? {
                    children.push(word);
                    continue;
                }
                break;
            }
            let position = self.position();
            let word = self.next_token(Mode::Arg);
            if word.kind == "WORD" || word.kind == "NUMBER" {
                if word.value.starts_with('-') {
                    children.push(self.token_node("word", &word)?);
                } else if word
                    .value
                    .chars()
                    .next()
                    .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
                {
                    children.push(self.node("variable_name", word.start, word.end, Vec::new())?);
                } else {
                    children.push(self.token_node("word", &word)?);
                }
            } else {
                self.restore(position);
                break;
            }
        }
        let last = children.last().cloned().unwrap_or(keyword.clone());
        let declaration = self.node("declaration_command", keyword.start, last.end, children)?;
        if redirects.is_empty() {
            return Ok(declaration);
        }
        let last = redirects.last().map_or(declaration.end, |last| last.end);
        let mut children = vec![declaration.clone()];
        children.extend(redirects);
        self.node("redirected_statement", declaration.start, last, children)
    }

    /// `tn`: an `unset` command.
    fn unset(&mut self, token: &Token) -> Result<Node, Abort> {
        let keyword = self.token_node("unset", token)?;
        let mut children = vec![keyword.clone()];
        let mut redirects = Vec::new();
        loop {
            self.skip();
            if let Some(redirect) = self.redirect(false)? {
                redirects.push(redirect);
                continue;
            }
            let current = self.peek(0);
            if current == Some('(') {
                children.push(self.node(
                    "variable_name",
                    self.byte_offset(),
                    self.byte_offset() + 1,
                    Vec::new(),
                )?);
                break;
            }
            if current.is_none()
                || matches!(current, Some('\n' | ';' | '&' | '|' | ')' | '<' | '>'))
            {
                break;
            }
            let Some(word) = self.word(Mode::Arg)? else {
                break;
            };
            if word.kind == "word" {
                if word.text.starts_with('-') {
                    children.push(word);
                } else {
                    children.push(self.node("variable_name", word.start, word.end, Vec::new())?);
                }
            } else {
                children.push(word);
            }
        }
        let last = children.last().cloned().unwrap_or(keyword.clone());
        let unset = self.node("unset_command", keyword.start, last.end, children)?;
        if redirects.is_empty() {
            return Ok(unset);
        }
        let last = redirects.last().map_or(unset.end, |last| last.end);
        let mut children = vec![unset.clone()];
        children.extend(redirects);
        self.node("redirected_statement", unset.start, last, children)
    }

    /// `Q`: consume an expected keyword if present.
    fn keyword(&mut self, word: &str, children: &mut Vec<Node>) -> Result<(), Abort> {
        self.skip_newlines();
        let position = self.position();
        let token = self.next_token(Mode::Cmd);
        if token.kind == "WORD" && token.value == word {
            children.push(self.token_node(word, &token)?);
        } else {
            self.restore(position);
        }
        Ok(())
    }

    /// `me`: skip to the expected closing token after a parse failure.
    fn error_recover(&mut self, position: u64, token: &str) {
        self.restore(position);
        let mut depth = 0i32;
        while !self.at_end() {
            let current = self.peek(0);
            if token == "))" || token == ")" {
                if current == Some('(') {
                    depth += 1;
                } else if current == Some(')') {
                    if depth == 0 {
                        if token == ")" || self.peek(1) == Some(')') {
                            return;
                        }
                    } else {
                        depth -= 1;
                    }
                }
            } else if token == "]" {
                if current == Some('[') {
                    depth += 1;
                } else if current == Some(']') {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                }
            } else if self.at_stop(token) {
                return;
            }
            self.advance();
        }
    }

    /// `Z`: a ternary expression.
    fn ternary(&mut self, stop: &'static str, mode: &'static str) -> Result<Option<Node>, Abort> {
        let Some(condition) = self.binary(stop, 0, mode)? else {
            return Ok(None);
        };
        self.skip();
        if self.peek(0) != Some('?') {
            return Ok(Some(condition));
        }
        let start = self.byte_offset();
        self.advance();
        let question = self.node("?", start, self.byte_offset(), Vec::new())?;
        let middle = self.binary(":", 0, mode)?;
        self.skip();
        let colon = if self.peek(0) == Some(':') {
            let start = self.byte_offset();
            self.advance();
            self.node(":", start, self.byte_offset(), Vec::new())?
        } else {
            self.node(":", self.byte_offset(), self.byte_offset(), Vec::new())?
        };
        let alternative = self.ternary(stop, mode)?;
        let end = alternative.as_ref().map_or(colon.end, |node| node.end);
        let mut children = vec![condition.clone(), question];
        if let Some(middle) = middle {
            children.push(middle);
        }
        children.push(colon.clone());
        if let Some(alternative) = alternative {
            children.push(alternative);
        }
        self.node("ternary_expression", condition.start, end, children).map(Some)
    }

    /// `cn`: the arithmetic operator at the cursor.
    fn arithmetic_operator(&self) -> Option<(&'static str, usize)> {
        let first = self.peek(0);
        let second = self.peek(1);
        let third = self.peek(2);
        let table: &[OperatorRow] = &[
            (Some('<'), Some('<'), Some('='), "<<=", 3),
            (Some('>'), Some('>'), Some('='), ">>=", 3),
            (Some('*'), Some('*'), None, "**", 2),
            (Some('<'), Some('<'), None, "<<", 2),
            (Some('>'), Some('>'), None, ">>", 2),
            (Some('='), Some('='), None, "==", 2),
            (Some('!'), Some('='), None, "!=", 2),
            (Some('<'), Some('='), None, "<=", 2),
            (Some('>'), Some('='), None, ">=", 2),
            (Some('&'), Some('&'), None, "&&", 2),
            (Some('|'), Some('|'), None, "||", 2),
            (Some('+'), Some('='), None, "+=", 2),
            (Some('-'), Some('='), None, "-=", 2),
            (Some('*'), Some('='), None, "*=", 2),
            (Some('/'), Some('='), None, "/=", 2),
            (Some('%'), Some('='), None, "%=", 2),
            (Some('&'), Some('='), None, "&=", 2),
            (Some('^'), Some('='), None, "^=", 2),
            (Some('|'), Some('='), None, "|=", 2),
        ];
        for (a, b, c, operator, length) in table {
            if first == *a && second == *b && (c.is_none() || third == *c) {
                return Some((operator, *length));
            }
        }
        match (first, second) {
            (Some('+'), second) if second != Some('+') => Some(("+", 1)),
            (Some('-'), second) if second != Some('-') => Some(("-", 1)),
            (Some('*'), _) => Some(("*", 1)),
            (Some('/'), _) => Some(("/", 1)),
            (Some('%'), _) => Some(("%", 1)),
            (Some('<'), _) => Some(("<", 1)),
            (Some('>'), _) => Some((">", 1)),
            (Some('&'), _) => Some(("&", 1)),
            (Some('|'), _) => Some(("|", 1)),
            (Some('^'), _) => Some(("^", 1)),
            (Some('='), _) => Some(("=", 1)),
            _ => None,
        }
    }

    /// `le`: a binary expression with precedence.
    fn binary(
        &mut self,
        stop: &'static str,
        minimum: i32,
        mode: &'static str,
    ) -> Result<Option<Node>, Abort> {
        let Some(mut left) = self.unary(stop, mode)? else {
            return Ok(None);
        };
        loop {
            self.skip();
            if self.at_stop(stop) || self.peek(0) == Some(',') {
                break;
            }
            let Some((operator, length)) = self.arithmetic_operator() else {
                break;
            };
            let precedence = arithmetic_precedence(operator);
            let Some(precedence) = precedence else {
                break;
            };
            if precedence < minimum {
                break;
            }
            let start = self.byte_offset();
            for _ in 0..length {
                self.advance();
            }
            let operator_node = self.node(operator, start, self.byte_offset(), Vec::new())?;
            let next_minimum =
                if arithmetic_right_associative(operator) { precedence } else { precedence + 1 };
            let Some(right) = self.binary(stop, next_minimum, mode)? else {
                break;
            };
            left = self.node(
                "binary_expression",
                left.start,
                right.end,
                vec![left, operator_node, right],
            )?;
        }
        Ok(Some(left))
    }

    /// `ae`: a unary expression.
    fn unary(&mut self, stop: &'static str, mode: &'static str) -> Result<Option<Node>, Abort> {
        self.skip();
        if self.at_stop(stop) {
            return Ok(None);
        }
        let first = self.peek(0);
        let second = self.peek(1);
        if matches!((first, second), (Some('+'), Some('+')) | (Some('-'), Some('-'))) {
            let start = self.byte_offset();
            self.advance();
            self.advance();
            let operator = self.node(
                &format!("{}{}", first.unwrap_or_default(), second.unwrap_or_default()),
                start,
                self.byte_offset(),
                Vec::new(),
            )?;
            let Some(operand) = self.unary(stop, mode)? else {
                return Ok(Some(operator));
            };
            return self
                .node("unary_expression", operator.start, operand.end, vec![operator, operand])
                .map(Some);
        }
        if matches!(first, Some('-' | '+' | '!' | '~')) {
            if mode != "var" && first == Some('-') && Lexer::is_digit(self.unit(1)) {
                let start = self.byte_offset();
                self.advance();
                while Lexer::is_digit(self.unit(0)) {
                    self.advance();
                }
                return self.node("number", start, self.byte_offset(), Vec::new()).map(Some);
            }
            let start = self.byte_offset();
            self.advance();
            let operator = self.node(
                &first.unwrap_or_default().to_string(),
                start,
                self.byte_offset(),
                Vec::new(),
            )?;
            let Some(operand) = self.unary(stop, mode)? else {
                return Ok(Some(operator));
            };
            return self
                .node("unary_expression", operator.start, operand.end, vec![operator, operand])
                .map(Some);
        }
        self.postfix(stop, mode)
    }

    /// `ln`: a postfix expression.
    fn postfix(&mut self, stop: &'static str, mode: &'static str) -> Result<Option<Node>, Abort> {
        let Some(primary) = self.primary(stop, mode)? else {
            return Ok(None);
        };
        let first = self.peek(0);
        let second = self.peek(1);
        if matches!((first, second), (Some('+'), Some('+')) | (Some('-'), Some('-'))) {
            let start = self.byte_offset();
            self.advance();
            self.advance();
            let operator = self.node(
                &format!("{}{}", first.unwrap_or_default(), second.unwrap_or_default()),
                start,
                self.byte_offset(),
                Vec::new(),
            )?;
            return self
                .node("postfix_expression", primary.start, operator.end, vec![primary, operator])
                .map(Some);
        }
        Ok(Some(primary))
    }

    /// `an`: a primary arithmetic expression.
    fn primary(&mut self, stop: &'static str, mode: &'static str) -> Result<Option<Node>, Abort> {
        self.skip();
        if self.at_stop(stop) {
            return Ok(None);
        }
        let current = self.peek(0);
        if current == Some('(') {
            let start = self.byte_offset();
            self.advance();
            let open = self.node("(", start, self.byte_offset(), Vec::new())?;
            let inner = self.expression_list(")", mode)?;
            self.skip();
            let close = if self.peek(0) == Some(')') {
                let start = self.byte_offset();
                self.advance();
                self.node(")", start, self.byte_offset(), Vec::new())?
            } else {
                self.node(")", self.byte_offset(), self.byte_offset(), Vec::new())?
            };
            let mut children = vec![open.clone()];
            children.extend(inner);
            children.push(close.clone());
            return self
                .node("parenthesized_expression", open.start, close.end, children)
                .map(Some);
        }
        if current == Some('"') {
            return self.double_string().map(Some);
        }
        if current == Some('$') {
            return self.expansion();
        }
        if Lexer::is_digit(self.unit(0)) {
            let start = self.byte_offset();
            while Lexer::is_digit(self.unit(0)) {
                self.advance();
            }
            if self.byte_offset() - start == 1
                && self.src.get(start..start + 1) == Some("0")
                && matches!(self.peek(0), Some('x' | 'X'))
            {
                self.advance();
                while self.unit(0).is_some_and(|unit| Lexer::is_hex(Some(unit))) {
                    self.advance();
                }
            } else if self.peek(0) == Some('#') {
                self.advance();
                while self.unit(0).is_some_and(|unit| Lexer::is_name_or_at(Some(unit))) {
                    self.advance();
                }
            }
            return self.node("number", start, self.byte_offset(), Vec::new()).map(Some);
        }
        if Lexer::is_letter(self.unit(0)) {
            let start = self.byte_offset();
            while Lexer::is_name(self.unit(0)) {
                self.advance();
            }
            let next = self.peek(0);
            if mode == "assign" {
                self.skip();
                if self.peek(0) == Some('=') && self.peek(1) != Some('=') {
                    let name = self.node("variable_name", start, self.byte_offset(), Vec::new())?;
                    let operator_start = self.byte_offset();
                    self.advance();
                    let operator =
                        self.node("=", operator_start, self.byte_offset(), Vec::new())?;
                    let value = self.ternary(stop, mode)?;
                    let end = value.as_ref().map_or(operator.end, |node| node.end);
                    let mut children = vec![name, operator];
                    if let Some(value) = value {
                        children.push(value);
                    }
                    return self.node("variable_assignment", start, end, children).map(Some);
                }
            }
            if next == Some('[') {
                let name = self.node("variable_name", start, self.byte_offset(), Vec::new())?;
                let open_start = self.byte_offset();
                self.advance();
                let open = self.node("[", open_start, self.byte_offset(), Vec::new())?;
                let inner = match self.ternary("]", "var")? {
                    Some(node) => Some(node),
                    None => self.expansion()?,
                };
                self.skip();
                let close = if self.peek(0) == Some(']') {
                    let start = self.byte_offset();
                    self.advance();
                    self.node("]", start, self.byte_offset(), Vec::new())?
                } else {
                    self.node("]", self.byte_offset(), self.byte_offset(), Vec::new())?
                };
                let mut children = vec![name, open];
                if let Some(inner) = inner {
                    children.push(inner);
                }
                children.push(close.clone());
                return self.node("subscript", start, close.end, children).map(Some);
            }
            let kind = if mode == "var" { "variable_name" } else { "word" };
            return self.node(kind, start, self.byte_offset(), Vec::new()).map(Some);
        }
        Ok(None)
    }

    /// `X`: a comma-separated list of ternary expressions.
    fn expression_list(
        &mut self,
        stop: &'static str,
        mode: &'static str,
    ) -> Result<Vec<Node>, Abort> {
        let mut children = Vec::new();
        loop {
            let expression = self.ternary(stop, mode)?;
            if let Some(expression) = expression {
                children.push(expression);
            }
            self.skip();
            if self.peek(0) == Some(',') && !self.at_stop(stop) {
                self.advance();
                continue;
            }
            break;
        }
        Ok(children)
    }

    /// `ee`: one ternary expression.
    fn single_expression(
        &mut self,
        stop: &'static str,
        mode: &'static str,
    ) -> Result<Option<Node>, Abort> {
        self.ternary(stop, mode)
    }

    /// `se`: skip test-expression whitespace and comments.
    fn skip_test_space(&mut self, stop: &'static str) {
        self.skip();
        if stop == "]]" {
            loop {
                let current = self.peek(0);
                if current == Some('\n') {
                    self.advance();
                    self.skip();
                } else if current == Some('#') {
                    while self.peek(0).is_some() && self.peek(0) != Some('\n') {
                        self.advance();
                    }
                } else {
                    break;
                }
            }
        }
    }

    /// `pe`/`ue`: the `||` test-expression layer.
    fn test_expression(&mut self, stop: &'static str) -> Option<Node> {
        self.test_expression_inner(stop).ok().flatten()
    }

    fn test_expression_inner(&mut self, stop: &'static str) -> Result<Option<Node>, Abort> {
        let Some(mut left) = self.test_and_or(stop)? else {
            return Ok(None);
        };
        loop {
            self.skip();
            let position = self.position();
            if stop == "]]" && self.peek(0) == Some('|') && self.peek(1) == Some('|') {
                let start = self.byte_offset();
                self.advance();
                self.advance();
                let operator = self.node("||", start, self.byte_offset(), Vec::new())?;
                self.skip_test_space(stop);
                let Some(right) = self.test_and_or(stop)? else {
                    self.restore(position);
                    break;
                };
                left = self.node(
                    "binary_expression",
                    left.start,
                    right.end,
                    vec![left, operator, right],
                )?;
            } else {
                break;
            }
        }
        Ok(Some(left))
    }

    /// `he`: the `&&` test-expression layer.
    fn test_and_or(&mut self, stop: &'static str) -> Result<Option<Node>, Abort> {
        let Some(mut left) = self.test_unary(stop)? else {
            return Ok(None);
        };
        loop {
            self.skip();
            let position = self.position();
            if stop == "]]" && self.peek(0) == Some('&') && self.peek(1) == Some('&') {
                let start = self.byte_offset();
                self.advance();
                self.advance();
                let operator = self.node("&&", start, self.byte_offset(), Vec::new())?;
                self.skip_test_space(stop);
                let Some(right) = self.test_unary(stop)? else {
                    self.restore(position);
                    break;
                };
                left = self.node(
                    "binary_expression",
                    left.start,
                    right.end,
                    vec![left, operator, right],
                )?;
            } else {
                break;
            }
        }
        Ok(Some(left))
    }

    /// `ke`: a parenthesised or unary test expression.
    fn test_unary(&mut self, stop: &'static str) -> Result<Option<Node>, Abort> {
        self.skip_test_space(stop);
        let current = self.peek(0);
        let blank = |parser: &Self, off: usize| {
            matches!(parser.peek(off), Some(' ' | '\t' | '\n')) || parser.peek(off).is_none()
        };
        if current == Some('!') && (blank(self, 1) || self.peek(1) == Some('(')) {
            let start = self.byte_offset();
            self.advance();
            let operator = self.node("!", start, self.byte_offset(), Vec::new())?;
            let Some(inner) = self.test_unary(stop)? else {
                return Ok(Some(operator));
            };
            return self
                .node("unary_expression", operator.start, inner.end, vec![operator, inner])
                .map(Some);
        }
        if current == Some('(') {
            let start = self.byte_offset();
            self.advance();
            let open = self.node("(", start, self.byte_offset(), Vec::new())?;
            let inner = self.test_expression_inner(stop)?;
            self.skip();
            let close = if self.peek(0) == Some(')') {
                let start = self.byte_offset();
                self.advance();
                self.node(")", start, self.byte_offset(), Vec::new())?
            } else {
                self.node(")", self.byte_offset(), self.byte_offset(), Vec::new())?
            };
            let mut children = vec![open.clone()];
            if let Some(inner) = inner {
                children.push(inner);
            }
            children.push(close.clone());
            return self
                .node("parenthesized_expression", open.start, close.end, children)
                .map(Some);
        }
        if current == Some('-') && Lexer::is_letter(self.unit(1)) {
            let saved = self.position();
            let start = self.byte_offset();
            self.advance();
            while Lexer::is_name(self.unit(0)) {
                self.advance();
            }
            if !(matches!(self.peek(0), Some(' ' | '\t' | '\n')) || self.peek(0).is_none()) {
                self.restore(saved);
                return self.test_operand(stop);
            }
            let operator = self.node("test_operator", start, self.byte_offset(), Vec::new())?;
            let content_start = self.lexer.i;
            self.skip();
            let Some(operand) = self.test_operand(stop)? else {
                let skipped =
                    String::from_utf16_lossy(&self.lexer.units[content_start..self.lexer.i]);
                let only_space =
                    skipped.chars().all(|character| matches!(character, ' ' | '\t' | '\n'));
                if !only_space {
                    let missing = self.node(
                        "test_rhs_missing",
                        operator.end,
                        self.byte_offset(),
                        Vec::new(),
                    )?;
                    return self
                        .node(
                            "unary_expression",
                            operator.start,
                            self.byte_offset(),
                            vec![operator, missing],
                        )
                        .map(Some);
                }
                return Ok(Some(operator));
            };
            return self
                .node("unary_expression", operator.start, operand.end, vec![operator, operand])
                .map(Some);
        }
        self.test_comparison(stop)
    }

    /// `sn`: a test-expression comparison.
    fn test_comparison(&mut self, stop: &'static str) -> Result<Option<Node>, Abort> {
        self.skip();
        let Some(left) = self.test_operand(stop)? else {
            return Ok(None);
        };
        self.skip();
        let first = self.peek(0);
        let second = self.peek(1);
        let start = self.byte_offset();
        let operator = match (first, second, stop) {
            (Some('='), Some('='), _) => Some("=="),
            (Some('!'), Some('='), _) => Some("!="),
            (Some('='), Some('~'), _) => Some("=~"),
            (Some('='), _, _) if second != Some('=') => Some("="),
            (Some('<'), _, "]]") if second != Some('<') => Some("<"),
            (Some('>'), _, "]]") if second != Some('>') => Some(">"),
            (Some('-'), _, _) if Lexer::is_letter(self.unit(1)) => Some("test_operator"),
            _ => None,
        };
        let Some(operator) = operator else {
            return Ok(Some(left));
        };
        if operator == "test_operator" {
            self.advance();
            while Lexer::is_name(self.unit(0)) {
                self.advance();
            }
        } else if operator == "==" || operator == "!=" || operator == "=~" {
            self.advance();
            self.advance();
        } else {
            self.advance();
        }
        let operator_node = self.node(operator, start, self.byte_offset(), Vec::new())?;
        if stop == "]]" {
            if operator == "=~" {
                self.skip();
                let current = self.peek(0);
                let mut right = None;
                if matches!(current, Some('"' | '\'')) {
                    let saved = self.position();
                    right = if current == Some('"') {
                        Some(self.double_string()?)
                    } else {
                        let token = self.next_token(Mode::Arg);
                        Some(self.token_node("raw_string", &token)?)
                    };
                    let after = self.lexer.i;
                    let mut look = after;
                    while look < self.lexer.len && matches!(self.units_at(look), Some(' ' | '\t')) {
                        look += 1;
                    }
                    let next = self.units_at(look);
                    let mut escaped = look + 1;
                    loop {
                        match self.units_at(escaped) {
                            Some('\\') if self.units_at(escaped + 1) == Some('\n') => escaped += 2,
                            Some('\\')
                                if self.units_at(escaped + 1) == Some('\r')
                                    && self.units_at(escaped + 2) == Some('\n') =>
                            {
                                escaped += 3;
                            }
                            _ => break,
                        }
                    }
                    let closing = self.units_at(escaped);
                    let spaced = look > after;
                    let valid = (next == Some(']') && closing == Some(']') && spaced)
                        || (next == Some('&') && closing == Some('&'))
                        || (next == Some('|') && closing == Some('|') && spaced)
                        || next == Some('\n')
                        || next.is_none();
                    if !valid {
                        self.restore(saved);
                        right = None;
                    }
                }
                let right = match right {
                    Some(right) => Some(right),
                    None => self.test_regex(true)?,
                };
                let Some(right) = right else {
                    return self.test_missing(left, operator_node);
                };
                return self
                    .node(
                        "binary_expression",
                        left.start,
                        right.end,
                        vec![left, operator_node, right],
                    )
                    .map(Some);
            }
            if operator == "=" {
                let Some(right) = self.test_regex(false)? else {
                    return self.test_missing(left, operator_node);
                };
                return self
                    .node(
                        "binary_expression",
                        left.start,
                        right.end,
                        vec![left, operator_node, right],
                    )
                    .map(Some);
            }
            if operator == "==" || operator == "!=" {
                let right = self.test_rhs_words()?;
                let Some(last) = right.last().cloned() else {
                    return self.test_missing(left, operator_node);
                };
                let mut children = vec![left, operator_node];
                children.extend(right);
                return self
                    .node("binary_expression", children[0].start, last.end, children)
                    .map(Some);
            }
        }
        let Some(right) = self.test_operand(stop)? else {
            return self.test_missing(left, operator_node);
        };
        self.node("binary_expression", left.start, right.end, vec![left, operator_node, right])
            .map(Some)
    }

    /// `J`: a comparison with its right-hand side missing.
    fn test_missing(&mut self, left: Node, operator: Node) -> Result<Option<Node>, Abort> {
        let end = self.byte_offset();
        let missing = self.node("test_rhs_missing", operator.end, end, Vec::new())?;
        self.node("binary_expression", left.start, end, vec![left, operator, missing]).map(Some)
    }

    /// `P`: a test-expression operand.
    fn test_operand(&mut self, stop: &'static str) -> Result<Option<Node>, Abort> {
        self.skip();
        if stop == "]"
            && self.peek(0) == Some(']')
            && self.unit(1).is_none_or(is_separator_except_paren_unit)
        {
            return Ok(None);
        }
        if stop == "]]"
            && self.peek(0) == Some(']')
            && self.peek(1) == Some(']')
            && self.unit(2).is_none_or(is_separator_except_paren_unit)
        {
            return Ok(None);
        }
        self.word(Mode::Arg)
    }

    /// `ve`: a regex right-hand side.
    fn test_regex(&mut self, unquoted: bool) -> Result<Option<Node>, Abort> {
        self.skip();
        let start = self.byte_offset();
        let mut depth = 0i32;
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('\\') {
                self.advance();
                self.advance();
                continue;
            }
            if current == Some('\n') {
                if depth == 0 {
                    break;
                }
                self.advance();
                continue;
            }
            if let Some(quote @ ('"' | '\'')) = current {
                self.advance();
                while !self.at_end() && self.peek(0) != Some(quote) {
                    if quote == '"' && self.peek(0) == Some('\\') {
                        self.advance();
                    }
                    self.advance();
                }
                if self.peek(0) == Some(quote) {
                    self.advance();
                }
                continue;
            }
            if current == Some('`') {
                self.advance();
                while !self.at_end() && self.peek(0) != Some('`') {
                    if self.peek(0) == Some('\\') {
                        self.advance();
                    }
                    self.advance();
                }
                if self.peek(0) == Some('`') {
                    self.advance();
                }
                continue;
            }
            if depth == 0 {
                if matches!(current, Some(' ' | '\t')) {
                    break;
                }
                if current == Some('&') || (!unquoted && current == Some('|')) {
                    break;
                }
                if current == Some(')') {
                    break;
                }
            }
            if current == Some('(') {
                depth += 1;
            } else if current == Some(')') && depth > 0 {
                depth -= 1;
            }
            self.advance();
        }
        if self.byte_offset() == start {
            return Ok(None);
        }
        self.node("regex", start, self.byte_offset(), Vec::new()).map(Some)
    }

    /// `rn`: the words after an `==`/`!=` test operator.
    fn test_rhs_words(&mut self) -> Result<Vec<Node>, Abort> {
        self.skip();
        let mut children = Vec::new();
        let start = self.byte_offset();
        let unit_start = self.lexer.i;
        let mut depth = 0i32;
        let flush = |parser: &mut Self,
                     children: &mut Vec<Node>,
                     start: usize,
                     unit_start: usize|
         -> Result<(), Abort> {
            if parser.lexer.i > unit_start {
                let slice =
                    String::from_utf16_lossy(&parser.lexer.units[unit_start..parser.lexer.i]);
                let kind = if is_number_text(&slice) { "number" } else { "extglob_pattern" };
                children.push(parser.node(kind, start, parser.byte_offset(), Vec::new())?);
            }
            Ok(())
        };
        let mut start = start;
        let mut unit_start = unit_start;
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('\\') {
                self.advance();
                self.advance();
                continue;
            }
            if current == Some('\n') {
                if depth == 0 {
                    break;
                }
                self.advance();
                continue;
            }
            if depth == 0 && matches!(current, Some('&' | '|')) {
                break;
            }
            if depth == 0 && matches!(current, Some(' ' | '\t')) {
                let mut look = self.lexer.i;
                loop {
                    match self.units_at(look) {
                        Some(' ' | '\t') => look += 1,
                        Some('\\') if self.units_at(look + 1) == Some('\n') => look += 2,
                        Some('\\')
                            if self.units_at(look + 1) == Some('\r')
                                && self.units_at(look + 2) == Some('\n') =>
                        {
                            look += 3;
                        }
                        _ => break,
                    }
                }
                let next = self.units_at(look);
                let mut closing = look + 1;
                loop {
                    match self.units_at(closing) {
                        Some('\\') if self.units_at(closing + 1) == Some('\n') => closing += 2,
                        Some('\\')
                            if self.units_at(closing + 1) == Some('\r')
                                && self.units_at(closing + 2) == Some('\n') =>
                        {
                            closing += 3;
                        }
                        _ => break,
                    }
                }
                let after = self.units_at(closing);
                if (next == Some(']') && after == Some(']'))
                    || (next == Some('&') && after == Some('&'))
                    || (next == Some('|') && after == Some('|'))
                    || next == Some('#')
                    || next == Some('\n')
                {
                    break;
                }
                self.advance();
                continue;
            }
            if current == Some('$') {
                let next = self.peek(1);
                if next == Some('\'') {
                    flush(self, &mut children, start, unit_start)?;
                    let token = self.next_token(Mode::Arg);
                    children.push(self.token_node("ansi_c_string", &token)?);
                    start = self.byte_offset();
                    unit_start = self.lexer.i;
                    continue;
                }
                if next == Some('"') {
                    flush(self, &mut children, start, unit_start)?;
                    let begin = self.byte_offset();
                    self.advance();
                    children.push(self.node("$", begin, self.byte_offset(), Vec::new())?);
                    children.push(self.double_string()?);
                    start = self.byte_offset();
                    unit_start = self.lexer.i;
                    continue;
                }
                if next == Some('(')
                    || next == Some('{')
                    || next.is_some_and(|character| {
                        character.is_ascii_alphabetic() || character == '_'
                    })
                    || next.is_some_and(|character| {
                        matches!(character, '?' | '$' | '@' | '*' | '#' | '-' | '!' | '_')
                    })
                {
                    flush(self, &mut children, start, unit_start)?;
                    if let Some(expansion) = self.expansion()? {
                        children.push(expansion);
                    }
                    start = self.byte_offset();
                    unit_start = self.lexer.i;
                    continue;
                }
            }
            if current == Some('"') {
                flush(self, &mut children, start, unit_start)?;
                children.push(self.double_string()?);
                start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            if current == Some('\'') {
                flush(self, &mut children, start, unit_start)?;
                let token = self.next_token(Mode::Arg);
                children.push(self.token_node("raw_string", &token)?);
                start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            if current == Some('`') {
                flush(self, &mut children, start, unit_start)?;
                children.push(self.backtick()?);
                start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            if matches!(current, Some('<' | '>')) && self.peek(1) == Some('(') {
                flush(self, &mut children, start, unit_start)?;
                if let Some(node) = self.process_substitution()? {
                    children.push(node);
                }
                start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            if current == Some(')') && depth == 0 {
                break;
            }
            if current == Some('(') {
                depth += 1;
            } else if current == Some(')') && depth > 0 {
                depth -= 1;
            }
            self.advance();
        }
        flush(self, &mut children, start, unit_start)?;
        Ok(children)
    }

    fn units_at(&self, index: usize) -> Option<char> {
        self.lexer.units.get(index).and_then(|unit| char::from_u32(u32::from(*unit)))
    }
}

fn is_separator_unit(unit: u16) -> bool {
    matches!(
        char::from_u32(u32::from(unit)),
        Some(' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>')
    )
}

/// `oe`: a separator other than `(`.
fn is_separator_except_paren_unit(unit: u16) -> bool {
    is_separator_unit(unit) && char::from_u32(u32::from(unit)) != Some('(')
}

/// One row of the reference's arithmetic operator table: the three lookahead
/// characters, the operator text and its length.
type OperatorRow = (Option<char>, Option<char>, Option<char>, &'static str, usize);

/// `on`: the reference's arithmetic precedence table.
fn arithmetic_precedence(operator: &str) -> Option<i32> {
    Some(match operator {
        "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "<<=" | ">>=" | "&=" | "^=" | "|=" => 2,
        "||" => 4,
        "&&" => 5,
        "|" => 6,
        "^" => 7,
        "&" => 8,
        "==" | "!=" => 9,
        "<" | ">" | "<=" | ">=" => 10,
        "<<" | ">>" => 11,
        "+" | "-" => 12,
        "*" | "/" | "%" => 13,
        "**" => 14,
        _ => return None,
    })
}

/// `Ln`: the reference's right-associative operators.
fn arithmetic_right_associative(operator: &str) -> bool {
    matches!(
        operator,
        "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "<<=" | ">>=" | "&=" | "^=" | "|=" | "**"
    )
}

impl Parser {
    /// `A`: one word.
    fn word(&mut self, _mode: Mode) -> Result<Option<Node>, Abort> {
        self.skip();
        let mut children = Vec::new();
        while !self.at_end() {
            let current = self.peek(0);
            if matches!(current, Some(' ' | '\t' | '\n' | '\r' | '|' | '&' | ';' | '(' | ')'))
                || current.is_none()
            {
                break;
            }
            if matches!(current, Some('<' | '>')) {
                if self.peek(1) == Some('(') {
                    if let Some(node) = self.process_substitution()? {
                        children.push(node);
                    }
                    continue;
                }
                break;
            }
            if current == Some('"') {
                children.push(self.double_string()?);
                continue;
            }
            if current == Some('\'') {
                let token = self.next_token(Mode::Arg);
                children.push(self.token_node("raw_string", &token)?);
                continue;
            }
            if current == Some('$') {
                let next = self.peek(1);
                if next == Some('\'') {
                    let token = self.next_token(Mode::Arg);
                    children.push(self.token_node("ansi_c_string", &token)?);
                    continue;
                }
                if next == Some('"') {
                    let start = self.byte_offset();
                    self.advance();
                    let dollar = Node {
                        kind: "$".to_owned(),
                        text: "$".to_owned(),
                        start,
                        end: start + 1,
                        children: Vec::new(),
                    };
                    children.push(self.budget_node(dollar)?);
                    children.push(self.double_string()?);
                    continue;
                }
                if next == Some('`') {
                    let start = self.byte_offset();
                    self.advance();
                    let dollar = Node {
                        kind: "$".to_owned(),
                        text: "$".to_owned(),
                        start,
                        end: start + 1,
                        children: Vec::new(),
                    };
                    children.push(self.budget_node(dollar)?);
                    continue;
                }
                if let Some(expansion) = self.expansion()? {
                    children.push(expansion);
                }
                continue;
            }
            if current == Some('`') {
                if self.in_backtick > 0 {
                    break;
                }
                children.push(self.backtick()?);
                continue;
            }
            if current == Some('{') {
                if let Some(brace) = self.brace_expression()? {
                    children.push(brace);
                    continue;
                }
                let next = self.peek(1);
                if matches!(next, Some(';' | '|' | '&' | '\n' | ')' | ' ' | '\t')) || next.is_none()
                {
                    let start = self.byte_offset();
                    self.advance();
                    children.push(self.node("word", start, self.byte_offset(), Vec::new())?);
                    continue;
                }
                if let Some(alternatives) = self.brace_alternatives()? {
                    children.extend(alternatives);
                    continue;
                }
            }
            if current == Some('}') {
                let start = self.byte_offset();
                self.advance();
                children.push(self.node("word", start, self.byte_offset(), Vec::new())?);
                continue;
            }
            if matches!(current, Some('[' | ']')) {
                let start = self.byte_offset();
                self.advance();
                children.push(self.node("word", start, self.byte_offset(), Vec::new())?);
                continue;
            }
            let Some(raw) = self.raw_word()? else {
                break;
            };
            if raw.kind == "word"
                && regex_hash_number(&raw.text)
                && self.peek(0) == Some('$')
                && matches!(self.peek(1), Some('{' | '('))
                && let Some(expansion) = self.expansion()?
            {
                let end = expansion.end;
                let number = self.node("number", raw.start, end, vec![expansion])?;
                children.push(number);
                continue;
            }
            children.push(raw);
        }
        if children.is_empty() {
            return Ok(None);
        }
        if children.len() == 1 {
            return Ok(children.pop());
        }
        let Some(first) = children.first() else {
            return Ok(None);
        };
        let Some(last) = children.last() else {
            return Ok(None);
        };
        let (start, end) = (first.start, last.end);
        self.node("concatenation", start, end, children).map(Some)
    }

    fn budget_node(&mut self, node: Node) -> Result<Node, Abort> {
        self.budget()?;
        Ok(node)
    }

    /// `Ue`: an unquoted word fragment.
    fn raw_word(&mut self) -> Result<Option<Node>, Abort> {
        let start = self.byte_offset();
        let unit_start = self.lexer.i;
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('\\') {
                if self.lexer.i + 1 >= self.lexer.len {
                    break;
                }
                if self.peek(1) == Some('\n') {
                    break;
                }
                self.advance();
                self.advance();
                continue;
            }
            if matches!(
                current,
                Some(
                    ' ' | '\t'
                        | '\n'
                        | '\r'
                        | '|'
                        | '&'
                        | ';'
                        | '('
                        | ')'
                        | '<'
                        | '>'
                        | '"'
                        | '\''
                        | '$'
                        | '`'
                        | '{'
                        | '}'
                        | '['
                        | ']'
                )
            ) || current.is_none()
            {
                break;
            }
            self.advance();
        }
        if self.byte_offset() == start {
            return Ok(None);
        }
        let slice = String::from_utf16_lossy(&self.lexer.units[unit_start..self.lexer.i]);
        let kind = if is_number_text(&slice) { "number" } else { "word" };
        self.node(kind, start, self.byte_offset(), Vec::new()).map(Some)
    }

    /// `W`: a double-quoted string.
    fn double_string(&mut self) -> Result<Node, Abort> {
        let start = self.byte_offset();
        self.advance();
        self.in_dquote += 1;
        let quote_start = self.byte_offset();
        let mut children = vec![self.node("\"", start, quote_start, Vec::new())?];
        let mut content_start = self.byte_offset();
        let mut unit_start = self.lexer.i;
        let flush = |parser: &mut Self,
                     children: &mut Vec<Node>,
                     content_start: usize,
                     unit_start: usize|
         -> Result<(), Abort> {
            if parser.byte_offset() > content_start {
                let slice =
                    String::from_utf16_lossy(&parser.lexer.units[unit_start..parser.lexer.i]);
                if !slice.bytes().all(|byte| byte == b' ' || byte == b'\t') {
                    children.push(parser.node(
                        "string_content",
                        content_start,
                        parser.byte_offset(),
                        Vec::new(),
                    )?);
                }
            }
            Ok(())
        };
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('"') {
                break;
            }
            if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                self.advance();
                self.advance();
                continue;
            }
            if current == Some('\n') {
                flush(self, &mut children, content_start, unit_start)?;
                self.advance();
                content_start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            if current == Some('$') {
                let next = self.peek(1);
                let expansion_start = matches!(next, Some('(' | '{'))
                    || next.is_some_and(|c| Lexer::is_letter(Some(c as u16)))
                    || next.is_some_and(|c| {
                        matches!(c, '?' | '$' | '@' | '*' | '#' | '-' | '!' | '_')
                    })
                    || next.is_some_and(|c| c.is_ascii_digit());
                if expansion_start {
                    flush(self, &mut children, content_start, unit_start)?;
                    if let Some(expansion) = self.expansion()? {
                        children.push(expansion);
                    }
                    content_start = self.byte_offset();
                    unit_start = self.lexer.i;
                    continue;
                }
                if next != Some('"') && next.is_some() {
                    flush(self, &mut children, content_start, unit_start)?;
                    let start = self.byte_offset();
                    self.advance();
                    children.push(self.node("$", start, self.byte_offset(), Vec::new())?);
                    content_start = self.byte_offset();
                    unit_start = self.lexer.i;
                    continue;
                }
            }
            if current == Some('`') {
                flush(self, &mut children, content_start, unit_start)?;
                children.push(self.backtick()?);
                content_start = self.byte_offset();
                unit_start = self.lexer.i;
                continue;
            }
            self.advance();
        }
        flush(self, &mut children, content_start, unit_start)?;
        let close = if self.peek(0) == Some('"') {
            let start = self.byte_offset();
            self.advance();
            self.node("\"", start, self.byte_offset(), Vec::new())?
        } else {
            self.node("\"", self.byte_offset(), self.byte_offset(), Vec::new())?
        };
        children.push(close.clone());
        self.in_dquote -= 1;
        self.node("string", start, close.end, children)
    }

    /// `q`: an expansion, command/arithmetic substitution or ANSI-C string.
    fn expansion(&mut self) -> Result<Option<Node>, Abort> {
        let next = self.peek(1);
        let start = self.byte_offset();
        if next == Some('(') && self.peek(2) == Some('(') {
            self.advance();
            self.advance();
            self.advance();
            let open = self.node("$((", start, self.byte_offset(), Vec::new())?;
            let position = self.position();
            let expressions = self.expression_list("))", "var")?;
            self.skip();
            let mut failed = false;
            if self.peek(0) != Some(')') || self.peek(1) != Some(')') {
                self.error_recover(position, "))");
                failed = true;
            }
            let close = if self.peek(0) == Some(')') && self.peek(1) == Some(')') {
                let start = self.byte_offset();
                self.advance();
                self.advance();
                self.node("))", start, self.byte_offset(), Vec::new())?
            } else {
                self.node("))", self.byte_offset(), self.byte_offset(), Vec::new())?
            };
            let mut children = vec![open.clone()];
            children.extend(expressions);
            children.push(close.clone());
            return self
                .node(
                    if failed { "ERROR" } else { "arithmetic_expansion" },
                    start,
                    close.end,
                    children,
                )
                .map(Some);
        }
        if next == Some('[') {
            self.advance();
            self.advance();
            let open = self.node("$[", start, self.byte_offset(), Vec::new())?;
            let position = self.position();
            let expressions = self.expression_list("]", "var")?;
            self.skip();
            let mut failed = false;
            if self.peek(0) != Some(']') {
                self.error_recover(position, "]");
                failed = true;
            }
            let close = if self.peek(0) == Some(']') {
                let start = self.byte_offset();
                self.advance();
                self.node("]", start, self.byte_offset(), Vec::new())?
            } else {
                self.node("]", self.byte_offset(), self.byte_offset(), Vec::new())?
            };
            let mut children = vec![open.clone()];
            children.extend(expressions);
            children.push(close.clone());
            return self
                .node(
                    if failed { "ERROR" } else { "arithmetic_expansion" },
                    start,
                    close.end,
                    children,
                )
                .map(Some);
        }
        if next == Some('(') {
            self.advance();
            self.advance();
            let open = self.node("$(", start, self.byte_offset(), Vec::new())?;
            let saved_dquote = self.in_dquote;
            self.in_dquote = 0;
            let mut inner = self.statement_list(Some(")"))?;
            self.in_dquote = saved_dquote;
            self.skip();
            let mut failed = false;
            let close = if self.peek(0) == Some(')') {
                let start = self.byte_offset();
                self.advance();
                self.node(")", start, self.byte_offset(), Vec::new())?
            } else {
                failed = true;
                let error_start = self.byte_offset();
                let mut depth = 1i32;
                while !self.at_end() {
                    let current = self.peek(0);
                    if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                        self.advance();
                        self.advance();
                        continue;
                    }
                    if let Some(quote @ ('"' | '\'')) = current {
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some(quote) {
                            if quote == '"' && self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some(quote) {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('`') {
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some('`') {
                            if self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some('`') {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('$') {
                        self.advance();
                        self.advance();
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('\'') {
                        self.advance();
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some('\'') {
                            if self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some('\'') {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('(') {
                        depth += 1;
                    } else if current == Some(')') {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    self.advance();
                }
                inner.push(self.node("ERROR", error_start, self.byte_offset(), Vec::new())?);
                if self.peek(0) == Some(')') {
                    let start = self.byte_offset();
                    self.advance();
                    self.node(")", start, self.byte_offset(), Vec::new())?
                } else {
                    self.node("ERROR", self.byte_offset(), self.byte_offset(), Vec::new())?
                }
            };
            if !failed
                && inner.len() == 1
                && inner[0].kind == "redirected_statement"
                && inner[0].children.len() == 1
                && inner[0].children[0].kind == "file_redirect"
            {
                let children = inner[0].children.clone();
                inner = children;
            }
            let mut children = vec![open.clone()];
            children.extend(inner);
            children.push(close.clone());
            return self
                .node(
                    if failed { "ERROR" } else { "command_substitution" },
                    start,
                    close.end,
                    children,
                )
                .map(Some);
        }
        if next == Some('{') {
            self.advance();
            self.advance();
            let open = self.node("${", start, self.byte_offset(), Vec::new())?;
            let mut parts = self.parameter_parts()?;
            let mut failed = false;
            while self.peek(0) == Some('\n') {
                self.advance();
            }
            let close = if self.peek(0) == Some('}') {
                let start = self.byte_offset();
                self.advance();
                self.node("}", start, self.byte_offset(), Vec::new())?
            } else {
                failed = true;
                let error_start = self.byte_offset();
                let mut depth = 1i32;
                while !self.at_end() {
                    let current = self.peek(0);
                    if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                        self.advance();
                        self.advance();
                        continue;
                    }
                    if let Some(quote @ ('"' | '\'')) = current {
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some(quote) {
                            if quote == '"' && self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some(quote) {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('(') {
                        let mut nesting = 1i32;
                        self.advance();
                        self.advance();
                        while !self.at_end() && nesting > 0 {
                            let character = self.peek(0);
                            if (character == Some('\\') && self.lexer.i + 1 < self.lexer.len)
                                || (character == Some('$') && self.peek(1) == Some('$'))
                            {
                                self.advance();
                            } else if character == Some('$') && self.peek(1) == Some('\'') {
                                self.advance();
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some('\'') {
                                    if self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if let Some(quote @ ('"' | '\'')) = character {
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some(quote) {
                                    if quote == '"' && self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if character == Some('`') {
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some('`') {
                                    if self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if character == Some('(') {
                                nesting += 1;
                            } else if character == Some(')') {
                                nesting -= 1;
                            }
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('`') {
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some('`') {
                            if self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some('`') {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('$') {
                        self.advance();
                        self.advance();
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('\'') {
                        self.advance();
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some('\'') {
                            if self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some('\'') {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('{') {
                        depth += 1;
                        self.advance();
                    } else if current == Some('}') {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    self.advance();
                }
                let error = self.node("ERROR", error_start, self.byte_offset(), Vec::new())?;
                let close = if self.peek(0) == Some('}') {
                    let start = self.byte_offset();
                    self.advance();
                    self.node("}", start, self.byte_offset(), Vec::new())?
                } else {
                    self.node("ERROR", self.byte_offset(), self.byte_offset(), Vec::new())?
                };
                parts.push(error);
                close
            };
            if !failed && self.in_dquote > 0 {
                let between = self.text(open.end, close.start);
                if between.contains('\'') {
                    failed = true;
                }
            }
            let mut children = vec![open.clone()];
            children.extend(parts);
            children.push(close.clone());
            return self
                .node(
                    if failed || self.zsh_brace_diff { "ERROR" } else { "expansion" },
                    start,
                    close.end,
                    children,
                )
                .map(Some);
        }
        self.advance();
        let dollar = self.node("$", start, start + 1, Vec::new())?;
        let current = self.peek(0);
        if current == Some('_') && !Lexer::is_name(self.unit(1)) {
            let begin = self.byte_offset();
            self.advance();
            let variable =
                self.node("special_variable_name", begin, self.byte_offset(), Vec::new())?;
            return self
                .node("simple_expansion", start, self.byte_offset(), vec![dollar, variable])
                .map(Some);
        }
        if current.is_some_and(|c| c.is_ascii_alphabetic() || c == '_') {
            let begin = self.byte_offset();
            while Lexer::is_name(self.unit(0)) {
                self.advance();
            }
            let variable = self.node("variable_name", begin, self.byte_offset(), Vec::new())?;
            return self
                .node("simple_expansion", start, self.byte_offset(), vec![dollar, variable])
                .map(Some);
        }
        if current.is_some_and(|c| c.is_ascii_digit()) {
            let begin = self.byte_offset();
            self.advance();
            let variable = self.node("variable_name", begin, self.byte_offset(), Vec::new())?;
            return self
                .node("simple_expansion", start, self.byte_offset(), vec![dollar, variable])
                .map(Some);
        }
        if current.is_some_and(|c| matches!(c, '?' | '$' | '@' | '*' | '#' | '-' | '!' | '_')) {
            let begin = self.byte_offset();
            self.advance();
            let variable =
                self.node("special_variable_name", begin, self.byte_offset(), Vec::new())?;
            return self
                .node("simple_expansion", start, self.byte_offset(), vec![dollar, variable])
                .map(Some);
        }
        if current == Some('\'') {
            self.advance();
            while !self.at_end() && self.peek(0) != Some('\'') {
                if self.peek(0) == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                    self.advance();
                }
                self.advance();
            }
            if self.peek(0) == Some('\'') {
                self.advance();
            }
            return self.node("ansi_c_string", start, self.byte_offset(), Vec::new()).map(Some);
        }
        Ok(Some(dollar))
    }

    /// `Qe`: the parts of a `${...}` expansion.
    fn parameter_parts(&mut self) -> Result<Vec<Node>, Abort> {
        let mut parts = Vec::new();
        self.skip();
        {
            let first = self.peek(0);
            let second = self.peek(1);
            if first == Some('#') && second == Some('!') && self.peek(2) == Some('}') {
                self.advance();
                self.advance();
                return Ok(parts);
            }
            if first == Some('!') && second == Some('#') {
                let mut count = 2usize;
                if self.peek(count) == Some('#') {
                    count += 1;
                }
                if self.peek(count) == Some(' ') {
                    count += 1;
                }
                if self.peek(count) == Some('}') {
                    for _ in 0..count {
                        self.advance();
                    }
                    return Ok(parts);
                }
            }
        }
        if self.peek(0) == Some('#') {
            let start = self.byte_offset();
            self.advance();
            parts.push(self.node("#", start, self.byte_offset(), Vec::new())?);
        }
        let current = self.peek(0);
        if let Some(operator @ ('!' | '=' | '~')) = current
            && (Lexer::is_letter(self.unit(1)) || Lexer::is_digit(self.unit(1)))
        {
            let start = self.byte_offset();
            let operator = operator.to_string();
            self.advance();
            parts.push(self.node(&operator, start, self.byte_offset(), Vec::new())?);
        }
        self.skip();
        if Lexer::is_letter(self.unit(0)) {
            let start = self.byte_offset();
            while Lexer::is_name(self.unit(0)) {
                self.advance();
            }
            parts.push(self.node("variable_name", start, self.byte_offset(), Vec::new())?);
        } else if Lexer::is_digit(self.unit(0)) {
            let start = self.byte_offset();
            while Lexer::is_digit(self.unit(0)) {
                self.advance();
            }
            parts.push(self.node("variable_name", start, self.byte_offset(), Vec::new())?);
        } else if self.unit(0).is_some_and(|unit| {
            matches!(
                char::from_u32(u32::from(unit)),
                Some('?' | '$' | '@' | '*' | '#' | '-' | '!' | '_')
            )
        }) {
            let start = self.byte_offset();
            self.advance();
            parts.push(self.node(
                "special_variable_name",
                start,
                self.byte_offset(),
                Vec::new(),
            )?);
        }
        if self.peek(0) == Some('[') {
            let subject = parts.last().cloned();
            let open_start = self.byte_offset();
            self.advance();
            let open = self.node("[", open_start, self.byte_offset(), Vec::new())?;
            let inner = self.arithmetic_subscript()?;
            self.skip();
            let close_start = self.byte_offset();
            if self.peek(0) == Some(']') {
                self.advance();
            }
            let close = self.node("]", close_start, self.byte_offset(), Vec::new())?;
            if let Some(subject) = subject {
                let mut children = vec![subject.clone(), open];
                if let Some(inner) = inner {
                    children.push(inner);
                }
                children.push(close);
                let subscript =
                    self.node("subscript", subject.start, self.byte_offset(), children)?;
                if let Some(last) = parts.last_mut() {
                    *last = subscript;
                }
            }
        }
        self.skip();
        let current = self.peek(0);
        if let Some(operator @ ('*' | '@')) = current
            && self.peek(1) == Some('}')
        {
            let start = self.byte_offset();
            let operator = operator.to_string();
            self.advance();
            parts.push(self.node(&operator, start, self.byte_offset(), Vec::new())?);
            return Ok(parts);
        }
        if current == Some('@') && Lexer::is_letter(self.unit(1)) {
            let start = self.byte_offset();
            self.advance();
            parts.push(self.node("@", start, self.byte_offset(), Vec::new())?);
            while Lexer::is_name(self.unit(0)) {
                self.advance();
            }
            return Ok(parts);
        }
        let current = self.peek(0);
        if current == Some(':') {
            let next = self.peek(1);
            if next == Some('}') {
                self.advance();
                return Ok(parts);
            }
            if !matches!(next, Some('-' | '=' | '?' | '+')) {
                self.advance();
                self.skip();
                let current = self.peek(0);
                let first = if current == Some('-') && Lexer::is_digit(self.unit(1)) {
                    let start = self.byte_offset();
                    self.advance();
                    while Lexer::is_digit(self.unit(0)) {
                        self.advance();
                    }
                    Some(self.node("number", start, self.byte_offset(), Vec::new())?)
                } else {
                    self.single_expression(":}", "var")?
                };
                if let Some(first) = first {
                    parts.push(first);
                }
                self.skip();
                if self.peek(0) == Some(':') {
                    self.advance();
                    self.skip();
                    let current = self.peek(0);
                    let second = if current == Some('-') && Lexer::is_digit(self.unit(1)) {
                        let start = self.byte_offset();
                        self.advance();
                        while Lexer::is_digit(self.unit(0)) {
                            self.advance();
                        }
                        Some(self.node("number", start, self.byte_offset(), Vec::new())?)
                    } else {
                        self.single_expression("}", "var")?
                    };
                    if let Some(second) = second {
                        parts.push(second);
                    }
                }
                return Ok(parts);
            }
        }
        if let Some(operator @ (':' | '#' | '%' | '/' | '^' | ',' | '-' | '=' | '?' | '+')) =
            current
        {
            let start = self.byte_offset();
            let next = self.peek(1);
            let text = if operator == ':'
                && let Some(next @ ('-' | '=' | '?' | '+')) = next
            {
                self.advance();
                self.advance();
                format!("{operator}{next}")
            } else if matches!(operator, '#' | '%' | '/' | '^' | ',') && next == Some(operator) {
                self.advance();
                self.advance();
                format!("{operator}{operator}")
            } else {
                self.advance();
                operator.to_string()
            };
            parts.push(self.node(&text, start, self.byte_offset(), Vec::new())?);
            let is_pattern = matches!(
                text.as_str(),
                "#" | "##" | "%" | "%%" | "/" | "//" | "^" | "^^" | "," | ",,"
            );
            if text == "/" || text == "//" {
                let current = self.peek(0);
                if let Some(operator @ ('#' | '%')) = current {
                    let start = self.byte_offset();
                    let operator = operator.to_string();
                    self.advance();
                    parts.push(self.node(&operator, start, self.byte_offset(), Vec::new())?);
                }
                if self.peek(0) == Some('"') {
                    parts.push(self.double_string()?);
                    if let Some(regex) = self.word_regex_or_array("regex", true)? {
                        parts.push(regex);
                    }
                } else if let Some(regex) = self.word_regex_or_array("regex", true)? {
                    parts.push(regex);
                }
                if self.peek(0) == Some('/') {
                    let start = self.byte_offset();
                    self.advance();
                    parts.push(self.node("/", start, self.byte_offset(), Vec::new())?);
                    if let Some(replacement) = self.word_regex_or_array("replword", false)? {
                        if replacement.kind == "concatenation"
                            && replacement.children.len() == 2
                            && replacement.children[0].kind == "command_substitution"
                        {
                            parts.push(replacement.children[0].clone());
                            parts.push(replacement.children[1].clone());
                        } else {
                            parts.push(replacement);
                        }
                    }
                }
            } else if matches!(text.as_str(), "#" | "##" | "%" | "%%") {
                for part in self.pattern_parts()? {
                    parts.push(part);
                }
            } else {
                let mode = if is_pattern { "regex" } else { "word" };
                if let Some(part) = self.word_regex_or_array(mode, false)? {
                    parts.push(part);
                }
            }
        }
        Ok(parts)
    }

    /// `ze`: the subscript expression inside `${...[...]}`.
    fn arithmetic_subscript(&mut self) -> Result<Option<Node>, Abort> {
        self.skip();
        let current = self.peek(0);
        if matches!(current, Some('@' | '*')) && self.peek(1) == Some(']') {
            let start = self.byte_offset();
            self.advance();
            return self.node("word", start, self.byte_offset(), Vec::new()).map(Some);
        }
        if current == Some('(') && self.peek(1) == Some('(') {
            let start = self.byte_offset();
            self.advance();
            self.advance();
            let open = self.node("((", start, self.byte_offset(), Vec::new())?;
            let expressions = self.expression_list("))", "var")?;
            self.skip();
            let close = if self.peek(0) == Some(')') && self.peek(1) == Some(')') {
                let start = self.byte_offset();
                self.advance();
                self.advance();
                self.node("))", start, self.byte_offset(), Vec::new())?
            } else {
                self.node("))", self.byte_offset(), self.byte_offset(), Vec::new())?
            };
            let mut children = vec![open.clone()];
            children.extend(expressions);
            children.push(close.clone());
            return self.node("compound_statement", open.start, close.end, children).map(Some);
        }
        self.single_expression("]", "word")
    }

    /// `Y`: an array, a regex, or a word/replacement word.
    fn word_regex_or_array(
        &mut self,
        mode: &'static str,
        slash_terminated: bool,
    ) -> Result<Option<Node>, Abort> {
        let start = self.byte_offset();
        if mode == "word" && self.peek(0) == Some('(') {
            self.advance();
            let mut children = vec![self.node("(", start, self.byte_offset(), Vec::new())?];
            while !self.at_end() {
                self.skip();
                let current = self.peek(0);
                if matches!(current, Some(')' | '}' | '\n')) || current.is_none() {
                    break;
                }
                let content_start = self.byte_offset();
                while !self.at_end() {
                    let current = self.peek(0);
                    if matches!(current, Some(')' | '}' | ' ' | '\t' | '\n')) || current.is_none() {
                        break;
                    }
                    if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                        self.advance();
                        self.advance();
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('$') {
                        self.advance();
                        self.advance();
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('\'') {
                        self.advance();
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some('\'') {
                            if self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some('\'') {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('$') && self.peek(1) == Some('(') {
                        self.zsh_brace_diff = true;
                    }
                    if let Some(quote @ ('"' | '\'')) = current {
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some(quote) {
                            if quote == '"' && self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some(quote) {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('`') {
                        self.zsh_brace_diff = true;
                        self.advance();
                        while !self.at_end() && self.peek(0) != Some('`') {
                            if self.peek(0) == Some('\\') {
                                self.advance();
                            }
                            self.advance();
                        }
                        if self.peek(0) == Some('`') {
                            self.advance();
                        }
                        continue;
                    }
                    if current == Some('{') {
                        self.zsh_brace_diff = true;
                    }
                    self.advance();
                }
                if self.byte_offset() > content_start {
                    children.push(self.node(
                        "word",
                        content_start,
                        self.byte_offset(),
                        Vec::new(),
                    )?);
                } else {
                    break;
                }
            }
            if self.peek(0) == Some(')') {
                let start = self.byte_offset();
                self.advance();
                children.push(self.node(")", start, self.byte_offset(), Vec::new())?);
            }
            while self.peek(0) == Some('\n') {
                self.advance();
            }
            return self.node("array", start, self.byte_offset(), children).map(Some);
        }
        if mode == "regex" {
            while !self.at_end() {
                let current = self.peek(0);
                if current == Some('{') {
                    self.zsh_brace_diff = true;
                }
                if current == Some('}') {
                    break;
                }
                if slash_terminated && current == Some('/') {
                    break;
                }
                if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                    self.advance();
                    self.advance();
                    continue;
                }
                if let Some(quote @ ('"' | '\'')) = current {
                    self.advance();
                    while !self.at_end() && self.peek(0) != Some(quote) {
                        if self.peek(0) == Some('\\') {
                            self.advance();
                        }
                        self.advance();
                    }
                    if self.peek(0) == Some(quote) {
                        self.advance();
                    }
                    continue;
                }
                if current == Some('`') {
                    self.zsh_brace_diff = true;
                    self.advance();
                    while !self.at_end() && self.peek(0) != Some('`') {
                        if self.peek(0) == Some('\\') {
                            self.advance();
                        }
                        self.advance();
                    }
                    if self.peek(0) == Some('`') {
                        self.advance();
                    }
                    continue;
                }
                if current == Some('$') {
                    let next = self.peek(1);
                    if next == Some('{') {
                        let mut depth = 0i32;
                        self.advance();
                        self.advance();
                        depth += 1;
                        while !self.at_end() && depth > 0 {
                            let character = self.peek(0);
                            if (character == Some('\\') && self.lexer.i + 1 < self.lexer.len)
                                || (character == Some('$') && self.peek(1) == Some('$'))
                            {
                                self.advance();
                            } else if character == Some('$') && self.peek(1) == Some('\'') {
                                self.advance();
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some('\'') {
                                    if self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if let Some(quote @ ('"' | '\'')) = character {
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some(quote) {
                                    if quote == '"' && self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if character == Some('`') {
                                self.zsh_brace_diff = true;
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some('`') {
                                    if self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if character == Some('$') && self.peek(1) == Some('{') {
                                depth += 1;
                                self.advance();
                            } else if (character == Some('$') && self.peek(1) == Some('('))
                                || character == Some('{')
                            {
                                self.zsh_brace_diff = true;
                            } else if character == Some('}') {
                                depth -= 1;
                            }
                            self.advance();
                        }
                        continue;
                    }
                    if next == Some('(') {
                        self.zsh_brace_diff = true;
                        let mut depth = 0i32;
                        self.advance();
                        self.advance();
                        depth += 1;
                        while !self.at_end() && depth > 0 {
                            let character = self.peek(0);
                            if (character == Some('\\') && self.lexer.i + 1 < self.lexer.len)
                                || (character == Some('$') && self.peek(1) == Some('$'))
                            {
                                self.advance();
                            } else if character == Some('$') && self.peek(1) == Some('\'') {
                                self.advance();
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some('\'') {
                                    if self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if let Some(quote @ ('"' | '\'')) = character {
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some(quote) {
                                    if quote == '"' && self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if character == Some('`') {
                                self.advance();
                                while !self.at_end() && self.peek(0) != Some('`') {
                                    if self.peek(0) == Some('\\') {
                                        self.advance();
                                    }
                                    self.advance();
                                }
                            } else if character == Some('(') {
                                depth += 1;
                            } else if character == Some(')') {
                                depth -= 1;
                            }
                            self.advance();
                        }
                        continue;
                    }
                }
                self.advance();
            }
            let end = self.byte_offset();
            if end == start {
                return Ok(None);
            }
            return self.node("regex", start, end, Vec::new()).map(Some);
        }
        let mut parts = Vec::new();
        let mut content_start = self.byte_offset();
        let flush = |parser: &mut Self,
                     parts: &mut Vec<Node>,
                     content_start: usize|
         -> Result<(), Abort> {
            if parser.byte_offset() > content_start {
                parts.push(parser.node("word", content_start, parser.byte_offset(), Vec::new())?);
            }
            Ok(())
        };
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('}') {
                break;
            }
            if current == Some('{') {
                self.zsh_brace_diff = true;
            }
            if slash_terminated && current == Some('/') {
                break;
            }
            if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                self.advance();
                self.advance();
                continue;
            }
            let next = self.peek(1);
            if current == Some('$') {
                if matches!(next, Some('{' | '(' | '[')) {
                    flush(self, &mut parts, content_start)?;
                    if let Some(expansion) = self.expansion()? {
                        parts.push(expansion);
                    }
                    content_start = self.byte_offset();
                    continue;
                }
                if next == Some('\'') {
                    flush(self, &mut parts, content_start)?;
                    let begin = self.byte_offset();
                    self.advance();
                    self.advance();
                    while !self.at_end() && self.peek(0) != Some('\'') {
                        if self.peek(0) == Some('\\') {
                            self.advance();
                        }
                        self.advance();
                    }
                    if self.peek(0) == Some('\'') {
                        self.advance();
                    }
                    parts.push(self.node(
                        "ansi_c_string",
                        begin,
                        self.byte_offset(),
                        Vec::new(),
                    )?);
                    content_start = self.byte_offset();
                    continue;
                }
                if next.is_some_and(|c| Lexer::is_letter(Some(c as u16)))
                    || next.is_some_and(|c| c.is_ascii_digit())
                    || next
                        .is_some_and(|c| matches!(c, '?' | '$' | '@' | '*' | '#' | '-' | '!' | '_'))
                {
                    flush(self, &mut parts, content_start)?;
                    if let Some(expansion) = self.expansion()? {
                        parts.push(expansion);
                    }
                    content_start = self.byte_offset();
                    continue;
                }
            }
            if current == Some('"') {
                flush(self, &mut parts, content_start)?;
                parts.push(self.double_string()?);
                content_start = self.byte_offset();
                continue;
            }
            if current == Some('\'') {
                flush(self, &mut parts, content_start)?;
                let begin = self.byte_offset();
                self.advance();
                while !self.at_end() && self.peek(0) != Some('\'') {
                    self.advance();
                }
                if self.peek(0) == Some('\'') {
                    self.advance();
                }
                parts.push(self.node("raw_string", begin, self.byte_offset(), Vec::new())?);
                content_start = self.byte_offset();
                continue;
            }
            if matches!(current, Some('<' | '>')) && next == Some('(') {
                self.zsh_brace_diff = true;
                flush(self, &mut parts, content_start)?;
                if let Some(node) = self.process_substitution()? {
                    parts.push(node);
                }
                content_start = self.byte_offset();
                continue;
            }
            if current == Some('`') {
                flush(self, &mut parts, content_start)?;
                parts.push(self.backtick()?);
                content_start = self.byte_offset();
                continue;
            }
            self.advance();
        }
        flush(self, &mut parts, content_start)?;
        if parts.len() > 1
            && parts[0].kind == "word"
            && parts[0].text.bytes().all(|byte| byte == b' ' || byte == b'\t')
        {
            parts.remove(0);
        }
        if parts.is_empty() {
            return Ok(None);
        }
        if parts.len() == 1 {
            return Ok(parts.pop());
        }
        let Some(first) = parts.first() else {
            return Ok(None);
        };
        let Some(last) = parts.last() else {
            return Ok(None);
        };
        let (start, end) = (first.start, last.end);
        self.node("concatenation", start, end, parts).map(Some)
    }

    /// `Xe`: the parts of a `${x#pattern}` / `${x%pattern}` pattern.
    fn pattern_parts(&mut self) -> Result<Vec<Node>, Abort> {
        let mut parts = Vec::new();
        let mut content_start = self.byte_offset();
        let flush =
            |parser: &mut Self, parts: &mut Vec<Node>, content_start: usize| -> Result<(), Abort> {
                if parser.byte_offset() > content_start {
                    parts.push(parser.node(
                        "regex",
                        content_start,
                        parser.byte_offset(),
                        Vec::new(),
                    )?);
                }
                Ok(())
            };
        while !self.at_end() {
            let current = self.peek(0);
            if current == Some('}') {
                break;
            }
            if current == Some('{') {
                self.zsh_brace_diff = true;
            }
            if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                self.advance();
                self.advance();
                continue;
            }
            if current == Some('"') {
                flush(self, &mut parts, content_start)?;
                parts.push(self.double_string()?);
                content_start = self.byte_offset();
                continue;
            }
            if current == Some('\'') {
                flush(self, &mut parts, content_start)?;
                let begin = self.byte_offset();
                self.advance();
                while !self.at_end() && self.peek(0) != Some('\'') {
                    self.advance();
                }
                if self.peek(0) == Some('\'') {
                    self.advance();
                }
                parts.push(self.node("raw_string", begin, self.byte_offset(), Vec::new())?);
                content_start = self.byte_offset();
                continue;
            }
            if current == Some('`') {
                self.zsh_brace_diff = true;
                self.advance();
                while !self.at_end() && self.peek(0) != Some('`') {
                    if self.peek(0) == Some('\\') {
                        self.advance();
                    }
                    self.advance();
                }
                if self.peek(0) == Some('`') {
                    self.advance();
                }
                continue;
            }
            if current == Some('$') {
                let next = self.peek(1);
                if next == Some('$') {
                    self.advance();
                    self.advance();
                    continue;
                }
                if next == Some('\'') {
                    flush(self, &mut parts, content_start)?;
                    let begin = self.byte_offset();
                    self.advance();
                    self.advance();
                    while !self.at_end() && self.peek(0) != Some('\'') {
                        if self.peek(0) == Some('\\') {
                            self.advance();
                        }
                        self.advance();
                    }
                    if self.peek(0) == Some('\'') {
                        self.advance();
                    }
                    parts.push(self.node(
                        "ansi_c_string",
                        begin,
                        self.byte_offset(),
                        Vec::new(),
                    )?);
                    content_start = self.byte_offset();
                    continue;
                }
                if next == Some('{') || next == Some('(') {
                    self.zsh_brace_diff = next == Some('(');
                    let mut depth = 1i32;
                    self.advance();
                    self.advance();
                    while !self.at_end() && depth > 0 {
                        let character = self.peek(0);
                        if (character == Some('\\') && self.lexer.i + 1 < self.lexer.len)
                            || (character == Some('$') && self.peek(1) == Some('$'))
                        {
                            self.advance();
                        } else if character == Some('$') && self.peek(1) == Some('\'') {
                            self.advance();
                            self.advance();
                            while !self.at_end() && self.peek(0) != Some('\'') {
                                if self.peek(0) == Some('\\') {
                                    self.advance();
                                }
                                self.advance();
                            }
                        } else if let Some(quote @ ('"' | '\'')) = character {
                            self.advance();
                            while !self.at_end() && self.peek(0) != Some(quote) {
                                if quote == '"' && self.peek(0) == Some('\\') {
                                    self.advance();
                                }
                                self.advance();
                            }
                        } else if character == Some('`') {
                            self.zsh_brace_diff = true;
                            self.advance();
                            while !self.at_end() && self.peek(0) != Some('`') {
                                if self.peek(0) == Some('\\') {
                                    self.advance();
                                }
                                self.advance();
                            }
                        } else if character == Some('$') && self.peek(1) == Some('{') {
                            depth += 1;
                            self.advance();
                        } else if character == Some('$') && self.peek(1) == Some('(') {
                            self.zsh_brace_diff = true;
                            depth += 1;
                            self.advance();
                        } else if character == Some('{') {
                            self.zsh_brace_diff = true;
                        } else if character == Some('}') {
                            depth -= 1;
                        } else if character == Some('(') && next == Some('(') {
                            depth += 1;
                        } else if character == Some(')') && next == Some('(') {
                            depth -= 1;
                        }
                        self.advance();
                    }
                    continue;
                }
            }
            self.advance();
        }
        flush(self, &mut parts, content_start)?;
        Ok(parts)
    }

    /// `te`: a backtick substitution.
    fn backtick(&mut self) -> Result<Node, Abort> {
        let start = self.byte_offset();
        self.advance();
        let open = self.node("`", start, self.byte_offset(), Vec::new())?;
        let mut body_at = self.lexer.i;
        {
            let mut escaped = false;
            while body_at < self.lexer.len {
                let character = self.units_at(body_at);
                if character == Some('\\') {
                    let next = self.units_at(body_at + 1);
                    if matches!(next, Some('`' | '$' | '\\')) {
                        escaped = true;
                    }
                    body_at += 2;
                    continue;
                }
                if character == Some('`') {
                    break;
                }
                body_at += 1;
            }
            if escaped {
                let error_start = self.byte_offset();
                while self.lexer.i < body_at {
                    self.advance();
                }
                let error = self.node(
                    "backtick_escape_unsupported",
                    error_start,
                    self.byte_offset(),
                    Vec::new(),
                )?;
                let close = if self.peek(0) == Some('`') {
                    let start = self.byte_offset();
                    self.advance();
                    self.node("`", start, self.byte_offset(), Vec::new())?
                } else {
                    self.node("`", self.byte_offset(), self.byte_offset(), Vec::new())?
                };
                return self.node(
                    "command_substitution",
                    start,
                    close.end,
                    vec![open, error, close],
                );
            }
        }
        self.in_backtick += 1;
        let saved_dquote = self.in_dquote;
        self.in_dquote = 0;
        let position = self.position();
        let saved_heredocs = std::mem::take(&mut self.lexer.heredocs);
        let mut children = Vec::new();
        loop {
            self.skip();
            if self.peek(0) == Some('`') || self.peek(0).is_none() {
                break;
            }
            let token_position = self.position();
            let token = self.next_token(Mode::Cmd);
            if token.kind == "EOF" || token.kind == "BACKTICK" {
                self.restore(token_position);
                break;
            }
            if token.kind == "NEWLINE" {
                continue;
            }
            self.restore(token_position);
            let Some(node) = self.and_or_list()? else {
                break;
            };
            children.push(node);
            self.skip();
            if self.peek(0) == Some('`') {
                break;
            }
            let separator_position = self.position();
            let separator = self.next_token(Mode::Cmd);
            if separator.kind == "OP" && (separator.value == ";" || separator.value == "&") {
                children.push(self.token_node(&separator.value, &separator)?);
            } else if separator.kind != "NEWLINE" {
                self.restore(separator_position);
            }
        }
        self.lexer.heredocs = saved_heredocs;
        self.in_backtick -= 1;
        self.in_dquote = saved_dquote;
        if self.lexer.i != body_at {
            self.restore(position);
            while self.lexer.i < body_at {
                self.advance();
            }
            children.clear();
            let error =
                self.node("backtick_body_overrun", open.end, self.byte_offset(), Vec::new())?;
            children.push(error);
        }
        let close = if self.peek(0) == Some('`') {
            let start = self.byte_offset();
            self.advance();
            self.node("`", start, self.byte_offset(), Vec::new())?
        } else {
            self.node("`", self.byte_offset(), self.byte_offset(), Vec::new())?
        };
        if children.is_empty() {
            children.push(self.node(
                "backtick_body_empty",
                open.end,
                self.byte_offset(),
                Vec::new(),
            )?);
        }
        let mut all = vec![open];
        all.extend(children);
        all.push(close.clone());
        self.node("command_substitution", start, close.end, all)
    }

    /// `de`: whether the cursor starts a redirect target.
    fn redirect_target_start(&self) -> bool {
        let current = self.peek(0);
        if current.is_none() || current == Some('\n') {
            return false;
        }
        if matches!(current, Some('|' | '&' | ';' | '(' | ')')) {
            return false;
        }
        if matches!(current, Some('<' | '>')) {
            return self.peek(1) == Some('(');
        }
        if current.is_some_and(|character| character.is_ascii_digit()) {
            let mut index = self.lexer.i;
            while index < self.lexer.len
                && self.units_at(index).is_some_and(|character| character.is_ascii_digit())
            {
                index += 1;
            }
            let following = self.units_at(index);
            if matches!(following, Some('>' | '<')) {
                return false;
            }
        }
        if current == Some('}') {
            return false;
        }
        if self.stop_token == Some("]") && current == Some(']') {
            return false;
        }
        true
    }

    /// `U`: a redirect, including heredocs.
    fn redirect(&mut self, allow_many: bool) -> Result<Option<Node>, Abort> {
        let position = self.position();
        self.skip();
        let mut descriptor: Option<Node> = None;
        if self.peek(0).is_some_and(|character| character.is_ascii_digit()) {
            let start = self.byte_offset();
            let mut index = self.lexer.i;
            while index < self.lexer.len
                && self.units_at(index).is_some_and(|character| character.is_ascii_digit())
            {
                index += 1;
            }
            let following = self.units_at(index);
            if matches!(following, Some('>' | '<')) {
                while self.lexer.i < index {
                    self.advance();
                }
                descriptor =
                    Some(self.node("file_descriptor", start, self.byte_offset(), Vec::new())?);
            }
        }
        if descriptor.is_none() && self.peek(0) == Some('{') {
            let mut index = self.lexer.i + 1;
            if index < self.lexer.len
                && self
                    .units_at(index)
                    .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
            {
                while index < self.lexer.len
                    && self.units_at(index).is_some_and(|character| {
                        character.is_ascii_alphanumeric() || character == '_'
                    })
                {
                    index += 1;
                }
                if self.units_at(index) == Some('[') {
                    let mut depth = 0i32;
                    let mut single = false;
                    let mut double = false;
                    while index < self.lexer.len {
                        let character = self.units_at(index);
                        if single {
                            if character == Some('\'') {
                                single = false;
                            }
                        } else if double {
                            if character == Some('\\') && index + 1 < self.lexer.len {
                                index += 1;
                            } else if character == Some('"') {
                                double = false;
                            }
                        } else if character == Some('\\') && index + 1 < self.lexer.len {
                            index += 1;
                        } else if character == Some('\'') {
                            single = true;
                        } else if character == Some('"') {
                            double = true;
                        } else if character == Some('[') {
                            depth += 1;
                        } else if character == Some(']') {
                            depth -= 1;
                            if depth == 0 {
                                index += 1;
                                break;
                            }
                        } else if character == Some('\\') && self.units_at(index + 1) == Some('\n')
                        {
                            index += 2;
                            continue;
                        } else if character == Some('\n') {
                            break;
                        }
                        index += 1;
                    }
                }
                if self.units_at(index) == Some('}') {
                    let following = self.units_at(index + 1);
                    if matches!(following, Some('>' | '<')) {
                        let start = self.byte_offset();
                        while self.lexer.i <= index {
                            self.advance();
                        }
                        descriptor = Some(self.node(
                            "variable_name",
                            start,
                            self.byte_offset(),
                            Vec::new(),
                        )?);
                    }
                }
            }
        }
        let token = self.next_token(Mode::Arg);
        if token.kind != "OP" {
            self.restore(position);
            return Ok(None);
        }
        let operator = token.value.clone();
        if operator == "<<<" {
            let keyword = self.token_node("<<<", &token)?;
            self.skip();
            let word = self.word(Mode::Arg)?;
            let end = word.as_ref().map_or(keyword.end, |node| node.end);
            let mut children = Vec::new();
            let start = descriptor.as_ref().map_or(keyword.start, |node| node.start);
            if let Some(descriptor) = descriptor {
                children.push(descriptor);
            }
            children.push(keyword);
            if let Some(word) = word {
                children.push(word);
            }
            return self.node("herestring_redirect", start, end, children).map(Some);
        }
        if operator == "<<" || operator == "<<-" {
            let keyword = self.token_node(&operator, &token)?;
            self.skip_spaces();
            let delimiter_start = self.byte_offset();
            let mut quoted = false;
            let mut delimiter = String::new();
            let quote = self.peek(0);
            if let Some(quote @ ('\'' | '"')) = quote {
                quoted = true;
                self.advance();
                while !self.at_end() && self.peek(0) != Some(quote) {
                    delimiter.push(self.peek(0).unwrap_or_default());
                    self.advance();
                }
                if self.peek(0) == Some(quote) {
                    self.advance();
                }
            } else if quote == Some('\\') {
                quoted = true;
                self.advance();
                if !self.at_end() && self.peek(0) != Some('\n') {
                    delimiter.push(self.peek(0).unwrap_or_default());
                    self.advance();
                }
                while Lexer::is_name(self.unit(0)) {
                    delimiter.push(self.peek(0).unwrap_or_default());
                    self.advance();
                }
            } else {
                while self.unit(0).is_some_and(|unit| Lexer::is_delimiter_char(Some(unit))) {
                    delimiter.push(self.peek(0).unwrap_or_default());
                    self.advance();
                }
            }
            let delimiter_end = self.byte_offset();
            if quote == Some('"') && delimiter.contains(['`', '$', '\\', '\n']) {
                self.aborted = true;
                return Err(Abort);
            }
            if !self.at_end() {
                let following = self.peek(0);
                if !matches!(
                    following,
                    Some(' ' | '\t' | '\n' | '<' | '>' | '|' | '&' | ';' | '(' | ')')
                ) {
                    self.aborted = true;
                    return Err(Abort);
                }
            }
            if delimiter.chars().any(|character| matches!(character as u32, 0xD800..=0xDFFF)) {
                self.aborted = true;
                return Err(Abort);
            }
            let start_node =
                self.node("heredoc_start", delimiter_start, delimiter_end, Vec::new())?;
            self.lexer.heredocs.push(HeredocSpec {
                delimiter: delimiter.chars().map(|character| character as u16).collect(),
                strip_tabs: operator == "<<-",
                quoted,
                body_start: 0,
                body_end: 0,
                end_start: 0,
                end_end: 0,
            });
            let mut children = Vec::new();
            if let Some(descriptor) = descriptor {
                children.push(descriptor);
            }
            children.push(keyword.clone());
            children.push(start_node);
            let start = children[0].start;
            loop {
                self.skip();
                let current = self.peek(0);
                if current == Some('\n') || current.is_none() || self.at_end() {
                    break;
                }
                if matches!(current, Some('>' | '<'))
                    || current.is_some_and(|character| character.is_ascii_digit())
                {
                    let saved = self.position();
                    if let Some(redirect) = self.redirect(false)?
                        && redirect.kind == "file_redirect"
                    {
                        children.push(redirect);
                        continue;
                    }
                    self.restore(saved);
                }
                if current == Some('|') && self.peek(1) != Some('|') {
                    let pipeline_start = self.byte_offset();
                    self.advance();
                    self.skip();
                    let mut pipeline_children = Vec::new();
                    while let Some(command) = self.command()? {
                        pipeline_children.push(command);
                        self.skip();
                        if self.peek(0) == Some('|') && self.peek(1) != Some('|') {
                            let start = self.byte_offset();
                            self.advance();
                            pipeline_children.push(self.node(
                                "|",
                                start,
                                self.byte_offset(),
                                Vec::new(),
                            )?);
                            self.skip();
                            continue;
                        }
                        break;
                    }
                    if let Some(last) = pipeline_children.last().cloned() {
                        children.push(self.node(
                            "pipeline",
                            pipeline_children[0].start,
                            last.end,
                            pipeline_children,
                        )?);
                    } else {
                        children.push(self.node(
                            "ERROR",
                            pipeline_start,
                            self.byte_offset(),
                            Vec::new(),
                        )?);
                    }
                    continue;
                }
                let and_or = (current == Some('&') && self.peek(1) == Some('&'))
                    || (current == Some('|') && self.peek(1) == Some('|'));
                if and_or {
                    let start = self.byte_offset();
                    self.advance();
                    self.advance();
                    self.skip();
                    match self.command()? {
                        Some(command) => children.push(command),
                        None => children.push(self.node(
                            "ERROR",
                            start,
                            self.byte_offset(),
                            Vec::new(),
                        )?),
                    }
                    continue;
                }
                if matches!(current, Some('&' | ';' | '(' | ')')) {
                    let start = self.byte_offset();
                    while !self.at_end() && self.peek(0) != Some('\n') {
                        self.advance();
                    }
                    children.push(self.node("ERROR", start, self.byte_offset(), Vec::new())?);
                    break;
                }
                if let Some(word) = self.word(Mode::Arg)? {
                    children.push(word);
                    continue;
                }
                let start = self.byte_offset();
                while !self.at_end() && self.peek(0) != Some('\n') {
                    self.advance();
                }
                if self.byte_offset() > start {
                    children.push(self.node("ERROR", start, self.byte_offset(), Vec::new())?);
                }
                break;
            }
            return self.node("heredoc_redirect", start, self.byte_offset(), children).map(Some);
        }
        if operator == "<&-" || operator == ">&-" {
            let keyword = self.token_node(&operator, &token)?;
            let mut children = Vec::new();
            if let Some(descriptor) = descriptor {
                children.push(descriptor);
            }
            children.push(keyword.clone());
            self.skip();
            let position = self.position();
            let word = if self.redirect_target_start() { self.word(Mode::Arg)? } else { None };
            match word {
                Some(word) => children.push(word),
                None => self.restore(position),
            }
            let start = children[0].start;
            let end = children.last().map_or(keyword.end, |node| node.end);
            return self.node("file_redirect", start, end, children).map(Some);
        }
        if matches!(operator.as_str(), ">" | ">>" | ">&" | ">|" | "&>" | "&>>" | "<" | "<&") {
            let keyword = self.token_node(&operator, &token)?;
            let mut children = Vec::new();
            if let Some(descriptor) = descriptor {
                children.push(descriptor);
            }
            children.push(keyword.clone());
            let mut end = keyword.end;
            let mut count = 0usize;
            loop {
                self.skip();
                if !self.redirect_target_start() {
                    break;
                }
                if !allow_many && count >= 1 {
                    break;
                }
                let current = self.peek(0);
                let next = self.peek(1);
                let target = if matches!(current, Some('<' | '>')) && next == Some('(') {
                    self.process_substitution()?
                } else {
                    self.word(Mode::Arg)?
                };
                let Some(target) = target else {
                    break;
                };
                end = target.end;
                children.push(target);
                count += 1;
            }
            let start = children[0].start;
            return self.node("file_redirect", start, end, children).map(Some);
        }
        self.restore(position);
        Ok(None)
    }

    /// `ne`: a process substitution.
    fn process_substitution(&mut self) -> Result<Option<Node>, Abort> {
        let Some(operator @ ('<' | '>')) = self.peek(0) else {
            return Ok(None);
        };
        if self.peek(1) != Some('(') {
            return Ok(None);
        }
        let start = self.byte_offset();
        self.advance();
        self.advance();
        let open = self.node(&format!("{operator}("), start, self.byte_offset(), Vec::new())?;
        let inner = self.statement_list(Some(")"))?;
        self.skip();
        let close = if self.peek(0) == Some(')') {
            let start = self.byte_offset();
            self.advance();
            self.node(")", start, self.byte_offset(), Vec::new())?
        } else {
            self.node(")", self.byte_offset(), self.byte_offset(), Vec::new())?
        };
        let mut children = vec![open];
        children.extend(inner);
        children.push(close.clone());
        self.node("process_substitution", start, close.end, children).map(Some)
    }

    /// `Le`: fill the heredoc bodies after a newline.
    fn heredoc_bodies(&mut self) -> Result<(), Abort> {
        while self.lexer.i < self.lexer.len && self.peek(0) != Some('\n') {
            self.advance();
        }
        if self.lexer.i < self.lexer.len {
            self.advance();
        }
        let specs: Vec<HeredocSpec> = self.lexer.heredocs.clone();
        for (index, spec) in specs.iter().enumerate() {
            let delimiter_len = spec.delimiter.len();
            let starts_with_tab = spec.delimiter.first() == Some(&u16::from(b'\t'));
            if spec.strip_tabs && starts_with_tab {
                self.aborted = true;
                return Err(Abort);
            }
            self.lexer.heredocs[index].body_start = self.byte_offset();
            while !self.at_end() {
                let unit_start = self.lexer.i;
                let byte_start = self.byte_offset();
                let mut delimiter_at = unit_start;
                if spec.strip_tabs {
                    while self.units_at(delimiter_at) == Some('\t') {
                        delimiter_at += 1;
                    }
                }
                let matches = (0..delimiter_len).all(|offset| {
                    self.lexer.units.get(delimiter_at + offset).copied()
                        == spec.delimiter.get(offset).copied()
                });
                if matches {
                    let after = delimiter_at + delimiter_len;
                    let following = self.units_at(after);
                    if following.is_none() || matches!(following, Some('\n' | '\r')) {
                        self.lexer.heredocs[index].body_end = byte_start;
                        while self.lexer.i < delimiter_at {
                            self.advance();
                        }
                        self.lexer.heredocs[index].end_start = self.byte_offset();
                        for _ in 0..delimiter_len {
                            self.advance();
                        }
                        self.lexer.heredocs[index].end_end = self.byte_offset();
                        if self.lexer.i < self.lexer.len && self.peek(0) == Some('\n') {
                            self.advance();
                        }
                        return Self::finish_remaining_heredocs(index + 1);
                    }
                    let mut scan = after;
                    while scan < self.lexer.len {
                        let character = self.units_at(scan);
                        if character == Some('\n') {
                            break;
                        }
                        if matches!(character, Some(')' | '`' | '}')) {
                            self.aborted = true;
                            return Err(Abort);
                        }
                        scan += 1;
                    }
                }
                while self.lexer.i < self.lexer.len && self.peek(0) != Some('\n') {
                    self.advance();
                }
                if self.lexer.i < self.lexer.len {
                    self.advance();
                }
            }
            self.lexer.heredocs[index].body_end = self.byte_offset();
            self.lexer.heredocs[index].end_start = self.byte_offset();
            self.lexer.heredocs[index].end_end = self.byte_offset();
        }
        Ok(())
    }

    fn finish_remaining_heredocs(_from: usize) -> Result<(), Abort> {
        Ok(())
    }

    /// `Ke`: the expansion nodes inside a heredoc body.
    fn heredoc_content(&mut self, start: usize, end: usize) -> Result<Vec<Node>, Abort> {
        let position = self.position();
        self.seek_byte(start);
        let mut children = Vec::new();
        let mut content_start = self.byte_offset();
        let mut has_content = false;
        while self.byte_offset() < end {
            let current = self.peek(0);
            if current == Some('\\') {
                let next = self.peek(1);
                if matches!(next, Some('$' | '`' | '\\')) {
                    self.advance();
                    self.advance();
                    continue;
                }
                self.advance();
                continue;
            }
            if current == Some('$') || current == Some('`') {
                if current == Some('$') && self.peek(1) == Some('\'') {
                    self.advance();
                    continue;
                }
                let expansion_start = self.byte_offset();
                if let Some(expansion) = self.expansion()?
                    && matches!(
                        expansion.kind.as_str(),
                        "simple_expansion"
                            | "expansion"
                            | "command_substitution"
                            | "arithmetic_expansion"
                    )
                {
                    if has_content && expansion_start > content_start {
                        children.push(self.node(
                            "heredoc_content",
                            content_start,
                            expansion_start,
                            Vec::new(),
                        )?);
                    }
                    children.push(expansion);
                    content_start = self.byte_offset();
                    has_content = true;
                }
                continue;
            }
            self.advance();
        }
        if has_content {
            children.push(self.node("heredoc_content", content_start, end, Vec::new())?);
        }
        self.restore(position);
        Ok(children)
    }

    /// `Fe`: seek to a byte offset.
    fn seek_byte(&mut self, byte: usize) {
        self.lexer.byte_at(0);
        let Some(table) = self.lexer.byte_table.as_ref() else {
            return;
        };
        let mut low = 0usize;
        let mut high = self.lexer.len;
        while low < high {
            let middle = usize::midpoint(low, high);
            if (table[middle] as usize) < byte {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        self.lexer.i = low;
        self.lexer.b = byte;
    }

    /// `je`: a `{1..3}` brace expression.
    fn brace_expression(&mut self) -> Result<Option<Node>, Abort> {
        let position = self.position();
        if self.peek(0) != Some('{') {
            return Ok(None);
        }
        let start = self.byte_offset();
        self.advance();
        let first_start = self.byte_offset();
        while Lexer::is_digit(self.unit(0)) || Lexer::is_letter(self.unit(0)) {
            self.advance();
        }
        let first_end = self.byte_offset();
        if first_end == first_start || self.peek(0) != Some('.') || self.peek(1) != Some('.') {
            self.restore(position);
            return Ok(None);
        }
        let dots_start = self.byte_offset();
        self.advance();
        self.advance();
        let dots_end = self.byte_offset();
        let second_start = self.byte_offset();
        while Lexer::is_digit(self.unit(0)) || Lexer::is_letter(self.unit(0)) {
            self.advance();
        }
        let second_end = self.byte_offset();
        if second_end == second_start || self.peek(0) != Some('}') {
            self.restore(position);
            return Ok(None);
        }
        let close_start = self.byte_offset();
        self.advance();
        let end = self.byte_offset();
        let first_text = self.text(first_start, first_end);
        let second_text = self.text(second_start, second_end);
        let numeric_first = first_text.bytes().all(|byte| byte.is_ascii_digit());
        let numeric_second = second_text.bytes().all(|byte| byte.is_ascii_digit());
        if numeric_first != numeric_second {
            self.restore(position);
            return Ok(None);
        }
        if !numeric_first && (first_text.chars().count() != 1 || second_text.chars().count() != 1) {
            self.restore(position);
            return Ok(None);
        }
        let first_kind = if numeric_first { "number" } else { "word" };
        let second_kind = if numeric_second { "number" } else { "word" };
        let open = self.node("{", start, first_start, Vec::new())?;
        let first = self.node(first_kind, first_start, first_end, Vec::new())?;
        let dots = self.node("..", dots_start, dots_end, Vec::new())?;
        let second = self.node(second_kind, second_start, second_end, Vec::new())?;
        let close = self.node("}", close_start, end, Vec::new())?;
        self.node("brace_expression", start, end, vec![open, first, dots, second, close]).map(Some)
    }

    /// `He`: `{a,b}` alternatives.
    fn brace_alternatives(&mut self) -> Result<Option<Vec<Node>>, Abort> {
        if self.peek(0) != Some('{') {
            return Ok(None);
        }
        let start = self.byte_offset();
        self.advance();
        let first_start = self.byte_offset();
        let mut children = vec![self.node("word", start, first_start, Vec::new())?];
        while !self.at_end() {
            let current = self.peek(0);
            if matches!(
                current,
                Some('}' | '\n' | ';' | '|' | '&' | ' ' | '\t' | '<' | '>' | '(' | ')')
            ) {
                break;
            }
            if matches!(current, Some('[' | ']')) {
                let start = self.byte_offset();
                self.advance();
                children.push(self.node("word", start, self.byte_offset(), Vec::new())?);
                continue;
            }
            let content_start = self.byte_offset();
            let unit_start = self.lexer.i;
            while !self.at_end() {
                let current = self.peek(0);
                if current == Some('\\') && self.lexer.i + 1 < self.lexer.len {
                    self.advance();
                    self.advance();
                    continue;
                }
                if matches!(
                    current,
                    Some(
                        '}' | '\n'
                            | ';'
                            | '|'
                            | '&'
                            | ' '
                            | '\t'
                            | '<'
                            | '>'
                            | '('
                            | ')'
                            | '['
                            | ']'
                    )
                ) {
                    break;
                }
                self.advance();
            }
            let content_end = self.byte_offset();
            if content_end > content_start {
                let text = String::from_utf16_lossy(&self.lexer.units[unit_start..self.lexer.i]);
                let kind = if is_number_text(&text) { "number" } else { "word" };
                children.push(self.node(kind, content_start, content_end, Vec::new())?);
            } else {
                break;
            }
        }
        if self.peek(0) == Some('}') {
            let close_start = self.byte_offset();
            self.advance();
            children.push(self.node("word", close_start, self.byte_offset(), Vec::new())?);
            return Ok(Some(children));
        }
        let position = self.position();
        self.restore(position);
        Ok(None)
    }
}

fn regex_hash_number(text: &str) -> bool {
    // /^-?(0x)?[0-9]+#$/
    let mut rest = text;
    if let Some(stripped) = rest.strip_prefix('-') {
        rest = stripped;
    }
    if let Some(stripped) = rest.strip_prefix("0x") {
        rest = stripped;
    }
    rest.strip_suffix('#').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn regex_glob_prefix(text: &str) -> bool {
    // /^[-+?*@!][a-zA-Z]/
    let mut chars = text.chars();
    matches!(chars.next(), Some('-' | '+' | '?' | '*' | '@' | '!'))
        && chars.next().is_some_and(|character| character.is_ascii_alphabetic())
}

fn regex_extglob(text: &str) -> bool {
    // /[*?+@!]\(/
    let chars: Vec<char> = text.chars().collect();
    chars.windows(2).any(|pair| matches!(pair[0], '*' | '?' | '+' | '@' | '!') && pair[1] == '(')
}

fn byte_len(units: &[u16]) -> usize {
    units
        .iter()
        .map(|unit| {
            let unit = u32::from(*unit);
            if unit < 128 {
                1
            } else if unit < 2048 {
                2
            } else if (0xD800..=0xDBFF).contains(&unit) {
                4
            } else {
                3
            }
        })
        .sum()
}

fn is_shell_keyword(value: &str) -> bool {
    matches!(
        value,
        "if" | "then"
            | "elif"
            | "else"
            | "fi"
            | "while"
            | "until"
            | "for"
            | "in"
            | "do"
            | "done"
            | "case"
            | "esac"
            | "function"
            | "select"
    )
}

fn is_variable_name(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct NodeJson {
        #[serde(rename = "type")]
        kind: String,
        text: String,
        #[serde(rename = "startIndex")]
        start: usize,
        #[serde(rename = "endIndex")]
        end: usize,
        #[serde(default)]
        children: Vec<NodeJson>,
    }

    #[derive(serde::Deserialize)]
    struct AstCase {
        command: String,
        tree: Option<NodeJson>,
    }

    fn compare(want: &NodeJson, got: &Node) -> Option<String> {
        if want.kind != got.kind {
            return Some(format!("kind {:?} != {:?}", want.kind, got.kind));
        }
        if want.text != got.text {
            return Some(format!("text {:?} != {:?}", want.text, got.text));
        }
        if (want.start, want.end) != (got.start, got.end) {
            return Some(format!(
                "span ({}, {}) != ({}, {})",
                want.start, want.end, got.start, got.end
            ));
        }
        if want.children.len() != got.children.len() {
            return Some(format!(
                "child count {} != {} ({} in {:?})",
                want.children.len(),
                got.children.len(),
                got.kind,
                want.children.iter().map(|child| child.kind.as_str()).collect::<Vec<_>>()
            ));
        }
        for (index, (want, got)) in want.children.iter().zip(got.children.iter()).enumerate() {
            if let Some(difference) = compare(want, got) {
                return Some(format!("child {index}: {difference}"));
            }
        }
        None
    }

    #[derive(serde::Deserialize)]
    struct WordCase {
        word: String,
        tree: Option<NodeJson>,
        error: Option<String>,
        #[serde(rename = "zshBraceDiff")]
        zsh_brace_diff: bool,
    }

    #[test]
    fn the_word_parser_matches_the_extracted_parser() {
        let cases: Vec<WordCase> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/bash_parser/word_trees.json"
        ))
        .expect("fixture");
        assert_eq!(cases.len(), 30, "the committed word fixture size");
        let mut failures = Vec::new();
        for case in cases {
            let got = Parser::parse_word(&case.word);
            if let Some(error) = &case.error {
                // A row the reference threw on is still compared: the port
                // must fail to parse it too rather than quietly accepting it.
                if got.is_some() {
                    failures.push(format!(
                        "{:?}: the reference failed ({error}) but the port parsed it",
                        case.word
                    ));
                }
                continue;
            }
            match (&case.tree, &got) {
                (None, None) => {}
                (Some(want), Some(got)) => {
                    if let Some(difference) = compare(want, got) {
                        failures.push(format!("{:?}: {difference}", case.word));
                    }
                }
                (Some(_), None) => failures.push(format!("{:?}: parsed nothing", case.word)),
                (None, Some(node)) => {
                    failures.push(format!("{:?}: parsed a {:?}", case.word, node.kind));
                }
            }
            let _ = case.zsh_brace_diff;
        }
        assert!(
            failures.is_empty(),
            "{} of the word corpus diverged:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn the_parser_matches_the_extracted_parser() {
        let cases: Vec<AstCase> =
            serde_json::from_str(include_str!("../../../tests/fixtures/bash_parser/ast.json"))
                .expect("fixture");
        assert_eq!(cases.len(), 60, "the committed ast fixture size");
        let mut failures = Vec::new();
        for case in cases {
            let got = Parser::parse(&case.command);
            match (&case.tree, &got) {
                (None, None) => {}
                (Some(want), Some(got)) => {
                    if let Some(difference) = compare(want, got) {
                        failures.push(format!("{:?}: {difference}", case.command));
                    }
                }
                (Some(_), None) => failures.push(format!("{:?}: parsed nothing", case.command)),
                (None, Some(node)) => {
                    failures.push(format!("{:?}: parsed a {:?}", case.command, node.kind));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} of the corpus diverged:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[derive(serde::Deserialize)]
    struct TokenJson {
        #[serde(rename = "type")]
        kind: String,
        value: String,
        start: usize,
        end: usize,
    }

    #[derive(serde::Deserialize)]
    struct Case {
        command: String,
        tokens: Vec<TokenJson>,
        #[serde(rename = "zshCondParenDiff")]
        zsh_cond_paren_diff: bool,
    }

    #[test]
    fn the_tokenizer_matches_the_extracted_parser() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../../tests/fixtures/bash_parser/tokens.json"))
                .expect("fixture");
        assert_eq!(cases.len(), 60, "the committed token fixture size");
        for case in cases {
            let mut lexer = Lexer::new(&case.command);
            let mut tokens = Vec::new();
            for _ in 0..1000 {
                let token = lexer.token(Mode::Cmd);
                let done = token.kind == "EOF";
                tokens.push(token);
                if done {
                    break;
                }
            }
            assert_eq!(tokens.len(), case.tokens.len(), "token count for {:?}", case.command);
            for (got, want) in tokens.iter().zip(case.tokens.iter()) {
                assert_eq!(
                    (got.kind, got.value.as_str(), got.start, got.end),
                    (want.kind.as_str(), want.value.as_str(), want.start, want.end),
                    "token for {:?}",
                    case.command
                );
            }
            assert_eq!(
                lexer.zsh_cond_paren_diff, case.zsh_cond_paren_diff,
                "zsh flag for {:?}",
                case.command
            );
        }
    }

    #[test]
    fn a_panic_in_the_parser_thread_becomes_the_fallback() {
        let worker = ParserWorker::new(spawn_parser_worker);
        let caller = std::thread::current().id();
        let before = worker
            .run(caller, || std::thread::current().id())
            .expect("the parser worker runs the first job");
        assert_ne!(before, caller, "the job runs on the parser worker, not the caller");
        assert_eq!(
            worker.run(7, || panic!("parser probe panic")),
            Ok(7),
            "a worker panic yields the caller's fallback instead of escaping"
        );
        let after = worker
            .run(caller, || std::thread::current().id())
            .expect("the parser worker runs the job after the panic");
        assert_eq!(before, after, "the caught panic keeps the same worker thread");
        assert_eq!(
            Parser::try_parse_with(&worker, "echo hi")
                .expect("the parser worker still runs")
                .map(|node| node.kind.clone()),
            Some("program".to_owned()),
            "the parser worker keeps serving after a caught panic"
        );
    }

    #[test]
    fn the_parser_worker_is_reused_across_jobs() {
        let worker = ParserWorker::new(spawn_parser_worker);
        let caller = std::thread::current().id();
        let first = worker
            .run(caller, || std::thread::current().id())
            .expect("the parser worker runs the first job");
        let second = worker
            .run(caller, || std::thread::current().id())
            .expect("the parser worker runs the second job");
        assert_ne!(first, caller, "the job runs on the parser worker, not the caller");
        assert_eq!(first, second, "both jobs reuse the same persistent worker");
    }

    #[test]
    fn parse_with_treats_an_unavailable_worker_as_a_parse_abort() {
        let dead = ParserWorker::new(|| None);
        assert_eq!(parse_with(&dead, "echo hi"), None);
    }

    #[test]
    fn an_unavailable_parser_worker_is_an_error() {
        // No worker can be spawned.
        let no_worker = ParserWorker::new(|| None);
        assert_eq!(Parser::try_parse_with(&no_worker, "echo hi"), Err(ParserUnavailable));
        assert_eq!(with_parser_stack_on(&no_worker, 7, || 7), Err(ParserUnavailable));
        // A cached sender whose worker thread is gone, and no fresh worker.
        let dead = ParserWorker::new(|| None);
        {
            let (sender, receiver) = std::sync::mpsc::channel::<ParserJob>();
            drop(receiver);
            *dead.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        }
        assert_eq!(with_parser_stack_on(&dead, 7, || 7), Err(ParserUnavailable));
        // With a real spawner a dead cached sender is respawned once and
        // the job runs on the fresh worker.
        let worker = ParserWorker::new(spawn_parser_worker);
        {
            let (sender, receiver) = std::sync::mpsc::channel::<ParserJob>();
            drop(receiver);
            *worker.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        }
        let (done_sender, done_receiver) = std::sync::mpsc::channel::<()>();
        with_parser_stack_on(&worker, (), move || {
            let _ = done_sender.send(());
        })
        .expect("a dead cached worker is respawned once");
        assert_eq!(done_receiver.recv(), Ok(()), "the respawned worker runs the job");
    }

    #[test]
    fn a_second_send_failure_is_an_error() {
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawns_in = std::sync::Arc::clone(&spawns);
        let worker = ParserWorker::new(move || {
            spawns_in.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (sender, receiver) = std::sync::mpsc::channel::<ParserJob>();
            drop(receiver);
            Some(sender)
        });
        assert_eq!(with_parser_stack_on(&worker, 7, || 7), Err(ParserUnavailable));
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the dead sender is respawned once before giving up"
        );
    }

    #[test]
    fn a_panicking_spawner_poisoning_the_slot_recovers_on_the_next_call() {
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let worker = ParserWorker::new(move || {
            assert!(
                attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 0,
                "the spawner probe panics while holding the slot lock"
            );
            spawn_parser_worker()
        });
        let panicked =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run(7, || 7)));
        assert!(panicked.is_err(), "the spawner panic escapes the dispatch");
        assert!(worker.slot.is_poisoned(), "the spawner panic poisons the slot lock");
        let caller = std::thread::current().id();
        let worker_thread = worker
            .run(caller, || std::thread::current().id())
            .expect("the poisoned slot recovers and spawns a worker");
        assert_ne!(worker_thread, caller, "the recovered worker runs the job");
        assert_eq!(
            Parser::try_parse_with(&worker, "echo hi")
                .expect("the recovered worker parses")
                .map(|node| node.kind.clone()),
            Some("program".to_owned())
        );
    }

    #[test]
    fn an_in_flight_worker_death_is_an_error_and_the_next_call_recovers() {
        let spawns = std::sync::atomic::AtomicUsize::new(0);
        let one_shot_handle: std::sync::Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let handle_slot = std::sync::Arc::clone(&one_shot_handle);
        let worker = ParserWorker::new(move || {
            if spawns.fetch_add(1, std::sync::atomic::Ordering::SeqCst) != 0 {
                return spawn_parser_worker();
            }
            let (sender, receiver) = std::sync::mpsc::channel::<ParserJob>();
            let handle = std::thread::spawn(move || {
                let job = receiver.recv();
                drop(job);
            });
            *handle_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
            Some(sender)
        });
        assert_eq!(
            with_parser_stack_on(&worker, None::<Node>, || Parser::parse_inner("echo hi")),
            Err(ParserUnavailable),
            "a worker that dies in flight fails the job"
        );
        if let Some(handle) =
            one_shot_handle.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
        {
            handle.join().expect("the one-shot worker thread exits");
        }
        let tree = Parser::try_parse_with(&worker, "echo hi")
            .expect("the respawned healthy worker runs")
            .expect("the command parses");
        assert_eq!(tree.text, "echo hi");
    }

    #[test]
    fn concurrent_callers_share_a_parser_worker_without_cross_talk() {
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawns_in = std::sync::Arc::clone(&spawns);
        let worker = ParserWorker::new(move || {
            let sender = spawn_parser_worker();
            if sender.is_some() {
                spawns_in.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            sender
        });
        let results: Vec<(usize, String, std::thread::ThreadId)> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|index| {
                    let command = format!("echo {index}");
                    let worker = &worker;
                    scope.spawn(move || {
                        let caller = std::thread::current().id();
                        let worker_thread = worker
                            .run(caller, || std::thread::current().id())
                            .expect("the worker runs");
                        assert_ne!(
                            worker_thread, caller,
                            "caller {index} parses off its own thread"
                        );
                        let tree = Parser::try_parse_with(worker, &command)
                            .expect("the worker runs")
                            .expect("the command parses");
                        (index, tree.text.clone(), worker_thread)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("the caller thread finishes"))
                .collect()
        });
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the callers share one worker thread"
        );
        let shared = results.first().expect("every caller reports a worker thread").2;
        for (index, text, worker_thread) in results {
            assert_eq!(text, format!("echo {index}"), "caller {index} gets its own parse");
            assert_eq!(worker_thread, shared, "caller {index} ran on the shared worker");
        }
    }

    #[test]
    fn concurrent_callers_respawn_one_dead_worker_between_them() {
        let spawns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let spawns_in = std::sync::Arc::clone(&spawns);
        let worker = ParserWorker::new(move || {
            let sender = spawn_parser_worker();
            if sender.is_some() {
                spawns_in.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            sender
        });
        {
            let (sender, receiver) = std::sync::mpsc::channel::<ParserJob>();
            drop(receiver);
            *worker.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        }
        let results: Vec<(usize, String, std::thread::ThreadId)> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|index| {
                    let command = format!("printf {index}");
                    let worker = &worker;
                    scope.spawn(move || {
                        let caller = std::thread::current().id();
                        let worker_thread = worker
                            .run(caller, || std::thread::current().id())
                            .expect("the respawned worker runs");
                        assert_ne!(
                            worker_thread, caller,
                            "caller {index} parses off its own thread"
                        );
                        let tree = Parser::try_parse_with(worker, &command)
                            .expect("the respawned worker runs")
                            .expect("the command parses");
                        (index, tree.text.clone(), worker_thread)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("the caller thread finishes"))
                .collect()
        });
        assert_eq!(
            spawns.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the dead worker is respawned once across all callers"
        );
        let shared = results.first().expect("every caller reports a worker thread").2;
        for (index, text, worker_thread) in results {
            assert_eq!(text, format!("printf {index}"), "caller {index} gets its own parse");
            assert_eq!(worker_thread, shared, "caller {index} ran on the shared worker");
        }
    }

    /// Deep nesting still parses and classifies: both run on a parser worker's
    /// large stack, so a call from a 2 MiB caller stack completes where a
    /// recursive parse on that stack would overflow.
    #[test]
    fn deep_nesting_parses_and_classifies_on_the_parser_worker() {
        let worker = ParserWorker::new(spawn_parser_worker);
        let command = format!("{}echo hi{}", "(".repeat(4_000), ")".repeat(4_000));
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("deep-parse-small-stack".to_owned())
                .stack_size(2 * 1024 * 1024)
                .spawn_scoped(scope, || {
                    let caller = std::thread::current().id();
                    let worker_thread = worker
                        .run(caller, || std::thread::current().id())
                        .expect("the parser worker runs");
                    assert_ne!(
                        worker_thread, caller,
                        "the parse runs on the parser worker, not the 2 MiB caller"
                    );
                    let tree = Parser::try_parse_with(&worker, &command)
                        .expect("the parser worker runs")
                        .expect("the deep command parses");
                    let (classification, classified) =
                        super::super::ast::try_classify_with(&worker, &command)
                            .expect("the parser worker runs");
                    assert!(classified.is_some(), "the deep command classifies");
                    drop(classification);
                    drop(tree);
                    drop(classified);
                })
                .expect("the small-stack thread spawns")
                .join()
                .expect("the deep parse, classify and drops finish inside 2 MiB");
        });
    }

    fn nested_chain(depth: usize) -> Node {
        let mut node = Node {
            kind: "word".to_owned(),
            text: "x".to_owned(),
            start: 0,
            end: 1,
            children: Vec::new(),
        };
        for _ in 0..depth {
            node = Node {
                kind: "subshell".to_owned(),
                text: "x".to_owned(),
                start: 0,
                end: 1,
                children: vec![node],
            };
        }
        node
    }

    /// `Node`'s `Clone`, `PartialEq`, `Debug` and `Drop` are iterative, so a
    /// deeply nested tree that overflows the derived recursive impls on a
    /// 2 MiB stack completes there.
    #[test]
    fn deep_tree_clone_eq_debug_and_drop_run_on_a_small_stack() {
        let deep = nested_chain(13_500);
        let clone = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("deep-tree-small-stack".to_owned())
                .stack_size(2 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let clone = deep.clone();
                    assert!(deep == clone, "a deep clone compares equal to its source");
                    let mut different = clone.clone();
                    different.end += 1;
                    assert!(deep != different, "a changed field fails equality");
                    let mut leaf_different = deep.clone();
                    {
                        let mut cursor = &mut leaf_different;
                        while let Some(child) = cursor.children.first_mut() {
                            cursor = child;
                        }
                        cursor.end += 1;
                    }
                    assert!(deep != leaf_different, "a changed deepest leaf fails equality");
                    let debug = format!("{deep:?}");
                    assert!(
                        debug.starts_with("Node { kind: \"subshell\""),
                        "the deep tree debugs: {}",
                        &debug[..debug.len().min(80)]
                    );
                    // Alternate Debug's indentation grows quadratically with
                    // depth (a 13,500-deep tree would format gigabytes), so the
                    // alternate branch runs on a shorter deep tree on the same
                    // 2 MiB stack.
                    let alternate = format!("{:#?}", nested_chain(300));
                    assert!(
                        alternate.starts_with("Node {\n    kind: \"subshell\""),
                        "the alternate debug shape: {}",
                        &alternate[..alternate.len().min(80)]
                    );
                    assert_eq!(
                        alternate.matches("kind: \"subshell\"").count(),
                        300,
                        "the alternate debug covers every subshell level"
                    );
                    assert!(
                        alternate.contains("kind: \"word\""),
                        "the alternate debug reaches the deepest leaf"
                    );
                    assert!(alternate.ends_with('}'), "the alternate debug closes the tree");
                    drop(leaf_different);
                    drop(different);
                    drop(deep);
                    clone
                })
                .expect("the small-stack thread spawns")
                .join()
                .expect("clone, eq, debug and drop finish inside 2 MiB")
        });
        assert_eq!(clone.kind, "subshell");
        assert_eq!(clone.children.len(), 1);
    }

    fn branching_node(label: &str, depth: usize) -> Node {
        if depth == 0 {
            return Node {
                kind: "word".to_owned(),
                text: label.to_owned(),
                start: 0,
                end: 1,
                children: Vec::new(),
            };
        }
        let children =
            (0..3).map(|index| branching_node(&format!("{label}.{index}"), depth - 1)).collect();
        Node { kind: "list".to_owned(), text: label.to_owned(), start: 0, end: 1, children }
    }

    /// A wide, branching tree keeps child order, compares equal after an
    /// iterative clone, formats in both Debug shapes and drops on a 2 MiB
    /// stack; a difference at one sibling still fails equality.
    #[test]
    fn wide_branching_tree_clone_eq_debug_and_drop_run_on_a_small_stack() {
        let root = Node {
            kind: "program".to_owned(),
            text: "root".to_owned(),
            start: 0,
            end: 1,
            children: (0..32).map(|index| branching_node(&format!("c{index}"), 2)).collect(),
        };
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("wide-tree-small-stack".to_owned())
                .stack_size(2 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    let clone = root.clone();
                    assert!(root == clone, "the branching clone compares equal");
                    let order: Vec<String> =
                        clone.children.iter().map(|child| child.text.clone()).collect();
                    let expected: Vec<String> =
                        (0..32).map(|index| format!("c{index}")).collect();
                    assert_eq!(order, expected, "the clone keeps child order");
                    let inline = format!("{root:?}");
                    assert!(
                        inline.starts_with(
                            "Node { kind: \"program\", text: \"root\", start: 0, end: 1, children: [Node { kind: \"list\", text: \"c0\""
                        ),
                        "the inline debug shape: {}",
                        &inline[..inline.len().min(120)]
                    );
                    assert!(
                        inline.contains("text: \"c31\""),
                        "the inline debug keeps the last sibling"
                    );
                    let alternate = format!("{root:#?}");
                    assert!(
                        alternate.starts_with(
                            "Node {\n    kind: \"program\",\n    text: \"root\","
                        ),
                        "the alternate debug shape: {}",
                        &alternate[..alternate.len().min(120)]
                    );
                    assert!(
                        alternate.contains("text: \"c31\""),
                        "the alternate debug keeps the last sibling"
                    );
                    let mut different = root.clone();
                    different.children[5].children[1].text.push('!');
                    assert!(root != different, "a difference at a sibling fails equality");
                    assert_eq!(
                        root.children[4], different.children[4],
                        "the other siblings are unchanged"
                    );
                    drop(different);
                    drop(clone);
                    drop(root);
                })
                .expect("the small-stack thread spawns")
                .join()
                .expect("clone, eq, debug and drop finish inside 2 MiB");
        });
    }

    #[test]
    fn node_debug_forwards_the_formatter_flags() {
        let node = Node {
            kind: "word".to_owned(),
            text: "a".to_owned(),
            start: 10,
            end: 255,
            children: Vec::new(),
        };
        let inline = format!("{node:x?}");
        assert!(inline.contains("start: a,"), "the hex flag reaches start: {inline}");
        assert!(inline.contains("end: ff,"), "the hex flag reaches end: {inline}");
        let alternate = format!("{node:#x?}");
        assert!(
            alternate.contains("start: 0xa,"),
            "the hex flag reaches alternate start: {alternate}"
        );
        assert!(
            alternate.contains("end: 0xff,"),
            "the hex flag reaches alternate end: {alternate}"
        );
    }

    #[test]
    fn node_debug_matches_the_derived_shape() {
        let node = Node {
            kind: "list".to_owned(),
            text: "a; b".to_owned(),
            start: 0,
            end: 4,
            children: vec![
                Node {
                    kind: "word".to_owned(),
                    text: "a".to_owned(),
                    start: 0,
                    end: 1,
                    children: Vec::new(),
                },
                Node {
                    kind: "word".to_owned(),
                    text: "b".to_owned(),
                    start: 3,
                    end: 4,
                    children: Vec::new(),
                },
            ],
        };
        assert_eq!(
            format!("{node:?}"),
            "Node { kind: \"list\", text: \"a; b\", start: 0, end: 4, children: [Node { kind: \"word\", text: \"a\", start: 0, end: 1, children: [] }, Node { kind: \"word\", text: \"b\", start: 3, end: 4, children: [] }] }"
        );
        assert_eq!(
            format!("{node:#?}"),
            "Node {\n    kind: \"list\",\n    text: \"a; b\",\n    start: 0,\n    end: 4,\n    children: [\n        Node {\n            kind: \"word\",\n            text: \"a\",\n            start: 0,\n            end: 1,\n            children: [],\n        },\n        Node {\n            kind: \"word\",\n            text: \"b\",\n            start: 3,\n            end: 4,\n            children: [],\n        },\n    ],\n}"
        );
    }

    fn shape(node: &Node) -> String {
        let children: Vec<String> = node.children.iter().map(shape).collect();
        format!("{} {:?} [{}]", node.kind, node.text, children.join(", "))
    }

    fn contains_command(node: &Node) -> bool {
        node.kind == "command" || node.children.iter().any(contains_command)
    }

    /// The leading-NEWLINE loop in `program()` used to restore the position
    /// before `skip()`, so a command opening with a newline re-read the same
    /// NEWLINE forever; these calls never returned before the fix.
    #[test]
    fn a_leading_newline_before_a_command_is_consumed() {
        let plain = Parser::parse("echo hi").expect("plain command parses");
        for source in ["\necho hi", "\n\n echo hi", " \necho hi"] {
            let tree = Parser::parse(source).expect("leading-newline command parses");
            assert_eq!(
                shape(&tree),
                shape(&plain),
                "{source:?} should parse to the command \"echo hi\""
            );
        }
    }

    #[test]
    fn a_blank_line_only_command_has_no_command() {
        for source in ["\n", "\n# comment"] {
            let tree = Parser::parse(source).expect("blank-line command parses");
            assert!(
                !contains_command(&tree),
                "{source:?} should parse with no command: {}",
                shape(&tree)
            );
        }
    }

    fn find_node<'a>(node: &'a Node, kind: &str, text: &str) -> Option<&'a Node> {
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            if current.kind == kind && current.text == text {
                return Some(current);
            }
            stack.extend(current.children.iter());
        }
        None
    }

    #[test]
    fn a_test_comparison_parses_hyphen_letter_operators() {
        for (command, operator) in [
            ("[[ x -eq 1 ]]", "-eq"),
            ("[ x -eq 1 ]", "-eq"),
            ("[[ x -lt 1 ]]", "-lt"),
            ("[[ a -nt b ]]", "-nt"),
        ] {
            let tree = Parser::parse(command).expect("the comparison parses");
            assert!(
                find_node(&tree, "test_operator", operator).is_some(),
                "{command} has no test_operator node {operator:?}: {}",
                shape(&tree)
            );
        }
        for (command, operator) in
            [("[[ x =~ y ]]", "=~"), ("[[ x == y ]]", "=="), ("[[ x != y ]]", "!=")]
        {
            let tree = Parser::parse(command).expect("the comparison parses");
            assert!(
                find_node(&tree, operator, operator).is_some(),
                "{command} lost its {operator:?} operator node: {}",
                shape(&tree)
            );
        }
    }

    fn classified_argv(command: &str) -> Vec<Vec<String>> {
        let (classification, tree) = crate::native::bash::ast::classify(command);
        assert!(tree.is_some(), "the parse tree for {command:?}");
        match classification {
            crate::native::bash::ast::Complexity::Simple { commands, .. } => {
                commands.into_iter().map(|command| command.argv).collect()
            }
            other @ crate::native::bash::ast::Complexity::TooComplex { .. } => {
                panic!("{command:?} was too complex: {other:?}")
            }
        }
    }

    #[test]
    fn hyphen_letter_test_operators_classify_as_simple_test_commands() {
        for (command, argv) in [
            ("[[ x -eq 1 ]]", vec!["[[", "x", "-eq", "1"]),
            ("[[ 1 -eq 1 ]]", vec!["[[", "1", "-eq", "1"]),
            ("[[ x -lt 1 ]]", vec!["[[", "x", "-lt", "1"]),
            ("[[ 1 -lt 2 ]]", vec!["[[", "1", "-lt", "2"]),
            ("[[ a -nt b ]]", vec!["[[", "a", "-nt", "b"]),
            ("[[ -t nope ]]", vec!["[[", "-t", "nope"]),
            ("[ -t 1 ]", vec!["[[", "-t", "1"]),
            ("[[ -t 1 ]]", vec!["[[", "-t", "1"]),
            ("[ x -eq 1 ]", vec!["[[", "x", "-eq", "1"]),
            ("[[ x =~ y ]]", vec!["[[", "x", "=~", "y"]),
            ("[[ x == y ]]", vec!["[[", "x", "==", "y"]),
            ("[[ x != y ]]", vec!["[[", "x", "!=", "y"]),
        ] {
            let got = classified_argv(command);
            let want = vec![argv.into_iter().map(str::to_owned).collect::<Vec<_>>()];
            assert_eq!(got, want, "{command}");
        }
    }
}
