//! The line diff behind the file tools' `structuredPatch`: the same Myers
//! walk, tokenisation and
//! hunk builder, so patch boundaries match byte for byte.

use std::collections::HashMap;

/// One hunk of a structured patch.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Hunk {
    /// The first old line the hunk covers.
    pub(crate) old_start: u64,
    /// The old line count.
    pub(crate) old_lines: u64,
    /// The first new line the hunk covers.
    pub(crate) new_start: u64,
    /// The new line count.
    pub(crate) new_lines: u64,
    /// The hunk's prefixed lines.
    pub(crate) lines: Vec<String>,
}

#[derive(Debug, Clone)]
struct Component {
    count: u64,
    added: bool,
    removed: bool,
    previous: Option<usize>,
}

#[derive(Debug, Clone)]
struct Path {
    old_pos: i64,
    last: Option<usize>,
}

struct Components {
    items: Vec<Component>,
}

impl Components {
    fn push(&mut self, component: Component) -> usize {
        self.items.push(component);
        self.items.len() - 1
    }

    fn chain(&self, last: Option<usize>) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut current = last;
        while let Some(index) = current {
            chain.push(index);
            current = self.items[index].previous;
        }
        chain.reverse();
        chain
    }
}

/// The line tokens jsdiff's `diffLines` compares: a token carries its line
/// terminator, and a trailing newline does not produce an empty token.
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            tokens.push(text[start..=index].to_owned());
            index += 1;
            start = index;
        } else if bytes[index] == b'\r' && index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
            tokens.push(text[start..index + 2].to_owned());
            index += 2;
            start = index;
        } else {
            index += 1;
        }
    }
    if start < text.len() {
        tokens.push(text[start..].to_owned());
    }
    tokens.retain(|token| !token.is_empty());
    tokens
}

/// A component's value split into lines: every line keeps its terminator
/// except a last line that has none.
fn split_value(value: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut start = 0;
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            lines.push(value[start..=index].to_owned());
            index += 1;
            start = index;
        } else {
            index += 1;
        }
    }
    if start < value.len() {
        lines.push(value[start..].to_owned());
    }
    lines
}

struct Diff {
    old: Vec<String>,
    new: Vec<String>,
    components: Components,
}

impl Diff {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        reason = "jsdiff's Myers walk indexes line tokens with the signed diagonal arithmetic"
    )]
    fn extract_common(&mut self, path: &mut Path, diagonal: i64) -> i64 {
        let new_len = self.new.len() as i64;
        let old_len = self.old.len() as i64;
        let mut old_pos = path.old_pos;
        let mut new_pos = old_pos - diagonal;
        let mut common = 0i64;
        while new_pos + 1 < new_len
            && old_pos + 1 < old_len
            && self.old[(old_pos + 1) as usize] == self.new[(new_pos + 1) as usize]
        {
            new_pos += 1;
            old_pos += 1;
            common += 1;
        }
        if common > 0 {
            let previous = path.last;
            let index = self.components.push(Component {
                count: common as u64,
                added: false,
                removed: false,
                previous,
            });
            path.last = Some(index);
        }
        path.old_pos = old_pos;
        // The reference's `extractCommon` returns the new-side position, which
        // its completion check compares against the new length.
        new_pos
    }

    fn add_to_path(&mut self, path: &Path, added: bool, removed: bool, step: i64) -> Path {
        if let Some(index) = path.last {
            let previous = self.components.items[index].clone();
            if previous.added == added && previous.removed == removed {
                let replacement = self.components.push(Component {
                    count: previous.count + 1,
                    added,
                    removed,
                    previous: previous.previous,
                });
                return Path { old_pos: path.old_pos + step, last: Some(replacement) };
            }
        }
        let replacement =
            self.components.push(Component { count: 1, added, removed, previous: path.last });
        Path { old_pos: path.old_pos + step, last: Some(replacement) }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "jsdiff's Myers walk slices the old and new token vectors by component counts"
    )]
    fn build_values(&self, last: Option<usize>) -> Vec<(bool, bool, String)> {
        let chain = self.components.chain(last);
        let mut values = Vec::new();
        let mut old_index = 0usize;
        let mut new_index = 0usize;
        for index in chain {
            let component = &self.components.items[index];
            if component.removed {
                let end = old_index + component.count as usize;
                values.push((false, true, self.old[old_index..end].concat()));
                old_index = end;
            } else {
                let end = new_index + component.count as usize;
                values.push((component.added, false, self.new[new_index..end].concat()));
                new_index = end;
                if !component.added {
                    old_index += component.count as usize;
                }
            }
        }
        values
    }
}

/// The diff components, or `None` when the edit-length budget or the timeout
/// runs out (the reference returns an empty patch then).
/// jsdiff's component diff. The reference has no wall-clock bound here (its
/// `jsdiff` computes to completion), so a deadline would change the recorded
/// hunks under load; the only bounds are the algorithm's own.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "jsdiff's Myers walk tracks positions as JavaScript numbers"
)]
fn components(old: &str, new: &str) -> Option<Vec<(bool, bool, String)>> {
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);
    let mut diff =
        Diff { old: old_tokens, new: new_tokens, components: Components { items: Vec::new() } };
    let old_len = diff.old.len() as i64;
    let new_len = diff.new.len() as i64;
    // jsdiff tracks only the diagonals it has reached, so the frontier grows
    // with the edit distance rather than the file length.
    let mut frontier: HashMap<i64, Path> = HashMap::new();
    let mut start = Path { old_pos: -1, last: None };
    let common = diff.extract_common(&mut start, 0);
    if start.old_pos + 1 >= old_len && common + 1 >= new_len {
        return Some(diff.build_values(start.last));
    }
    frontier.insert(0, start);
    let max = old_len + new_len;
    let mut edit = 1i64;
    let mut forward = i64::MIN / 2;
    let mut backward = i64::MAX / 2;
    while edit <= max {
        let mut diagonal = forward.max(-edit);
        while diagonal <= backward.min(edit) {
            let left = frontier.remove(&(diagonal - 1));
            let right = frontier.get(&(diagonal + 1)).cloned();
            let right_usable = right.as_ref().is_some_and(|path| {
                let position = path.old_pos - diagonal;
                (0..new_len).contains(&position)
            });
            let left_usable = left.as_ref().is_some_and(|path| path.old_pos + 1 < old_len);
            if !right_usable && !left_usable {
                frontier.remove(&diagonal);
                diagonal += 2;
                continue;
            }
            let mut path = if !left_usable
                || (right_usable
                    && left.as_ref().map_or(0, |path| path.old_pos)
                        < right.as_ref().map_or(0, |path| path.old_pos))
            {
                let Some(right) = right else {
                    diagonal += 2;
                    continue;
                };
                diff.add_to_path(&right, true, false, 0)
            } else {
                let Some(left) = left else {
                    diagonal += 2;
                    continue;
                };
                diff.add_to_path(&left, false, true, 1)
            };
            let common = diff.extract_common(&mut path, diagonal);
            if path.old_pos + 1 >= old_len && common + 1 >= new_len {
                return Some(diff.build_values(path.last));
            }
            frontier.insert(diagonal, path.clone());
            if path.old_pos + 1 >= old_len {
                backward = backward.min(diagonal - 1);
            }
            if common + 1 >= new_len {
                forward = forward.max(diagonal + 1);
            }
            diagonal += 2;
        }
        edit += 1;
    }
    None
}

/// The structured patch the file tools record, with jsdiff's context merging
/// and its no-newline markers.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "jsdiff's hunk builder mixes the signed line positions with unsigned line counts"
)]
pub(crate) fn structured_patch(old: &str, new: &str, context: usize) -> Vec<Hunk> {
    let Some(components) = components(old, new) else {
        return Vec::new();
    };
    let mut items: Vec<(bool, bool, Vec<String>)> = components
        .into_iter()
        .map(|(added, removed, value)| (added, removed, split_value(&value)))
        .collect();
    items.push((false, false, Vec::new()));
    let mut hunks = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut old_start = 0u64;
    let mut new_start = 0u64;
    let mut old_line = 1u64;
    let mut new_line = 1u64;
    let context_lines = context as u64;
    for index in 0..items.len() {
        let (added, removed, ref value_lines) = items[index];
        if added || removed {
            if old_start == 0 {
                old_start = old_line;
                new_start = new_line;
                if index > 0 {
                    let previous = &items[index - 1].2;
                    let kept =
                        previous.iter().rev().take(context).rev().cloned().collect::<Vec<_>>();
                    lines = kept.iter().map(|line| format!(" {line}")).collect();
                    old_start -= lines.len() as u64;
                    new_start -= lines.len() as u64;
                }
            }
            for line in value_lines {
                lines.push(format!("{}{line}", if added { "+" } else { "-" }));
            }
            if added {
                new_line += value_lines.len() as u64;
            } else {
                old_line += value_lines.len() as u64;
            }
        } else {
            if old_start != 0 {
                if value_lines.len() as u64 <= context_lines * 2 && index < items.len() - 2 {
                    for line in value_lines {
                        lines.push(format!(" {line}"));
                    }
                } else {
                    let kept = value_lines.len().min(context);
                    for line in &value_lines[..kept] {
                        lines.push(format!(" {line}"));
                    }
                    hunks.push(Hunk {
                        old_start,
                        old_lines: old_line - old_start + kept as u64,
                        new_start,
                        new_lines: new_line - new_start + kept as u64,
                        lines: std::mem::take(&mut lines),
                    });
                    old_start = 0;
                    new_start = 0;
                }
            }
            old_line += value_lines.len() as u64;
            new_line += value_lines.len() as u64;
        }
    }
    for hunk in &mut hunks {
        let mut index = 0;
        while index < hunk.lines.len() {
            if hunk.lines[index].ends_with('\n') {
                hunk.lines[index].pop();
            } else {
                hunk.lines.insert(index + 1, "\\ No newline at end of file".to_owned());
                index += 1;
            }
            index += 1;
        }
    }
    hunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_line_change_keeps_three_context_lines() {
        let old = "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n";
        let new = "line 1\nline 2\nLINE 3\nline 4\nline 5\nline 6\nline 7\nline 8\n";
        let hunks = structured_patch(old, new, 3);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].old_start, 1);
        assert_eq!(hunks[0].old_lines, 6);
        assert_eq!(hunks[0].new_lines, 6);
        assert_eq!(
            hunks[0].lines,
            vec![" line 1", " line 2", "-line 3", "+LINE 3", " line 4", " line 5", " line 6"]
        );
    }

    #[test]
    fn a_change_near_the_end_starts_three_lines_early() {
        let old = (1..=20).map(|line| format!("line {line}\n")).collect::<Vec<_>>().concat();
        let new = old.replace("line 15", "LINE 15");
        let hunks = structured_patch(&old, &new, 3);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].old_start, 12);
        assert_eq!(hunks[0].old_lines, 7);
        assert_eq!(
            hunks[0].lines,
            vec![
                " line 12", " line 13", " line 14", "-line 15", "+LINE 15", " line 16", " line 17",
                " line 18"
            ]
        );
    }

    #[test]
    fn two_distant_changes_split_into_two_hunks() {
        let old = (1..=20).map(|line| format!("line {line}\n")).collect::<Vec<_>>().concat();
        let mut new = old.replace("line 2\n", "LINE 2\n");
        new = new.replace("line 18\n", "LINE 18\n");
        let hunks = structured_patch(&old, &new, 3);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].old_start, 1);
        assert_eq!(hunks[1].old_start, 15);
    }

    #[test]
    fn a_two_line_file_reports_its_whole_hunk() {
        let hunks =
            structured_patch("existing content\nline two\n", "changed content\nline two\n", 3);
        assert_eq!(hunks.len(), 1);
        assert_eq!(
            (hunks[0].old_start, hunks[0].old_lines, hunks[0].new_start, hunks[0].new_lines),
            (1, 2, 1, 2)
        );
        assert_eq!(hunks[0].lines, vec!["-existing content", "+changed content", " line two"]);
    }

    #[test]
    fn a_missing_final_newline_gets_the_marker() {
        let hunks = structured_patch("first\nsecond", "first\nchanged", 3);
        assert_eq!(hunks.len(), 1);
        assert_eq!(
            hunks[0].lines,
            vec![
                " first",
                "-second",
                "\\ No newline at end of file",
                "+changed",
                "\\ No newline at end of file"
            ]
        );
    }

    #[test]
    fn identical_content_has_no_hunks() {
        assert!(structured_patch("same\n", "same\n", 3).is_empty());
    }
}
