//! The comment-preserving writer behind the settings host-native tools.
//!
//! A `Set` names a catalogue pattern and the concrete path it fills (the
//! pattern says where the item sits, so a display path with dots in a name
//! is never re-parsed). A `Remove` carries an empty pattern and the entry
//! path `accounts.<display_name>`, and the writer locates the entry by
//! exact `display_name` equality on the `[[accounts]]` array. One pass
//! applies every edit to the current text, and the caller validates the
//! candidate with the boot loader before it replaces the file.

use forge_primitives::settings::{
    EditKind, SettingsDocument, SettingsEdit, SettingsEditOp, SettingsEditRequest, SettingsKey,
};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

/// Why an edit could not be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteError {
    /// The loader-facing words, and the key to anchor them at where one is
    /// known.
    pub message: String,
    pub key_path: Option<String>,
}

fn invalid(message: impl Into<String>, key_path: Option<String>) -> WriteError {
    WriteError { message: message.into(), key_path }
}

/// Apply every edit to the current text.
pub(crate) fn apply(
    current: &str,
    edits: &[SettingsEditRequest],
    document: &SettingsDocument,
) -> Result<String, WriteError> {
    // **One path, one edit.** Two edits for one key have no defined winner,
    // and the second would silently undo the first while the save reported a
    // change; the batch is refused rather than guessed at.
    let mut named = std::collections::HashSet::with_capacity(edits.len());
    for edit in edits {
        if !named.insert(edit.key_path.as_str()) {
            return Err(invalid(
                format!(
                    "`{}` appears twice in one save; a batch names each key once",
                    edit.key_path,
                ),
                Some(edit.key_path.clone()),
            ));
        }
    }
    let mut doc: DocumentMut = current
        .parse()
        .map_err(|error| invalid(format!("the current file does not parse: {error}"), None))?;
    // **A batch creates an account by naming it.** An account path cannot
    // descend into a table that does not exist, so a display_name edit that
    // names a new account appends its `[[accounts]]` table before the normal
    // pass, which then fills the other fields in. An edit that renames an
    // existing entry names that entry's own table, so nothing is appended
    // for it.
    for edit in edits {
        let Some(name) = created_account_name(&doc, edit, document) else { continue };
        append_account(&mut doc, &name);
    }
    // **A rename is applied last.** Locating an entry by its pre-edit name
    // (an org's, a project's, an account's) fails once that name moved, so a
    // batch that renames and edits the same entry applies the edits first.
    // A project's rename goes before its org's: the project's own identity is
    // the org's pre-edit name.
    let mut rest: Vec<&SettingsEditRequest> = Vec::new();
    let mut nested_renames: Vec<&SettingsEditRequest> = Vec::new();
    let mut entry_renames: Vec<&SettingsEditRequest> = Vec::new();
    for edit in edits {
        match identity_pattern(edit, document) {
            None => rest.push(edit),
            Some("orgs[].projects[].name") => nested_renames.push(edit),
            Some(_) => entry_renames.push(edit),
        }
    }
    for edit in rest {
        apply_one(&mut doc, edit, document)?;
    }
    for edit in nested_renames {
        apply_one(&mut doc, edit, document)?;
    }
    for edit in entry_renames {
        apply_one(&mut doc, edit, document)?;
    }
    let text = doc.to_string();
    // toml_edit renders `\n`; a CRLF file comes back as it went in, including
    // inside a multi-line string, where the newline is content rather than
    // layout. **The layout is read from the first newline**: a CRLF inside a
    // string in an otherwise LF file is content and must not decide it.
    let crlf = current
        .find('\n')
        .is_some_and(|at| at > 0 && current.as_bytes().get(at - 1) == Some(&b'\r'));
    Ok(if crlf { text.replace("\r\n", "\n").replace('\n', "\r\n") } else { text })
}

/// The catalogue pattern of an edit when it is one of the fields that names
/// its entry, which a batch must apply after the edit's other changes.
fn identity_pattern<'a>(
    edit: &'a SettingsEditRequest,
    document: &'a SettingsDocument,
) -> Option<&'a str> {
    let pattern = if edit.pattern.is_empty() {
        find_key(document, &edit.key_path).map(|key| key.pattern.as_str())?
    } else {
        edit.pattern.as_str()
    };
    matches!(
        pattern,
        "orgs[].name" | "orgs[].projects[].name" | "accounts[].display_name" | "slack[].workspace"
    )
    .then_some(pattern)
}

/// The account a batch creates, when the edit is the `display_name` that
/// names it: a name the document does not carry, and a value exactly equal
/// to the path's name segment. Any other display_name edit renames its own
/// entry and is left to the identity pass.
fn created_account_name(
    doc: &DocumentMut,
    edit: &SettingsEditRequest,
    document: &SettingsDocument,
) -> Option<String> {
    let pattern = if edit.pattern.is_empty() {
        find_key(document, &edit.key_path).map(|key| key.pattern.as_str())?
    } else {
        edit.pattern.as_str()
    };
    if pattern != "accounts[].display_name" {
        return None;
    }
    let name = match_pattern(pattern, &edit.key_path)?.first()?.clone();
    if edit.value.as_ref().and_then(serde_json::Value::as_str) != Some(name.as_str()) {
        return None;
    }
    let taken =
        doc.as_table().get("accounts").and_then(Item::as_array_of_tables).is_some_and(|accounts| {
            accounts.iter().any(|table| {
                table.get("display_name").and_then(Item::as_str) == Some(name.as_str())
            })
        });
    (!taken).then_some(name)
}

/// Append a new `[[accounts]]` table carrying only the name; the batch's
/// other edits fill the rest in.
fn append_account(doc: &mut DocumentMut, name: &str) {
    let root = doc.as_table_mut();
    if !root.contains_key("accounts") {
        root.insert("accounts", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let Some(accounts) = root.get_mut("accounts").and_then(Item::as_array_of_tables_mut) else {
        return;
    };
    let mut table = Table::new();
    table.insert("display_name", Item::Value(Value::from(name.to_owned())));
    accounts.push(table);
}

/// Remove one whole `[[accounts]]` entry named by `accounts.<display_name>`.
/// The entry's sub-tables (`[accounts.env]`, `[accounts.model_slugs]`,
/// `[accounts.model_aliases]`) belong to the table and go with it.
fn remove_entry(doc: &mut DocumentMut, edit: &SettingsEditRequest) -> Result<(), WriteError> {
    let not_found = || {
        invalid(
            format!("`{}` is no longer in this config", edit.key_path),
            Some(edit.key_path.clone()),
        )
    };
    if edit.area != "accounts" || !edit.pattern.is_empty() {
        return Err(invalid(
            format!("`{}` is not a removable entry", edit.key_path),
            Some(edit.key_path.clone()),
        ));
    }
    let name = edit.key_path.strip_prefix("accounts.").ok_or_else(|| {
        invalid(
            format!("`{}` is not an account entry path", edit.key_path),
            Some(edit.key_path.clone()),
        )
    })?;
    let accounts = match doc.as_table_mut().get_mut("accounts") {
        None => return Err(not_found()),
        Some(item) => item.as_array_of_tables_mut().ok_or_else(|| {
            invalid(
                format!(
                    "`{}` cannot be removed: `accounts` is not an [[accounts]] array of tables in \
                     this config",
                    edit.key_path
                ),
                Some(edit.key_path.clone()),
            )
        })?,
    };
    let index = accounts
        .iter()
        .position(|table| table.get("display_name").and_then(Item::as_str) == Some(name))
        .ok_or_else(not_found)?;
    let left = remove_entry_at(accounts, index);
    keep_prefix(doc.as_table_mut(), left);
    Ok(())
}

/// Remove one table from an array of tables, moving its comments onto the
/// entry that follows so a removal does not take the reader's notes with
/// it. A removed last (or only) entry's comments are returned for
/// [`keep_prefix`] to place at the end of the table that held the array,
/// so they never land inside the surviving account's body.
fn remove_entry_at(array: &mut ArrayOfTables, index: usize) -> Option<String> {
    let prefix = array
        .get(index)
        .and_then(|table| table.decor().prefix().and_then(|raw| raw.as_str()).map(str::to_owned));
    let Some(prefix) = prefix.filter(|text| !text.trim().is_empty()) else {
        array.remove(index);
        return None;
    };
    array.remove(index);
    if let Some(next) = array.get_mut(index) {
        let existing = next
            .decor()
            .prefix()
            .and_then(|raw| raw.as_str())
            .map(str::to_owned)
            .unwrap_or_default();
        next.decor_mut().set_prefix(format!("{prefix}{existing}"));
        return None;
    }
    Some(prefix)
}

/// Put a leftover entry's comments at the end of the table that held the
/// array, so a last or only-entry removal keeps them.
fn keep_prefix(table: &mut Table, prefix: Option<String>) {
    if let Some(prefix) = prefix {
        keep_suffix(table, &prefix);
    }
}

fn apply_one(
    doc: &mut DocumentMut,
    edit: &SettingsEditRequest,
    document: &SettingsDocument,
) -> Result<(), WriteError> {
    match edit.op {
        SettingsEditOp::Set => set_key(doc, edit, document),
        SettingsEditOp::Remove => remove_entry(doc, edit),
    }
}

fn find_key<'a>(document: &'a SettingsDocument, path: &str) -> Option<&'a SettingsKey> {
    document.areas.iter().flat_map(|area| &area.keys).find(|key| key.path == path)
}

fn set_key(
    doc: &mut DocumentMut,
    edit: &SettingsEditRequest,
    document: &SettingsDocument,
) -> Result<(), WriteError> {
    let absent;
    let key: &SettingsKey = match find_key(document, &edit.key_path) {
        Some(found) => {
            if !edit.pattern.is_empty() && edit.pattern != found.pattern {
                return Err(invalid(
                    format!("`{}` is not the key it was loaded as", edit.key_path),
                    Some(edit.key_path.clone()),
                ));
            }
            found
        }
        // **An optional key the config does not set emits no row.** The
        // edit carries the catalogue pattern that would create it, and the
        // writer locates from the pattern rather than the missing row.
        None if !edit.pattern.is_empty() => {
            absent =
                crate::settings::synthetic_key(&edit.key_path, &edit.pattern).ok_or_else(|| {
                    invalid(
                        format!("`{}` is not a catalogue key", edit.key_path),
                        Some(edit.key_path.clone()),
                    )
                })?;
            &absent
        }
        None => {
            return Err(invalid(
                format!("`{}` is no longer in this config", edit.key_path),
                Some(edit.key_path.clone()),
            ));
        }
    };
    let value = edit.value.clone().unwrap_or(serde_json::Value::Null);
    if value.is_null() {
        return remove_leaf(doc, key);
    }
    let toml = to_toml(&value, key.edit.kind, &key.edit.allowed, &edit.key_path)?;
    let (steps, leaf) = locate(key).ok_or_else(|| {
        invalid(
            format!("`{}` does not fill its catalogue pattern", edit.key_path),
            Some(edit.key_path.clone()),
        )
    })?;
    let parent = descend(doc, &steps, true).ok_or_else(|| {
        invalid(
            format!("`{}` has no table to write into", edit.key_path),
            Some(edit.key_path.clone()),
        )
    })?;
    parent.set(&leaf, toml);
    Ok(())
}

fn remove_leaf(doc: &mut DocumentMut, key: &SettingsKey) -> Result<(), WriteError> {
    let (steps, leaf) = locate(key).ok_or_else(|| {
        invalid(
            format!("`{}` does not fill its catalogue pattern", key.path),
            Some(key.path.clone()),
        )
    })?;
    let parent = descend(doc, &steps, false).ok_or_else(|| {
        invalid(format!("`{}` has no table to remove from", key.path), Some(key.path.clone()))
    })?;
    let leftover = parent.remove(&leaf);
    // The key was the table's last; its comments belong at the table's end.
    if let Some(prefix) = leftover
        && let Some(Container::Table(table)) = descend(doc, &steps, false)
    {
        keep_suffix(table, &prefix);
    }
    Ok(())
}

/// One step into the document.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    Key(String),
    Account(String),
    Org(String),
    Project(String),
    Slack(String),
}

/// Where a leaf sits: the steps to its parent and the leaf's own key.
///
/// **The row's own instance names are tried first, then the path's own
/// split.** `group` holds the names the row was built from, but `split_row`
/// cannot tell a name from a key segment: projects `api` and `api.handoff`
/// both match the row `orgs.Acme.projects.api.handoff.enabled`, and its
/// longest-name rule picks the sibling. So a group split is used only when
/// it reassembles the row's path exactly, and the fallback reads the path
/// against the pattern's literal segments.
fn locate(key: &SettingsKey) -> Option<(Vec<Step>, String)> {
    let parts = parts_of(&key.pattern)?;
    if let Some(found) = locate_from_group(key, &parts) {
        return Some(found);
    }
    locate_from_path(key, &parts)
}

/// The split from the row's `group`, accepted only when it rebuilds the row's
/// own path.
fn locate_from_group(key: &SettingsKey, parts: &[Part]) -> Option<(Vec<Step>, String)> {
    // `group` also carries a table name for the areas whose rows sit under
    // one (`slack[].token` groups as `["slack", workspace]`, `server.port`
    // as `["server"]`), so the names a wildcard takes are its LAST entries.
    let consuming = parts
        .iter()
        .take(parts.len().saturating_sub(1))
        .filter(|part| matches!(part, Part::Array(_) | Part::Wildcard))
        .count();
    let start = key.group.len().checked_sub(consuming)?;
    let names: Vec<String> = key.group[start..].to_vec();
    let (steps, leaf, rebuilt) = build(parts, &names, &key.leaf)?;
    (rebuilt == key.path).then_some((steps, leaf))
}

/// The split read off the row's path: each wildcard takes the shortest name
/// that lets the rest of the pattern match, so the pattern's literal
/// segments anchor it.
fn locate_from_path(key: &SettingsKey, parts: &[Part]) -> Option<(Vec<Step>, String)> {
    let mut names = Vec::new();
    if !match_path(parts, &key.path, &mut names) {
        return None;
    }
    let (steps, leaf, rebuilt) = build(parts, &names, &key.leaf)?;
    (rebuilt == key.path).then_some((steps, leaf))
}

/// Turn one set of instance names into steps, and rebuild the path they
/// should produce.
fn build(parts: &[Part], names: &[String], leaf_hint: &str) -> Option<(Vec<Step>, String, String)> {
    let last = parts.last()?;
    let leaf = match last {
        Part::Wildcard => leaf_hint.to_owned(),
        Part::Literal(value) | Part::Array(value) => value.clone(),
    };
    let mut next = names.iter();
    let mut steps = Vec::new();
    let mut rebuilt = String::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            rebuilt.push('.');
        }
        match part {
            Part::Literal(value) => {
                rebuilt.push_str(value);
                // The last literal is the leaf itself, which `build` returns.
                if index + 1 < parts.len() {
                    steps.push(Step::Key(value.clone()));
                }
            }
            Part::Array(table) => {
                rebuilt.push_str(table);
                if index + 1 == parts.len() {
                    continue;
                }
                rebuilt.push('.');
                let name = next.next()?;
                rebuilt.push_str(name);
                steps.push(array_step(table, name)?);
            }
            Part::Wildcard => {
                if index + 1 == parts.len() {
                    rebuilt.push_str(&leaf);
                } else {
                    let name = next.next()?;
                    rebuilt.push_str(name);
                    steps.push(Step::Key(name.clone()));
                }
            }
        }
    }
    if next.next().is_some() {
        return None;
    }
    Some((steps, leaf, rebuilt))
}

fn array_step(table: &str, name: &str) -> Option<Step> {
    Some(match table {
        "accounts" => Step::Account(name.to_owned()),
        "orgs" => Step::Org(name.to_owned()),
        "projects" => Step::Project(name.to_owned()),
        "slack" => Step::Slack(name.to_owned()),
        _ => return None,
    })
}

/// Whether `path` fills `pattern`, and the instance names it took. The
/// catalogue's own matcher, so a key the config does not set can still be
/// resolved back to the pattern that would write it.
pub(crate) fn match_pattern(pattern: &str, path: &str) -> Option<Vec<String>> {
    let parts = parts_of(pattern)?;
    let mut names = Vec::new();
    match_path(&parts, path, &mut names).then_some(names)
}

/// The leaf a path names under a pattern whose last segment is a wildcard:
/// everything left after the pattern's earlier segments. A leaf that itself
/// contains dots - a model name in `model_slugs.<name>` - stays whole, which
/// a last-segment split would cut.
pub(crate) fn leaf_of(pattern: &str, path: &str) -> Option<String> {
    let parts = parts_of(pattern)?;
    let names = match_pattern(pattern, path)?;
    let (last, head) = parts.split_last()?;
    if !matches!(last, Part::Wildcard) {
        return None;
    }
    let mut names = names.into_iter();
    let mut prefix = String::new();
    for (index, part) in head.iter().enumerate() {
        if index > 0 {
            prefix.push('.');
        }
        match part {
            Part::Literal(value) => prefix.push_str(value),
            Part::Array(table) => {
                prefix.push_str(table);
                prefix.push('.');
                prefix.push_str(&names.next()?);
            }
            Part::Wildcard => prefix.push_str(&names.next()?),
        }
    }
    path.strip_prefix(&prefix)?.strip_prefix('.').map(str::to_owned)
}

/// Match a pattern against a display path, shortest wildcard names first, and
/// collect the instance names in wildcard order.
fn match_path(parts: &[Part], path: &str, names: &mut Vec<String>) -> bool {
    let Some((part, rest)) = parts.split_first() else {
        return path.is_empty();
    };
    match part {
        Part::Literal(value) => {
            if rest.is_empty() {
                return path == value;
            }
            path.strip_prefix(value)
                .and_then(|tail| tail.strip_prefix('.'))
                .is_some_and(|tail| match_path(rest, tail, names))
        }
        Part::Array(table) => {
            if rest.is_empty() {
                return path == table;
            }
            let Some(tail) = path.strip_prefix(table).and_then(|tail| tail.strip_prefix('.'))
            else {
                return false;
            };
            split_then(tail, names, rest)
        }
        // A trailing wildcard is the leaf, which `build` takes from the row;
        // the rebuilt path is what checks it.
        Part::Wildcard => rest.is_empty() || split_then(path, names, rest),
    }
}

/// Try each dot boundary of `path` as a wildcard name, shortest first, and
/// keep the name only when the rest of the pattern matches.
fn split_then(path: &str, names: &mut Vec<String>, rest: &[Part]) -> bool {
    for (at, ch) in path.char_indices() {
        if ch != '.' || at == 0 {
            continue;
        }
        names.push(path[..at].to_owned());
        if match_path(rest, &path[at + 1..], names) {
            return true;
        }
        names.pop();
    }
    false
}

#[derive(Clone, Debug)]
enum Part {
    Literal(String),
    /// `name[]`: the table's name and one wildcard for the instance.
    Array(String),
    Wildcard,
}

fn parts_of(pattern: &str) -> Option<Vec<Part>> {
    let mut parts = Vec::new();
    for segment in pattern.split('.') {
        if segment.is_empty() {
            return None;
        }
        if segment == "*" {
            parts.push(Part::Wildcard);
        } else if let Some(name) = segment.strip_suffix("[]") {
            parts.push(Part::Array(name.to_owned()));
        } else {
            parts.push(Part::Literal(segment.to_owned()));
        }
    }
    (!parts.is_empty()).then_some(parts)
}

/// The container a leaf's parent is: a table, or an inline table
/// (`model_slugs = { ... }`).
enum Container<'a> {
    Table(&'a mut Table),
    Inline(&'a mut InlineTable),
}

impl Container<'_> {
    fn set(self, key: &str, value: Value) {
        match self {
            Self::Table(table) => match table.get_mut(key) {
                Some(item) => set_item_value(item, value),
                None => {
                    table.insert(key, Item::Value(value));
                }
            },
            Self::Inline(table) => match table.get_mut(key) {
                Some(existing) => {
                    let decor = existing.decor().clone();
                    let mut value = value;
                    *value.decor_mut() = decor;
                    *existing = value;
                }
                None => {
                    table.insert(key, value);
                }
            },
        }
    }

    /// Remove a key, moving its comments onto the next key in the table.
    /// When there is no next key the comments are handed back, because
    /// whether the table's own suffix renders depends on the table: an
    /// implicit `[models]` parent never renders one.
    fn remove(self, key: &str) -> Option<String> {
        match self {
            Self::Table(table) => {
                // **A key's comments live in its decor prefix**, so removing
                // the key must move them rather than delete them: onto the
                // key that follows it, or the table's own trailing text when
                // it was the last one.
                let next = next_key_after(table, key);
                // Read the leading text before the removal: a comment above
                // a key lives on the key's own leaf decor, one above a
                // sub-table's header on the table's own decor, and a trailing
                // one on the value's suffix.
                let prefix = table.get_key_value(key).map(|(held, item)| {
                    let mut text = String::new();
                    if let Item::Table(inner) = item
                        && let Some(raw) = inner.decor().prefix().and_then(|raw| raw.as_str())
                    {
                        text.push_str(raw);
                    }
                    text.push_str(&key_text(held));
                    let suffix = item_suffix(item);
                    if !suffix.trim().is_empty() {
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        text.push_str(suffix.trim_start());
                        if !text.ends_with('\n') {
                            text.push('\n');
                        }
                    }
                    text
                });
                let removed = table.remove(key);
                let prefix = prefix?;
                if removed.is_none() || prefix.trim().is_empty() {
                    return None;
                }
                if let Some((mut next, _)) = next.and_then(|next| table.get_key_value_mut(&next)) {
                    let existing = next
                        .leaf_decor()
                        .prefix()
                        .and_then(|raw| raw.as_str())
                        .map(str::to_owned)
                        .unwrap_or_default();
                    next.leaf_decor_mut().set_prefix(format!("{prefix}{existing}"));
                    return None;
                }
                Some(prefix)
            }
            Self::Inline(table) => {
                table.remove(key);
                None
            }
        }
    }
}

/// The key after `key` in the table's own order, before it is removed.
fn next_key_after(table: &Table, key: &str) -> Option<String> {
    let mut seen = false;
    for (candidate, _) in table {
        if seen {
            return Some(candidate.to_owned());
        }
        if candidate == key {
            seen = true;
        }
    }
    None
}

/// The comments and whitespace a table entry's key carries before it.
fn key_text(key: &toml_edit::Key) -> String {
    key.leaf_decor().prefix().and_then(|raw| raw.as_str()).map(str::to_owned).unwrap_or_default()
}

/// The trailing comment a value carries on its own line.
fn item_suffix(item: &Item) -> String {
    match item {
        Item::Value(value) => value
            .decor()
            .suffix()
            .and_then(|raw| raw.as_str())
            .map(str::to_owned)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Append text to a table's own trailing decor.
fn keep_suffix(table: &mut Table, prefix: &str) {
    let existing =
        table.decor().suffix().and_then(|raw| raw.as_str()).map(str::to_owned).unwrap_or_default();
    table.decor_mut().set_suffix(format!("{existing}{prefix}"));
}

fn set_item_value(item: &mut Item, value: Value) {
    match item {
        Item::Value(existing) => {
            let decor = existing.decor().clone();
            let mut value = value;
            *value.decor_mut() = decor;
            *existing = value;
        }
        _ => *item = Item::Value(value),
    }
}

fn descend<'a>(doc: &'a mut DocumentMut, steps: &[Step], create: bool) -> Option<Container<'a>> {
    descend_from(Container::Table(doc.as_table_mut()), steps, create)
}

fn descend_from<'a>(
    container: Container<'a>,
    steps: &[Step],
    create: bool,
) -> Option<Container<'a>> {
    let Some((step, rest)) = steps.split_first() else { return Some(container) };
    let next: Container<'a> = match step {
        Step::Key(key) => match container {
            Container::Table(table) => {
                if create && table.get(key).is_none() {
                    table.insert(key, Item::Table(Table::new()));
                }
                match table.get_mut(key)? {
                    Item::Table(table) => Container::Table(table),
                    Item::Value(Value::InlineTable(table)) => Container::Inline(table),
                    _ => return None,
                }
            }
            Container::Inline(_) => return None,
        },
        Step::Account(name) => {
            let Container::Table(root) = container else { return None };
            let array = root.get_mut("accounts")?.as_array_of_tables_mut()?;
            let index = array
                .iter()
                .position(|table| table.get("display_name").and_then(Item::as_str) == Some(name))?;
            Container::Table(array.get_mut(index)?)
        }
        Step::Org(name) => {
            let Container::Table(root) = container else { return None };
            let array = root.get_mut("orgs")?.as_array_of_tables_mut()?;
            let index = array
                .iter()
                .position(|table| table.get("name").and_then(Item::as_str) == Some(name))?;
            Container::Table(array.get_mut(index)?)
        }
        Step::Slack(name) => {
            let Container::Table(root) = container else { return None };
            let array = root.get_mut("slack")?.as_array_of_tables_mut()?;
            let index = array
                .iter()
                .position(|table| table.get("workspace").and_then(Item::as_str) == Some(name))?;
            Container::Table(array.get_mut(index)?)
        }
        Step::Project(name) => {
            let Container::Table(org) = container else { return None };
            let array = org.get_mut("projects")?.as_array_of_tables_mut()?;
            let index = array
                .iter()
                .position(|table| table.get("name").and_then(Item::as_str) == Some(name))?;
            Container::Table(array.get_mut(index)?)
        }
    };
    descend_from(next, rest, create)
}

/// Validate one value against a key's edit spec without applying it, so a
/// tool can refuse a wrong type before it asks the reader anything.
pub(crate) fn validate(
    value: &serde_json::Value,
    edit: &SettingsEdit,
    path: &str,
) -> Result<(), WriteError> {
    to_toml(value, edit.kind, &edit.allowed, path).map(|_| ())
}

/// Convert a JSON value to the TOML shape its edit kind names.
fn to_toml(
    value: &serde_json::Value,
    kind: EditKind,
    allowed: &[String],
    path: &str,
) -> Result<Value, WriteError> {
    let bad = |what: &str| invalid(format!("`{path}` wants {what}"), Some(path.to_owned()));
    match kind {
        EditKind::String => {
            let value = value.as_str().ok_or_else(|| bad("a string"))?;
            Ok(Value::from(value.to_owned()))
        }
        EditKind::Enum => {
            let value = value.as_str().ok_or_else(|| bad("one of its names"))?;
            if !allowed.iter().any(|name| name == value) {
                return Err(invalid(
                    format!("`{path}` accepts {}; `{value}` is not one", allowed.join(", ")),
                    Some(path.to_owned()),
                ));
            }
            Ok(Value::from(value.to_owned()))
        }
        EditKind::Number => {
            if let Some(number) = value.as_i64() {
                Ok(Value::from(number))
            } else if let Some(number) = value.as_u64() {
                i64::try_from(number).map(Value::from).map_err(|_| wants_whole_number_range(path))
            } else {
                Err(wants_whole_number(path, value))
            }
        }
        EditKind::Bool => {
            let value = value.as_bool().ok_or_else(|| bad("true or false"))?;
            Ok(Value::from(value))
        }
        EditKind::List => {
            let items = value.as_array().ok_or_else(|| bad("a list"))?;
            let mut array = Array::new();
            for item in items {
                let text = item.as_str().ok_or_else(|| bad("a list of strings"))?;
                array.push(Value::from(text.to_owned()));
            }
            Ok(Value::Array(array))
        }
    }
}

/// The refusal for a value where a whole JSON number is required, naming the
/// JSON kind the caller sent and a fixed example to send instead: a caller
/// that sent `"13"` otherwise has nothing to correct. One sentence serves key
/// edits and entry fields alike, so the same field does not teach two
/// vocabularies.
fn wants_whole_number(path: &str, sent: &serde_json::Value) -> WriteError {
    /// Two to the sixty-third: `i64::MAX` is one below it, so a cast at or
    /// above it is out of range, while `i64::MIN` at the negative one is in.
    const I64_LIMIT: f64 = 9_223_372_036_854_775_808.0;
    let instead = match sent {
        serde_json::Value::String(_) => "not as a string such as `\"13\"`",
        serde_json::Value::Number(number) => {
            // serde_json parses an integer outside u64/i64 as an f64, so a
            // float with no fraction is either the decimal spelling of a whole
            // number or one too large for the field; only the former is a
            // shape problem, and the range failure names its bound instead.
            let Some(value) = number.as_f64() else {
                return wants_whole_number_range(path);
            };
            if value.fract() != 0.0 {
                "not as a decimal such as `13.5`"
            } else if value >= I64_LIMIT || value <= -I64_LIMIT {
                // A float at (or rounded onto) either bound cannot be told
                // apart from the out-of-range literal that rounds to it, so
                // the interval is named without claiming the sent value is
                // outside it.
                return wants_whole_number_interval(path);
            } else {
                "not in the decimal form `13.0`; write it as `13`"
            }
        }
        serde_json::Value::Bool(_) => "not as `true` or `false`",
        serde_json::Value::Array(_) => "not as a list",
        serde_json::Value::Object(_) => "not as an object",
        serde_json::Value::Null => "not as null",
    };
    invalid(
        format!("`{path}` wants a whole number: send it as a JSON number such as `13`, {instead}"),
        Some(path.to_owned()),
    )
}

/// The refusal for an integer too large for the field: the JSON type is right
/// and only the range is not, so the sentence names the interval instead of
/// misdescribing the caller's value.
fn wants_whole_number_range(path: &str) -> WriteError {
    invalid(
        format!(
            "`{path}` wants a whole number between -9223372036854775808 and 9223372036854775807: \
             the value sent is out of that range"
        ),
        Some(path.to_owned()),
    )
}

/// The same interval for a float-form value at a bound, where the sent value
/// may itself be legal (the float spelling of `i64::MIN`), so the sentence
/// asks for an integer in the interval without calling the value out of range.
fn wants_whole_number_interval(path: &str) -> WriteError {
    invalid(
        format!(
            "`{path}` wants a whole number between -9223372036854775808 and 9223372036854775807: \
             write it as an integer in that range"
        ),
        Some(path.to_owned()),
    )
}

#[cfg(test)]
mod tests {
    use forge_primitives::settings::{SettingsDocument, SettingsEditOp, SettingsEditRequest};

    use super::*;

    /// A config with comments, two accounts, an org and its projects, and a
    /// model table, so an edit can be read against the text around it.
    const FIXTURE: &str = r#"# forge.toml - the fixture
[server]
# the socket's port
port = 8790  # a hand-written comment
bind = "127.0.0.1"

[models."deepseek-v4.1-flash"]
auto_compact_window = 983040

# the first account
[[accounts]]
display_name = "One"
provider = "anthropic"
token = "one-token"
models = ["deepseek-v4.1-flash"]
model_slugs = { "deepseek-v4.1-flash" = "deepseek/deepseek-v4.1-flash" }

[accounts.env]
FLAG = "1"

# the second account
[[accounts]]
display_name = "Two"
provider = "anthropic"
token = "two-token"
models = ["deepseek-v4.1-flash"]

[[orgs]]
name = "Acme.Corp"
accounts = ["One"]

[[orgs.projects]]
name = "api.v2"
path = "/tmp/api.v2"
model = "deepseek-v4.1-flash"
permission_mode = "auto"

[orgs.projects.env]
SECRET = "s"

[[orgs.projects]]
name = "site"
path = "/tmp/site"
model = "deepseek-v4.1-flash"

[[slack]]
workspace = "Work"
token = "xoxp-example"
"#;

    fn document(raw: &str) -> SettingsDocument {
        let config =
            crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), raw)
                .expect("the fixture loads");
        crate::settings::document(&config)
    }

    fn key(document: &SettingsDocument, path: &str) -> (String, String) {
        let found = document
            .areas
            .iter()
            .flat_map(|area| &area.keys)
            .find(|key| key.path == path)
            .unwrap_or_else(|| panic!("{path} has no row"));
        (found.pattern.clone(), found.path.clone())
    }

    fn set_edit(
        document: &SettingsDocument,
        path: &str,
        value: serde_json::Value,
    ) -> SettingsEditRequest {
        let (pattern, key_path) = key(document, path);
        let area = document
            .areas
            .iter()
            .find(|area| area.keys.iter().any(|key| key.path == path))
            .map(|area| area.id.clone())
            .expect("the key has an area");
        SettingsEditRequest { area, key_path, pattern, op: SettingsEditOp::Set, value: Some(value) }
    }

    /// An edit for a key the config does not carry yet: the caller states
    /// the catalogue pattern, which is what `settings__set` resolves.
    fn creation_edit(path: &str, pattern: &str, value: serde_json::Value) -> SettingsEditRequest {
        SettingsEditRequest {
            area: "accounts".to_owned(),
            key_path: path.to_owned(),
            pattern: pattern.to_owned(),
            op: SettingsEditOp::Set,
            value: Some(value),
        }
    }

    /// A remove edit for one declared account's whole entry.
    fn remove_edit(path: &str) -> SettingsEditRequest {
        SettingsEditRequest {
            area: "accounts".to_owned(),
            key_path: path.to_owned(),
            pattern: String::new(),
            op: SettingsEditOp::Remove,
            value: None,
        }
    }

    /// The key's value is replaced, and every comment and every line that
    /// did not change stays exactly where it was.
    #[test]
    fn a_set_preserves_the_comments_and_the_order() {
        let raw = FIXTURE;
        let document = document(raw);
        let edit = set_edit(&document, "server.port", serde_json::json!(8791));
        let out = apply(raw, &[edit], &document).expect("the edit applies");
        assert!(out.contains("# forge.toml - the fixture"), "the top comment stayed: {out}");
        assert!(out.contains("# the socket's port"), "the key's comment stayed: {out}");
        assert!(out.contains("# a hand-written comment"), "the inline comment stayed: {out}");
        assert!(out.contains("port = 8791"), "the value moved: {out}");
        assert!(
            out.find("[server]") < out.find("[[accounts]]"),
            "the tables kept their order: {out}",
        );
    }

    /// A value of the wrong shape is refused before anything else is tried,
    /// and the refusal says which JSON type the key expects and the value to
    /// send instead, so a caller that sent `"13"` has something to change on
    /// the retry.
    #[test]
    fn a_string_is_refused_for_a_number() {
        let document = document(FIXTURE);
        let edit = set_edit(&document, "server.port", serde_json::json!("not a number"));
        let error = apply(FIXTURE, &[edit], &document).expect_err("a string is not a port");
        assert_eq!(
            error.message,
            "`server.port` wants a whole number: send it as a JSON number such as `13`, not as \
             a string such as `\"13\"`",
        );
        assert_eq!(error.key_path.as_deref(), Some("server.port"));
    }

    /// A decimal is refused with a sentence naming the decimal: the caller
    /// sent a JSON number, so telling it "not as a string" would describe an
    /// input it did not send.
    #[test]
    fn a_decimal_is_refused_for_a_number() {
        let document = document(FIXTURE);
        let edit = set_edit(&document, "server.port", serde_json::json!(13.5));
        let error = apply(FIXTURE, &[edit], &document).expect_err("a decimal is not a port");
        assert_eq!(
            error.message,
            "`server.port` wants a whole number: send it as a JSON number such as `13`, not as \
             a decimal such as `13.5`",
        );
    }

    /// The float spelling of a whole number is refused too, and the sentence
    /// says to write it without the decimal point rather than calling it a
    /// string.
    #[test]
    fn a_float_form_whole_number_names_the_decimal_form() {
        let document = document(FIXTURE);
        let edit = set_edit(&document, "server.port", serde_json::json!(13.0));
        let error = apply(FIXTURE, &[edit], &document).expect_err("a float is not a port");
        assert_eq!(
            error.message,
            "`server.port` wants a whole number: send it as a JSON number such as `13`, not in \
             the decimal form `13.0`; write it as `13`",
        );
    }

    /// An integer outside the accepted range names the bound: the JSON type
    /// is right and only the range is not.
    #[test]
    fn an_out_of_range_integer_names_the_bound() {
        let document = document(FIXTURE);
        let edit =
            set_edit(&document, "server.port", serde_json::json!(18_446_744_073_709_551_615u64));
        let error = apply(FIXTURE, &[edit], &document).expect_err("u64::MAX is not a port");
        assert_eq!(
            error.message,
            "`server.port` wants a whole number between -9223372036854775808 and \
             9223372036854775807: the value sent is out of that range",
        );
    }

    /// An integer beyond i64 either way is parsed by serde_json as an f64; it
    /// must name the interval, not call the caller's integer a decimal.
    #[test]
    fn an_integer_beyond_i64_in_float_form_names_the_interval() {
        let document = document(FIXTURE);
        for literal in ["20000000000000000000", "-20000000000000000000"] {
            let value: serde_json::Value =
                serde_json::from_str(literal).expect("a JSON integer literal");
            let edit = set_edit(&document, "server.port", value);
            let error = apply(FIXTURE, &[edit], &document).expect_err("out of range is no port");
            assert_eq!(
                error.message,
                "`server.port` wants a whole number between -9223372036854775808 and \
                 9223372036854775807: write it as an integer in that range",
                "{literal}",
            );
        }
    }

    /// **A batch naming one key twice is refused whole.** Two edits for one
    /// path have no defined winner, and the second would silently undo the
    /// first while the save still reported a change.
    #[test]
    fn a_batch_naming_one_key_twice_is_refused() {
        let document = document(FIXTURE);
        let first = set_edit(&document, "server.port", serde_json::json!(8791));
        let second = set_edit(&document, "server.port", serde_json::json!(8792));

        let error =
            apply(FIXTURE, &[first, second], &document).expect_err("the duplicate is refused");

        assert!(error.message.contains("server.port"), "{}", error.message);
        assert!(error.message.contains("twice"), "{}", error.message);
        assert_eq!(error.key_path.as_deref(), Some("server.port"));
    }

    /// A project whose org and name carry dots is found by its pattern, not
    /// by splitting the display path on every dot.
    #[test]
    fn a_dotted_project_name_is_located_by_its_pattern() {
        let document = document(FIXTURE);
        let edit = set_edit(
            &document,
            "orgs.Acme.Corp.projects.api.v2.model",
            serde_json::json!("deepseek-v4.1-flash"),
        );
        let out = apply(FIXTURE, &[edit], &document).expect("the dotted project applies");
        assert!(out.contains("[[orgs.projects]]\nname = \"api.v2\""), "{out}");
        assert!(out.contains("model = \"deepseek-v4.1-flash\""), "{out}");
    }

    /// An inline table's entry is rewritten in place.
    #[test]
    fn an_inline_table_entry_is_set() {
        let document = document(FIXTURE);
        let edit = set_edit(
            &document,
            "accounts.One.model_slugs.deepseek-v4.1-flash",
            serde_json::json!("other/flash"),
        );
        let out = apply(FIXTURE, &[edit], &document).expect("the slug applies");
        assert!(out.contains("\"other/flash\""), "the slug moved: {out}");
        assert!(out.contains("display_name = \"One\""), "the account stayed: {out}");
    }

    /// An optional key cleared by `settings__unset` is gone, and its
    /// neighbours are untouched.
    #[test]
    fn a_leaf_removal_takes_only_that_key() {
        let document = document(FIXTURE);
        let (pattern, key_path) = key(&document, "accounts.One.env.FLAG");
        let edit = SettingsEditRequest {
            area: "accounts".to_owned(),
            key_path,
            pattern,
            op: SettingsEditOp::Set,
            value: None,
        };
        let out = apply(FIXTURE, &[edit], &document).expect("the removal applies");
        assert!(!out.contains("FLAG = \"1\""), "the key went: {out}");
        assert!(out.contains("[accounts.env]"), "the empty table stays: {out}");
    }

    /// A Slack workspace's pump token changes in place.
    #[test]
    fn a_slack_token_is_set() {
        let document = document(FIXTURE);
        let edit = set_edit(&document, "slack.Work.token", serde_json::json!("xoxp-new"));
        let out = apply(FIXTURE, &[edit], &document).expect("the token applies");
        assert!(out.contains("xoxp-new"), "{out}");
        assert!(out.contains("workspace = \"Work\""), "{out}");
    }

    /// **A removal keeps the comments above the key.** The port carries a
    /// hand-written note; removing the key must move the note, not delete it.
    #[test]
    fn a_key_removal_keeps_its_comments() {
        let document = document(FIXTURE);
        let (pattern, key_path) = key(&document, "server.port");
        let edit = SettingsEditRequest {
            area: "server".to_owned(),
            key_path,
            pattern,
            op: SettingsEditOp::Set,
            value: None,
        };
        let out = apply(FIXTURE, &[edit], &document).expect("the key removes");
        assert!(!out.contains("port = 8790"), "the key is gone: {out}");
        assert!(out.contains("# the socket's port"), "the note above it stayed: {out}");
    }

    /// **A table's last key takes its comment to the table's end.** Removing
    /// it has no following key to carry the note.
    #[test]
    fn a_last_key_removal_keeps_its_comments() {
        let raw =
            FIXTURE.replace("bind = \"127.0.0.1\"", "# the bind address\nbind = \"127.0.0.1\"");
        let document = document(&raw);
        let (pattern, key_path) = key(&document, "server.bind");
        let edit = SettingsEditRequest {
            area: "server".to_owned(),
            key_path,
            pattern,
            op: SettingsEditOp::Set,
            value: None,
        };
        let out = apply(&raw, &[edit], &document).expect("the key removes");
        assert!(!out.contains("bind = "), "the key is gone: {out}");
        assert!(out.contains("# the bind address"), "its note stayed: {out}");
    }

    /// **A CRLF config keeps its line endings.** toml_edit renders `\n`; the
    /// writer must hand back the file's own style.
    #[test]
    fn a_crlf_file_keeps_its_line_endings() {
        let raw = FIXTURE.replace('\n', "\r\n");
        let document = document(&raw);
        let edit = set_edit(&document, "server.port", serde_json::json!(8791));
        let out = apply(&raw, &[edit], &document).expect("the edit applies");
        assert!(out.contains("\r\n"), "still CRLF: {out:?}");
        assert!(!out.replace("\r\n", "").contains('\n'), "no bare LF was introduced: {out:?}");
    }

    /// **A sibling whose name continues the path is not the target.**
    /// Projects `api` and `api.handoff` both match the row for `api`'s own
    /// handoff table, and the row's group names the longer one.
    #[test]
    fn a_sibling_named_like_the_next_segment_is_not_the_target() {
        let raw = r#"
[models."m"]
auto_compact_window = 1

[[accounts]]
display_name = "One"
provider = "anthropic"
token = "t"
models = ["m"]

[[orgs]]
name = "Acme"
accounts = ["One"]

[[orgs.projects]]
name = "api"
path = "/tmp/api"
model = "m"

[orgs.projects.handoff]
enabled = true

[[orgs.projects]]
name = "api.handoff"
path = "/tmp/api.handoff"
model = "m"

[orgs.projects.handoff]
enabled = true
"#;
        let document = document(raw);
        let edit =
            set_edit(&document, "orgs.Acme.projects.api.handoff.enabled", serde_json::json!(false));
        let out = apply(raw, &[edit], &document).expect("the edit applies");
        // **The false is `api`'s**, not merely one of the two: the sibling's
        // table must still read true.
        let mut blocks = out.split("[[orgs.projects]]");
        blocks.next();
        let api_block = blocks.next().unwrap_or_default();
        let sibling_block = blocks.next().unwrap_or_default();
        assert!(api_block.contains("name = \"api\""), "the first block is api: {out}");
        assert!(api_block.contains("enabled = false"), "api's table took the set: {out}");
        assert!(
            sibling_block.contains("name = \"api.handoff\""),
            "the second is the sibling: {out}"
        );
        assert!(sibling_block.contains("enabled = true"), "the sibling kept its value: {out}");
    }

    /// **An LF file stays LF when a multi-line string carries a CRLF.** The
    /// string's newline is content; the layout is the file's first newline.
    #[test]
    fn an_lf_file_keeps_lf_when_a_string_contains_crlf() {
        let raw = "[server]\nport = 8790\nnote = \"\"\"one\r\ntwo\"\"\"\n";
        let document = document(FIXTURE);
        let edit = set_edit(&document, "server.port", serde_json::json!(8791));
        let out = apply(raw, &[edit], &document).expect("the edit applies");
        assert!(out.contains("one\r\ntwo"), "the string's own CRLF stayed: {out:?}");
        assert!(!out.contains("\r\nport"), "the layout stayed LF: {out:?}");
    }

    /// **A rename and an edit of the same entry share one batch.** The edit
    /// is located by the pre-edit name, so the rename is applied after it
    /// whatever order the batch arrived in, for a project, a Slack workspace
    /// and an org with its project.
    #[test]
    fn renames_and_edits_of_pre_edit_names_apply_together() {
        let document = document(FIXTURE);
        let cases: [(&str, Vec<SettingsEditRequest>, &[&str]); 3] = [
            (
                "project rename and edit",
                vec![
                    set_edit(
                        &document,
                        "orgs.Acme.Corp.projects.api.v2.name",
                        serde_json::json!("api.v3"),
                    ),
                    set_edit(
                        &document,
                        "orgs.Acme.Corp.projects.api.v2.max_threads",
                        serde_json::json!(4),
                    ),
                ],
                &["name = \"api.v3\"", "max_threads = 4"],
            ),
            (
                "slack rename and token edit",
                vec![
                    set_edit(&document, "slack.Work.token", serde_json::json!("xoxp-new")),
                    set_edit(&document, "slack.Work.workspace", serde_json::json!("Home")),
                ],
                &["workspace = \"Home\"", "xoxp-new"],
            ),
            (
                "org and project renames",
                vec![
                    set_edit(&document, "orgs.Acme.Corp.name", serde_json::json!("Acme.Labs")),
                    set_edit(
                        &document,
                        "orgs.Acme.Corp.projects.api.v2.name",
                        serde_json::json!("api.v3"),
                    ),
                ],
                &["name = \"Acme.Labs\"", "name = \"api.v3\""],
            ),
        ];

        for (name, edits, expected) in cases {
            let out = apply(FIXTURE, &edits, &document).expect("both apply");
            for needle in expected {
                assert!(out.contains(needle), "{name}: missing {needle:?}: {out}");
            }
        }
    }

    /// **A dotted org's project is located by the row's own names.** A path
    /// cut would take the org's inner `.projects.` for the real one and read
    /// the project as the rest of the name.
    #[test]
    fn an_edit_to_a_project_under_a_dotted_org_applies() {
        let raw = FIXTURE.replace("name = \"Acme.Corp\"", "name = \"Acme.projects.Team\"");
        let document = document(&raw);
        let edit = set_edit(
            &document,
            "orgs.Acme.projects.Team.projects.api.v2.permission_mode",
            serde_json::json!("plan"),
        );
        let out = apply(&raw, &[edit], &document).expect("the dotted org's project applies");
        assert!(out.contains("permission_mode = \"plan\""), "{out}");
    }

    /// **A CRLF file keeps its endings inside a multi-line string too,**
    /// where the newline is content rather than layout.
    #[test]
    fn a_crlf_multi_line_string_keeps_its_line_endings() {
        let raw = "[server]\r\nport = 8790\r\nnote = \"\"\"one\r\ntwo\"\"\"\r\n";
        let document = document(FIXTURE);
        let edit = set_edit(&document, "server.port", serde_json::json!(8791));
        let out = apply(raw, &[edit], &document).expect("the edit applies");
        assert!(out.contains("one\r\ntwo"), "the string kept its own newline: {out:?}");
        assert!(!out.replace("\r\n", "").contains('\n'), "no bare LF was introduced: {out:?}");
    }

    /// **A creation batch appends the account's table.** The display_name
    /// edit names an account the file does not carry, so the writer adds
    /// `[[accounts]]` and the remaining edits fill it; the rendered block
    /// and the loader both agree on the result.
    #[test]
    fn a_creation_batch_appends_the_account_block() {
        let document = document(FIXTURE);
        let edits = vec![
            creation_edit(
                "accounts.New.display_name",
                "accounts[].display_name",
                serde_json::json!("New"),
            ),
            creation_edit(
                "accounts.New.provider",
                "accounts[].provider",
                serde_json::json!("anthropic"),
            ),
            creation_edit("accounts.New.token", "accounts[].token", serde_json::json!("sk-new")),
            creation_edit(
                "accounts.New.models",
                "accounts[].models",
                serde_json::json!(["deepseek-v4.1-flash"]),
            ),
            creation_edit(
                "accounts.New.base_url",
                "accounts[].base_url",
                serde_json::json!("http://127.0.0.1:4010"),
            ),
            creation_edit(
                "accounts.New.model_slugs.deepseek-v4.1-flash",
                "accounts[].model_slugs.*",
                serde_json::json!("vendor/flash"),
            ),
        ];

        let out = apply(FIXTURE, &edits, &document).expect("the creation applies");

        assert!(
            out.contains(
                "[[accounts]]\ndisplay_name = \"New\"\nprovider = \"anthropic\"\ntoken = \
                 \"sk-new\"\nmodels = [\"deepseek-v4.1-flash\"]\nbase_url = \
                 \"http://127.0.0.1:4010\"\n"
            ),
            "the new account's block reads as a block: {out}",
        );
        assert!(out.contains("[accounts.model_slugs]"), "the slug table sits under it: {out}");
        assert!(out.contains("\"vendor/flash\""), "the slug landed: {out}");
        // The existing account and its comments are untouched.
        assert!(out.contains("display_name = \"One\""), "{out}");
        assert!(out.contains("# the second account"), "{out}");

        let loaded =
            crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &out)
                .expect("the created account loads");
        let created = loaded
            .accounts
            .iter()
            .find(|account| account.display_name == "New")
            .expect("the account is in the config");
        assert_eq!(created.models, vec!["deepseek-v4.1-flash".to_owned()]);
        assert_eq!(
            created.model_slugs.get("deepseek-v4.1-flash").map(String::as_str),
            Some("vendor/flash")
        );
    }

    /// **The model provider table writes through the generic writer.** All
    /// five keys are a nested table of a new shape, and the file the writer
    /// produces loads back with every key read - each leaf round-trips on
    /// its own, not only the list keys.
    #[test]
    fn a_model_provider_table_writes_and_reloads() {
        let document = document(FIXTURE);
        let set: Vec<SettingsEditRequest> = [
            ("sort", serde_json::json!("price")),
            ("order", serde_json::json!(["deepinfra"])),
            ("quantizations", serde_json::json!(["fp8"])),
            ("allow_fallbacks", serde_json::json!(false)),
            ("require_parameters", serde_json::json!(true)),
        ]
        .into_iter()
        .map(|(leaf, value)| SettingsEditRequest {
            area: "models".to_owned(),
            key_path: format!("models.deepseek-v4.1-flash.provider.{leaf}"),
            pattern: format!("models.*.provider.{leaf}"),
            op: SettingsEditOp::Set,
            value: Some(value),
        })
        .collect();
        let out = apply(FIXTURE, &set, &document).expect("the provider edits apply");

        assert!(out.contains("[models.\"deepseek-v4.1-flash\".provider]"), "{out}");
        assert!(out.contains("quantizations = [\"fp8\"]"), "{out}");
        assert!(out.contains("# the first account"), "the account's note stays: {out}");

        let loaded =
            crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &out)
                .expect("the written file loads");
        let block = loaded.models["deepseek-v4.1-flash"]
            .provider
            .as_ref()
            .expect("the written block loads");
        assert_eq!(block.sort.as_deref(), Some("price"));
        assert_eq!(block.order, Some(vec!["deepinfra".to_owned()]));
        assert_eq!(block.quantizations, Some(vec!["fp8".to_owned()]));
        assert_eq!(block.allow_fallbacks, Some(false));
        assert_eq!(block.require_parameters, Some(true));
        assert_eq!(
            loaded.model_provider_routing().len(),
            1,
            "the written block reaches the gateway map",
        );
    }

    /// **Unsetting every key leaves no routing.** The empty table may
    /// remain on disk; `model_provider_routing()` publishes nothing for it,
    /// so the gateway injects no block.
    #[test]
    fn unsetting_every_model_provider_key_leaves_no_routing() {
        let fixture = document(FIXTURE);
        let set: Vec<SettingsEditRequest> = [
            ("sort", serde_json::json!("price")),
            ("order", serde_json::json!(["deepinfra"])),
            ("quantizations", serde_json::json!(["fp8"])),
            ("allow_fallbacks", serde_json::json!(false)),
            ("require_parameters", serde_json::json!(true)),
        ]
        .into_iter()
        .map(|(leaf, value)| SettingsEditRequest {
            area: "models".to_owned(),
            key_path: format!("models.deepseek-v4.1-flash.provider.{leaf}"),
            pattern: format!("models.*.provider.{leaf}"),
            op: SettingsEditOp::Set,
            value: Some(value),
        })
        .collect();
        let written = apply(FIXTURE, &set, &fixture).expect("the five keys set");
        let loaded =
            crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &written)
                .expect("the written file loads");
        assert_eq!(loaded.model_provider_routing().len(), 1, "premise: the block is published");

        let document = document(&written);
        let unset: Vec<SettingsEditRequest> =
            ["sort", "order", "quantizations", "allow_fallbacks", "require_parameters"]
                .into_iter()
                .map(|leaf| {
                    let (pattern, key_path) =
                        key(&document, &format!("models.deepseek-v4.1-flash.provider.{leaf}"));
                    // A cleared key is a `Set` with no value: the writer's
                    // removal arm takes the leaf and keeps its table.
                    SettingsEditRequest {
                        area: "models".to_owned(),
                        key_path,
                        pattern,
                        op: SettingsEditOp::Set,
                        value: None,
                    }
                })
                .collect();
        let emptied = apply(&written, &unset, &document).expect("the five keys unset");
        let loaded =
            crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &emptied)
                .expect("the emptied file loads");
        assert!(
            loaded.model_provider_routing().is_empty(),
            "an unset block publishes no routing: {emptied}",
        );
    }

    /// **A creation batch that also edits the org's account list lands
    /// both**, which is what makes the account usable in one save.
    #[test]
    fn a_creation_batch_lands_the_org_attach_too() {
        let document = document(FIXTURE);
        let edits = vec![
            creation_edit(
                "accounts.New.display_name",
                "accounts[].display_name",
                serde_json::json!("New"),
            ),
            creation_edit(
                "accounts.New.provider",
                "accounts[].provider",
                serde_json::json!("anthropic"),
            ),
            creation_edit("accounts.New.token", "accounts[].token", serde_json::json!("sk-new")),
            creation_edit(
                "accounts.New.models",
                "accounts[].models",
                serde_json::json!(["deepseek-v4.1-flash"]),
            ),
            set_edit(&document, "orgs.Acme.Corp.accounts", serde_json::json!(["One", "New"])),
        ];

        let out = apply(FIXTURE, &edits, &document).expect("both apply");

        assert!(out.contains("display_name = \"New\""), "{out}");
        assert!(out.contains("accounts = [\"One\", \"New\"]"), "the org attach landed: {out}");
        let loaded =
            crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &out)
                .expect("the file loads");
        assert!(
            loaded.projects.iter().any(|project| project.org == "Acme.Corp"
                && project.accounts == vec!["One".to_owned(), "New".to_owned()]),
            "the org lists the new account",
        );
    }

    /// **A display_name edit that names its own entry is a rename, not a
    /// creation.** Nothing is appended when the value differs from the path's
    /// name segment.
    #[test]
    fn a_rename_does_not_append_an_account() {
        let document = document(FIXTURE);
        let rename = creation_edit(
            "accounts.One.display_name",
            "accounts[].display_name",
            serde_json::json!("Renamed"),
        );

        let out = apply(FIXTURE, &[rename], &document).expect("the rename applies");

        assert_eq!(out.matches("[[accounts]]").count(), 2, "no table was appended: {out}");
        assert!(out.contains("display_name = \"Renamed\""), "{out}");
    }

    /// A config with two accounts, the second carrying its sub-tables and a
    /// note between the tables.
    const REMOVAL_FIXTURE: &str = r#"[[accounts]]
display_name = "Stargate"
provider = "anthropic"
token = "t"
models = ["claude-sonnet-5"]

# the note between the tables
[[accounts]]
display_name = "Qwen4"
provider = "anthropic"
token = "sk-local-qwen4"
models = ["qwen4-35b-a3b"]
base_url = "http://127.0.0.1:4010"

[accounts.model_slugs]
"qwen4-35b-a3b" = "qwen4-slug"

[accounts.model_aliases]
"qwen4-35b-a3b" = ["qwen4-alias"]

[accounts.env]
QWEN_ENV = "1"

[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"
model = "claude-sonnet-5"

[models."qwen4-35b-a3b"]
max_context_tokens = 128000
"#;

    /// **A removal takes the whole entry and its sub-tables.** The second
    /// account's model_slugs, model_aliases and env tables belong to its
    /// table and go with it; the first account and the note between the
    /// tables stay, and the remainder parses.
    #[test]
    fn a_removal_takes_the_whole_account_entry_and_its_subtables() {
        let document = document(REMOVAL_FIXTURE);
        let out = apply(REMOVAL_FIXTURE, &[remove_edit("accounts.Qwen4")], &document)
            .expect("the removal applies");
        assert!(!out.contains("Qwen4"), "the second entry is gone: {out}");
        assert!(!out.contains("qwen4-slug"), "its slug sub-table went with it: {out}");
        assert!(!out.contains("qwen4-alias"), "its alias sub-table went with it: {out}");
        assert!(!out.contains("QWEN_ENV"), "its env sub-table went with it: {out}");
        assert!(out.contains("display_name = \"Stargate\""), "the first entry stayed: {out}");
        assert!(out.contains("[models.\"qwen4-35b-a3b\"]"), "the model table stayed: {out}");
        assert!(out.contains("max_context_tokens = 128000"), "its key stayed: {out}");
        assert!(out.contains("# the note between the tables"), "the comment stayed: {out}");
        let survivor_end = out
            .find("models = [\"claude-sonnet-5\"]")
            .expect("the survivor's last key line is in the output")
            + "models = [\"claude-sonnet-5\"]".len();
        let note_at = out.find("# the note between the tables").expect("the note is in the output");
        assert!(
            note_at >= survivor_end,
            "the note follows the surviving table's body, not its own: {out}",
        );
        assert!(
            !out.contains("[[accounts]]#"),
            "the note never glues onto the survivor's header: {out}",
        );
        let header_at = out.find("[[accounts]]").expect("the surviving header is in the output");
        let display_at = out
            .find("display_name = \"Stargate\"")
            .expect("the surviving display_name is in the output");
        assert!(
            note_at < header_at || note_at > display_at,
            "the note does not sit between the header and display_name: {out}",
        );
        let parsed: DocumentMut = out.parse().expect("the remainder parses");
        assert_eq!(
            parsed["accounts"].as_array_of_tables().map(ArrayOfTables::len),
            Some(1),
            "one account table is left: {out}",
        );
        crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &out)
            .expect("the file loads");
    }

    /// **Removing the first account leaves its note above the next entry.**
    /// The note above a removed table travels to the table that follows it,
    /// and the next account stays whole.
    #[test]
    fn a_removal_of_the_first_account_moves_its_note_to_the_next_entry() {
        let raw = r#"# the note above the first account
[[accounts]]
display_name = "Stargate"
provider = "anthropic"
token = "t"
models = ["claude-sonnet-5"]

[[accounts]]
display_name = "Qwen4"
provider = "anthropic"
token = "sk-local-qwen4"
models = ["qwen4-35b-a3b"]
base_url = "http://127.0.0.1:4010"

[[orgs]]
name = "Default"
accounts = ["Qwen4"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"
model = "qwen4-35b-a3b"
"#;
        let document = document(raw);
        let out = apply(raw, &[remove_edit("accounts.Stargate")], &document)
            .expect("the first entry removes");
        assert!(!out.contains("display_name = \"Stargate\""), "the first entry is gone: {out}");
        let note_at =
            out.find("# the note above the first account").expect("the note is in the output");
        let header_at = out.find("[[accounts]]").expect("the next entry's header is in the output");
        assert!(note_at < header_at, "the note moved above the next entry's header: {out}");
        assert!(out.contains("display_name = \"Qwen4\""), "the next entry stayed: {out}");
        assert!(out.contains("models = [\"qwen4-35b-a3b\"]"), "its body stayed: {out}");
        assert!(out.contains("base_url = \"http://127.0.0.1:4010\""), "its last key stayed: {out}");
        out.parse::<DocumentMut>().expect("the remainder parses");
        crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &out)
            .expect("the file loads");
    }

    /// **A dotted display name is removed by its exact name.** The path
    /// carries dots of its own, so the writer matches the table's own
    /// `display_name` rather than splitting the path.
    #[test]
    fn a_dotted_account_name_is_removed_by_its_display_name() {
        let raw = r#"[[accounts]]
display_name = "Stargate"
provider = "anthropic"
token = "t"
models = ["claude-sonnet-5"]

[[accounts]]
display_name = "Qwen4.Local"
provider = "anthropic"
token = "sk-local-qwen4"
models = ["claude-sonnet-5"]

[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"
model = "claude-sonnet-5"
"#;
        let document = document(raw);
        let out = apply(raw, &[remove_edit("accounts.Qwen4.Local")], &document)
            .expect("the dotted entry removes by its display name");
        assert!(!out.contains("Qwen4.Local"), "the dotted entry is gone: {out}");
        assert!(out.contains("display_name = \"Stargate\""), "the sibling stayed: {out}");
    }

    /// **A removal names an entry the config no longer carries.** The
    /// refusal is the writer's own "no longer in this config", anchored at
    /// the entry path.
    #[test]
    fn a_removal_of_an_absent_entry_is_refused() {
        let document = document(FIXTURE);
        let error = apply(FIXTURE, &[remove_edit("accounts.Gone")], &document)
            .expect_err("an absent entry is refused");
        assert!(error.message.contains("no longer in this config"), "{}", error.message);
        assert_eq!(error.key_path.as_deref(), Some("accounts.Gone"));
    }

    /// **An inline `accounts` array is not a removable [[accounts]]
    /// table.** The writer names the shape rather than claiming the entry
    /// is gone.
    #[test]
    fn an_inline_accounts_array_names_its_shape() {
        let raw = r#"accounts = [{ display_name = "A", provider = "anthropic", token = "t", models = ["m"] }]

[[orgs]]
name = "Default"
accounts = ["A"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"
"#;
        let document = document(raw);
        let error = apply(raw, &[remove_edit("accounts.A")], &document)
            .expect_err("an inline array cannot have an entry removed");
        assert!(error.message.contains("not an [[accounts]] array of tables"), "{}", error.message,);
        assert!(
            !error.message.contains("no longer in this config"),
            "a shape problem is not a vanished entry: {}",
            error.message,
        );
        assert_eq!(error.key_path.as_deref(), Some("accounts.A"));
    }

    /// **A remove edit only names an accounts entry.** An edit outside the
    /// accounts area, or one that carries a catalogue pattern, is refused
    /// as not a removable entry.
    #[test]
    fn a_remove_edit_outside_accounts_is_refused() {
        let document = document(FIXTURE);
        let outside = SettingsEditRequest {
            area: "projects".to_owned(),
            key_path: "orgs.Default".to_owned(),
            pattern: String::new(),
            op: SettingsEditOp::Remove,
            value: None,
        };
        let error = apply(FIXTURE, &[outside], &document).expect_err("a project is no entry");
        assert!(error.message.contains("not a removable entry"), "{}", error.message);
        let patterned = SettingsEditRequest {
            area: "accounts".to_owned(),
            key_path: "accounts.One".to_owned(),
            pattern: "accounts[].token".to_owned(),
            op: SettingsEditOp::Remove,
            value: None,
        };
        let error = apply(FIXTURE, &[patterned], &document)
            .expect_err("a patterned remove is not an entry removal");
        assert!(error.message.contains("not a removable entry"), "{}", error.message);
    }

    /// **Removing the only account keeps its leading note.** The note above
    /// the sole table stays in the document rather than going with the
    /// table.
    #[test]
    fn a_sole_account_removal_keeps_its_leading_note() {
        let raw = r#"# the only account's note
[[accounts]]
display_name = "Solo"
provider = "anthropic"
token = "t"
models = ["claude-sonnet-5"]

[[orgs]]
name = "Default"
accounts = ["Solo"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"
model = "claude-sonnet-5"
"#;
        let document = document(raw);
        let out =
            apply(raw, &[remove_edit("accounts.Solo")], &document).expect("the sole entry removes");
        assert!(!out.contains("[[accounts]]"), "the table is gone: {out}");
        assert!(out.contains("# the only account's note"), "the note stayed: {out}");
        out.parse::<DocumentMut>().expect("the remainder parses");
    }
}
