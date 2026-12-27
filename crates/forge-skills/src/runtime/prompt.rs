//! Skill prompt composition: body extraction, argument placeholders, the
//! directory variables, and shell-block expansion or policy redaction.

use std::path::Path;

use super::frontmatter::{argument_names, body_after_frontmatter};

/// The sentence that replaces a skill prompt's shell block when policy
/// disables skill shell execution.
const SHELL_DISABLED: &str = "[shell command execution disabled by policy]";

/// Runs one skill shell block the way the Skill tool can: the raw pattern and
/// its command, returning the block's combined output with trailing whitespace
/// trimmed or the reference's failure sentence. The caller captures the
/// working directory, session and effort its shell needs.
pub type ShellBlockRunner<'a> = dyn Fn(&str, &str) -> Result<String, String> + 'a;

/// The environment a skill prompt composes in.
pub struct PromptContext<'a> {
    /// The working directory `${CLAUDE_PROJECT_DIR}` expands to.
    pub cwd: &'a Path,
    /// The value `${CLAUDE_SESSION_ID}` expands to.
    pub session_id: &'a str,
    /// When true, shell blocks are replaced by the policy sentence instead
    /// of running.
    pub shell_disabled: bool,
    /// Runs shell blocks when they are enabled. Composing a prompt that
    /// carries a non-empty shell block with no runner is an error.
    pub runner: Option<&'a ShellBlockRunner<'a>>,
}

/// Whether the working directory is inside a git repository (`aSt`: git's own
/// answer, and the string must be exactly "true" because a bare repository
/// exits 0 with "false").
pub fn is_git_repository(cwd: &Path) -> bool {
    std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(cwd)
        .output()
        .is_ok_and(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "true"
        })
}

/// Compose a skill prompt from its full file text (frontmatter included).
///
/// The base-directory line, the body, the caller's args substituted with the
/// reference's `!` escaping, the `${...}` variables, and the shell blocks
/// expanded or redacted.
pub fn file_prompt(
    text: &str,
    base_dir: Option<&Path>,
    args: &str,
    context: &PromptContext<'_>,
) -> Result<String, String> {
    let body = body_after_frontmatter(text);
    let mut prompt = match base_dir {
        Some(dir) => format!("Base directory for this skill: {}\n\n{body}", dir.display()),
        None => body.to_owned(),
    };
    prompt = substitute_arguments(&prompt, args, &argument_names(text));
    if let Some(dir) = base_dir {
        prompt = prompt.replace("${CLAUDE_SKILL_DIR}", &dir.to_string_lossy());
    }
    // `wn()`: the launch directory, never the repository root.
    prompt = prompt.replace("${CLAUDE_PROJECT_DIR}", &context.cwd.to_string_lossy());
    prompt = prompt.replace("${CLAUDE_SESSION_ID}", context.session_id);
    if context.shell_disabled {
        Ok(redact_shell_blocks(&prompt))
    } else {
        expand_shell_blocks(&prompt, context.runner)
    }
}

/// Replaces each `` !`command` `` with the command's output, as the reference
/// runs skill prompts through its Bash tool. A failing command fails the skill
/// with the tool's sentence.
fn expand_shell_blocks(
    text: &str,
    runner: Option<&ShellBlockRunner<'_>>,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let fenced = fenced_block(rest);
        let inline = inline_block(rest);
        let block = match (fenced, inline) {
            (Some(fenced), Some(inline)) => {
                Some(if fenced.0 <= inline.0 { fenced } else { inline })
            }
            (Some(fenced), None) => Some(fenced),
            (None, Some(inline)) => Some(inline),
            (None, None) => None,
        };
        let Some((start, end, command)) = block else {
            break;
        };
        let pattern = &rest[start..end];
        out.push_str(&rest[..start]);
        // An empty block runs nothing in the reference: it stays raw.
        if command.trim().is_empty() {
            out.push_str(pattern);
            rest = &rest[end..];
            continue;
        }
        let Some(runner) = runner else {
            return Err(format!(
                "Skill shell block cannot run: no shell runner was supplied for pattern \"{pattern}\""
            ));
        };
        out.push_str(&runner(pattern, command)?);
        rest = &rest[end..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A fenced ```` ```! ```` block: its start, the index just past the closing
/// fence, and the command inside (the reference's `vin`).
fn fenced_block(text: &str) -> Option<(usize, usize, &str)> {
    let start = text.find("```!")?;
    let after = start + 4;
    let close = text[after..].find("```")?;
    let raw = &text[after..after + close];
    let raw = raw.strip_suffix('\n').unwrap_or(raw);
    let command = raw.trim_start();
    Some((start, after + close + 3, command))
}

/// The next inline `` !`command` `` whose `!` starts a word: its start, the
/// index just past the closing backtick, and the command.
fn inline_block(text: &str) -> Option<(usize, usize, &str)> {
    let mut cursor = 0;
    while let Some(found) = text[cursor..].find("!`") {
        let start = cursor + found;
        let word_start =
            start == 0 || text[..start].chars().next_back().is_some_and(char::is_whitespace);
        if word_start
            && let Some(end) = text[start + 2..].find('`')
            && !text[start + 2..start + 2 + end].contains('\n')
        {
            return Some((start, start + 2 + end + 1, &text[start + 2..start + 2 + end]));
        }
        cursor = start + 1;
    }
    None
}

/// `aO`: replaces fenced ```` ```! ... ``` ```` and inline `` !`...` ``
/// blocks with the policy sentence.
fn redact_shell_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let fenced = rest.find("```!");
        let inline = inline_block(rest);
        match (fenced, inline) {
            (Some(fenced_at), inline) if inline.is_none_or(|(at, _, _)| fenced_at <= at) => {
                let after = &rest[fenced_at + 4..];
                let Some(end) = after.find("```") else {
                    break;
                };
                out.push_str(&rest[..fenced_at]);
                out.push_str(SHELL_DISABLED);
                rest = &after[end + 3..];
            }
            (_, Some((at, end, _))) => {
                out.push_str(&rest[..at]);
                out.push_str(SHELL_DISABLED);
                rest = &rest[end..];
            }
            _ => break,
        }
    }
    out.push_str(rest);
    out
}

/// The user's args split the way the reference's shell-word reader does:
/// whitespace-separated words with single and double quotes grouping.
fn split_args(args: &str) -> Vec<String> {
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

/// `$w`: an arg value can never open a shell block. The three replacements
/// run in the reference's order.
fn escape_shell_marks(value: &str) -> String {
    let spaced = value.replace("`!", "` !").replace("!`", "! `");
    let mut out = String::with_capacity(spaced.len());
    let mut previous: Option<char> = None;
    for character in spaced.chars() {
        if character == '!' && previous.is_none_or(char::is_whitespace) {
            out.push('\\');
        }
        out.push(character);
        previous = Some(character);
    }
    out
}

/// `ghe`: substitutes `$ARGUMENTS`, `$1`, `$ARGUMENTS[n]` and the declared
/// argument names, appending `ARGUMENTS: <args>` when nothing consumed them.
/// A backslash before a recognised placeholder keeps it literal.
fn substitute_arguments(text: &str, args: &str, names: &[String]) -> String {
    const DOLLAR: char = '\u{1}';
    let words = split_args(args);
    let protect = |value: &str| escape_shell_marks(value).replace('$', "\u{1}");
    let characters: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut used = false;
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character == '\\'
            && characters.get(index + 1) == Some(&'$')
            && placeholder(&characters[index + 2..], names, &words, args, true).is_some()
        {
            out.push(DOLLAR);
            index += 2;
            continue;
        }
        if character == '$'
            && let Some((value, consumed)) =
                placeholder(&characters[index + 1..], names, &words, args, false)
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

/// JS `\w`: ASCII letters, digits and underscore. A Unicode alphanumeric is
/// not a word character, so `$1é` substitutes where `$1abc` stays literal.
fn js_word_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

/// Recognises a placeholder after a `$`: the value it stands for and how many
/// characters it consumed. With `probe` the value is not needed (the escape
/// check only asks whether a placeholder is there).
fn placeholder(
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
    // `\$(\d+)(?!\w)`: a positional must end the word (`$1abc` is literal);
    // JS `\w` is ASCII, so `$1é` substitutes and leaves the accent.
    let positional_boundary =
        tail[digits.len()..].chars().next().is_none_or(|character| !js_word_character(character));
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
                after.is_none_or(|character| character != '[' && !js_word_character(character));
            if boundary && best.is_none_or(|(best, _)| name.len() > best.len()) {
                best = Some((name, names.iter().position(|candidate| candidate == name)?));
            }
        }
    }
    let (_, position) = best?;
    let value = word(position)?;
    Some((value, names[position].len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain_context(cwd: &Path) -> PromptContext<'_> {
        PromptContext { cwd, session_id: "session", shell_disabled: false, runner: None }
    }

    #[test]
    fn a_placeholder_free_body_appends_arguments() {
        let prompt = file_prompt("Body\n", None, "x y", &plain_context(&std::env::temp_dir()))
            .expect("composes");
        // `ghe` appends to the body verbatim; the body's own newline stays.
        assert_eq!(prompt, "Body\n\n\nARGUMENTS: x y");
    }

    #[test]
    fn a_positional_placeholder_needs_a_word_boundary() {
        let prompt = file_prompt(
            "$1abc $1\n$1\u{e9}\n",
            None,
            "one two",
            &plain_context(&std::env::temp_dir()),
        )
        .expect("composes");
        // `$1` is the second word (zero-based, as `ghe` reads it).
        assert!(prompt.starts_with("$1abc two"), "{prompt}");
        // JS `\w` is ASCII: `$1é` substitutes, `$1abc` stays literal.
        assert!(prompt.contains("two\u{e9}"), "{prompt}");
    }

    #[test]
    fn a_named_placeholder_needs_a_word_boundary() {
        let prompt = file_prompt(
            "---\nname: mine\narguments: target\n---\n$target\u{e9} $target_ $targets $target\n",
            None,
            "one two",
            &plain_context(&std::env::temp_dir()),
        )
        .expect("composes");
        // JS `\w` is ASCII: the accent ends the word, `_` and a letter do not.
        assert!(prompt.contains("one\u{e9} $target_ $targets one"), "{prompt}");
    }

    #[test]
    fn arguments_index_reads_the_zero_based_word() {
        let prompt = file_prompt(
            "[ $ARGUMENTS[1] ]\n",
            None,
            "one two",
            &plain_context(&std::env::temp_dir()),
        )
        .expect("composes");
        assert_eq!(prompt, "[ two ]\n");
    }

    #[test]
    fn a_file_skill_serves_its_base_directory_and_substituted_args() {
        let dir = std::env::temp_dir();
        let text = "---\nname: mine\narguments: target\n---\nReview ${CLAUDE_SKILL_DIR} for $target in ${CLAUDE_PROJECT_DIR}.\n";
        let prompt = file_prompt(
            text,
            Some(&dir),
            "src/lib.rs",
            &PromptContext {
                cwd: &dir,
                session_id: "session",
                shell_disabled: false,
                runner: None,
            },
        )
        .expect("the prompt composes");
        assert!(
            prompt.starts_with(&format!("Base directory for this skill: {}\n\n", dir.display())),
            "{prompt:.120}"
        );
        assert!(prompt.contains(&format!("Review {}", dir.display())), "{prompt}");
        assert!(prompt.contains("for src/lib.rs in "), "{prompt}");
        assert!(!prompt.contains("$target"), "{prompt}");
        assert!(!prompt.contains("${"), "{prompt}");
    }

    #[test]
    fn file_skill_shell_blocks_are_redacted_by_policy() {
        let dir = std::env::temp_dir();
        let text = "Status:\n\n```!\nprintf one\n```\n\nInline: !`printf two`\n";
        let prompt = file_prompt(
            text,
            None,
            "",
            &PromptContext { cwd: &dir, session_id: "session", shell_disabled: true, runner: None },
        )
        .expect("a redacted prompt composes");
        assert!(!prompt.contains("printf"), "{prompt}");
        assert_eq!(
            prompt.matches(SHELL_DISABLED).count(),
            2,
            "both the fenced and the inline block are replaced: {prompt}"
        );
    }

    #[test]
    fn a_file_skill_args_value_never_opens_a_shell_block() {
        let dir = std::env::temp_dir();
        let args = "!`touch /tmp/skill-args-escape` and `!x";
        let prompt = file_prompt("$ARGUMENTS\n", None, args, &plain_context(&dir))
            .expect("the prompt composes");
        assert!(
            prompt.contains("touch /tmp/skill-args-escape"),
            "the args text stays in the prompt, got {prompt}"
        );
        assert!(!prompt.contains("!`"), "the args value cannot form a shell block: {prompt}");
        assert!(!prompt.contains("`!"), "the closing pair is broken too: {prompt}");
    }

    #[test]
    fn a_shell_block_runs_through_the_runner() {
        let runner: &ShellBlockRunner<'_> = &|_pattern, command| Ok(format!("[{command}]"));
        let prompt = file_prompt(
            "value= !`printf x`\n",
            None,
            "",
            &PromptContext {
                cwd: &std::env::temp_dir(),
                session_id: "",
                shell_disabled: false,
                runner: Some(runner),
            },
        )
        .expect("the block expands");
        assert_eq!(prompt, "value= [printf x]\n");
    }

    #[test]
    fn a_fenced_shell_block_runs_through_the_runner() {
        let runner: &ShellBlockRunner<'_> = &|_pattern, command| Ok(format!("<{command}>"));
        let prompt = file_prompt(
            "Status:\n\n```!\nprintf one\n```\n\nDone\n",
            None,
            "",
            &PromptContext {
                cwd: &std::env::temp_dir(),
                session_id: "",
                shell_disabled: false,
                runner: Some(runner),
            },
        )
        .expect("the fenced block expands");
        assert_eq!(prompt, "Status:\n\n<printf one>\n\nDone\n");
    }

    #[test]
    fn a_failing_shell_block_propagates_the_runner_error() {
        let runner: &ShellBlockRunner<'_> = &|_pattern, _command| Err("boom".to_owned());
        let message = file_prompt(
            "```!\nprintf one\n```\n",
            None,
            "",
            &PromptContext {
                cwd: &std::env::temp_dir(),
                session_id: "",
                shell_disabled: false,
                runner: Some(runner),
            },
        )
        .expect_err("the runner error propagates");
        assert_eq!(message, "boom");
    }

    #[test]
    fn a_mid_word_bang_stays_raw() {
        let prompt =
            file_prompt("value=!`printf x`", None, "", &plain_context(&std::env::temp_dir()))
                .expect("no block is found");
        assert_eq!(prompt, "value=!`printf x`");
    }

    #[test]
    fn an_empty_block_stays_raw() {
        let prompt = file_prompt("a !`` b", None, "", &plain_context(&std::env::temp_dir()))
            .expect("an empty block runs nothing");
        assert_eq!(prompt, "a !`` b");
    }

    #[test]
    fn a_block_with_no_runner_is_an_error() {
        let message =
            file_prompt("value= !`printf x`\n", None, "", &plain_context(&std::env::temp_dir()))
                .expect_err("a block needs a runner");
        assert!(
            message.contains("no shell runner was supplied") && message.contains("!`printf x`"),
            "{message}"
        );
    }

    #[test]
    fn an_escaped_arguments_placeholder_stays_literal() {
        let prompt = file_prompt(
            "\\$ARGUMENTS and $ARGUMENTS",
            None,
            "x",
            &plain_context(&std::env::temp_dir()),
        )
        .expect("composes");
        assert_eq!(prompt, "$ARGUMENTS and x");
    }

    #[test]
    fn quoted_arguments_group_into_words() {
        let prompt = file_prompt(
            "$0|$1|$ARGUMENTS[0]|$ARGUMENTS[1]",
            None,
            "\"a b\" 'c d'",
            &plain_context(&std::env::temp_dir()),
        )
        .expect("composes");
        assert_eq!(prompt, "a b|c d|a b|c d");
    }

    #[test]
    fn an_out_of_range_or_unknown_argument_stays_literal() {
        let prompt = file_prompt(
            "---\nname: mine\narguments: target\n---\n$ARGUMENTS[5] $missing $target",
            None,
            "one two",
            &plain_context(&std::env::temp_dir()),
        )
        .expect("composes");
        assert_eq!(prompt, "$ARGUMENTS[5] $missing one");
    }

    #[test]
    fn is_git_repository_recognises_a_work_tree() {
        let plain = tempfile::tempdir().expect("a scratch directory");
        assert!(!is_git_repository(plain.path()), "a plain tempdir is no repository");
        let repo = tempfile::tempdir().expect("a scratch repository");
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(repo.path())
            .status()
            .expect("git init runs");
        assert!(status.success(), "git init succeeds");
        assert!(is_git_repository(repo.path()));
    }
}
