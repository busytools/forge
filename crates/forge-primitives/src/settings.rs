//! The effective-config document a server pushes to every client.
//!
//! One document is built per load and shared by every connection: the areas
//! `forge.toml` is read into, every key's effective value, and the class that
//! says when an edit to that key takes effect. Values cross as the file loads
//! them, unredacted - the socket is reached over loopback or the private
//! network, which is the boundary.

use serde::{Deserialize, Serialize};

/// When an edit to a key takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    /// Read on the key's next use.
    Live,
    /// Read when a session or a connection opens.
    NextSession,
    /// Built once at boot; an edit needs a restart.
    Restart,
}

impl EffectClass {
    /// The word `settings__index` prints and the class catalogue's own name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::NextSession => "next session",
            Self::Restart => "restart",
        }
    }
}

/// The shape of a key's value, carried on the document so a reader never has
/// to guess it from the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    String,
    Number,
    Bool,
    List,
}

/// The kind of control a key's value would be edited with. The document still
/// carries it; no shipped client draws one since the settings page's removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditKind {
    String,
    Number,
    Bool,
    Enum,
    List,
}

/// One change in a batched save. `Set` writes a value or clears a leaf (a
/// null value clears it); `Remove` removes one whole repeated-table entry - a
/// declared `accounts.<display_name>` account entry today - named by
/// `key_path` with an empty `pattern`, and the `area` names the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsEditOp {
    Set,
    Remove,
}

/// One edit the host-native settings tools ask the server to apply to `forge.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsEditRequest {
    /// The catalogue area the key belongs to. A `Remove` routes on it: the
    /// entry's table (`accounts`).
    pub area: String,
    /// The key's concrete path for a `Set`, and the entry's path
    /// (`accounts.<display_name>`) for a `Remove`.
    pub key_path: String,
    /// The catalogue pattern the key fills. Empty when the row itself names
    /// the pattern, and for a `Remove` edit (an entry path carries no
    /// catalogue pattern).
    #[serde(default)]
    pub pattern: String,
    pub op: SettingsEditOp,
    /// The new value; absent when the change clears the key or removes the
    /// entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

/// What an editor would need to draw a key's control and to know which entry
/// it belongs to. The frame still carries it; no shipped client draws a
/// control from it since the settings page's removal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsEdit {
    pub kind: EditKind,
    /// The accepted names for an `enum`, empty otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed: Vec<String>,
    /// Whether the key may not be cleared: `settings__unset` refuses one that
    /// is required.
    pub required: bool,
    /// The repeated entry a key belongs to: `account`, `project`, `slack`,
    /// `model` or `org`. Absent for a table's own keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// One key's change in a held write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsWriteChange {
    /// The concrete catalogue path the change names, or the entry path
    /// (`accounts.<display_name>`) for a removal.
    pub key: String,
    /// The value the key stands at now; `null` when it is unset. A key the
    /// catalogue marks secret reports [`MASKED_VALUE`] instead. On a
    /// `removed` row it is the removed account's record: a JSON object of
    /// the entry's fields with `token` and its gateway credential env keys
    /// masked individually, never a scalar.
    pub current: serde_json::Value,
    /// The value the change would leave; `null` when it clears the key or
    /// removes the entry. A key the catalogue marks secret reports
    /// [`MASKED_VALUE`]; the save itself carries the value the caller sent,
    /// never the placeholder.
    pub proposed: serde_json::Value,
    /// Whether the change clears the key; with `removed`, the whole entry is
    /// removed.
    pub unset: bool,
    /// Whether the change removes a whole entry rather than setting or
    /// clearing one key. The card draws a removed entry as removed, not as
    /// cleared to a default.
    #[serde(default)]
    pub removed: bool,
}

/// What an ask reports in place of a secret value. The catalogue says which
/// keys are secret (the flat account `token`) and everything else reports its
/// value, except a removal row (`SettingsWriteChange.removed`), whose
/// `current` record also masks the account's gateway credential env keys
/// (`ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY`)
/// beyond the catalogue's secret flags.
pub const MASKED_VALUE: &str = "<masked>";

/// One configuration write held for the reader's approval.
///
/// The blocked `settings__set` / `settings__unset` handler awaits the
/// answer, and nothing reaches `forge.toml` unless it approved: this is the
/// shape the dock draws while it waits, so it carries what a person decides
/// on - every key in the save, what it holds now, and what the write would
/// leave. A batch is one ask and one approval because a section's keys can
/// be mutually required: neither half can land alone, and a batch that
/// creates an account is one save with the org list that adopts it. A key
/// the catalogue marks secret reports [`MASKED_VALUE`], and a removal row's
/// record masks the account's token and gateway credential env keys, so an
/// ask never carries those credentials on a removal row; every other account
/// env value - including a leaf `settings__set`/`settings__unset` of an
/// `accounts.<name>.env.<KEY>` - is drawn as the catalogue states it (only
/// `accounts[].token` is catalogue-secret).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsWriteAsk {
    /// The write's own id, which is what an answer is addressed by.
    pub id: uuid::Uuid,
    /// The keys the one write changes, in the caller's order.
    pub edits: Vec<SettingsWriteChange>,
}

/// What ended a held write, which a view that did not answer it has no other
/// way to learn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsWriteEnding {
    /// The reader approved it and the edit was written.
    Applied,
    /// The reader declined it; nothing was written.
    Declined,
    /// The reader approved it and the write did not land, in the writer's
    /// own words. The ending is emitted after the write, so `Applied` above
    /// never stands for a failed one.
    Refused { message: String },
    /// The asking session went away before the write was settled.
    Abandoned,
}

/// One area of the config, in the order the document carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsArea {
    pub id: String,
    pub keys: Vec<SettingsKey>,
}

/// One key's effective value and the class that says when a change lands.
///
/// Hand-written `Debug`: a key's value can be an account token, and the frame
/// is a client's read rather than a diagnostic. The class and path stay
/// legible; the value never prints.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsKey {
    /// The concrete key path, with the instance where the table repeats:
    /// `server.port`, `accounts.Subspace.token`.
    pub path: String,
    /// The key's own name as the document carries it: the catalogue key's
    /// leaf, or the slug or flag a repeated key names. A name may contain
    /// dots, so a reader cannot cut it from `path`.
    pub leaf: String,
    /// The instance names the key belongs to, from the table's repeat keys:
    /// an account, an org and a project, a Slack table and workspace, a
    /// model, a server table. Empty when the area's keys do not repeat.
    pub group: Vec<String>,
    /// The catalogue pattern the path fills, so the writer can locate the
    /// TOML item without re-parsing a display path: `accounts[].token`.
    pub pattern: String,
    pub kind: SettingKind,
    /// In the shape `kind` names: a JSON string, number, bool, array of
    /// strings, or object of string values. `null` for a key the file does
    /// not set.
    pub value: serde_json::Value,
    pub class: EffectClass,
    pub edit: SettingsEdit,
}

impl std::fmt::Debug for SettingsKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettingsKey")
            .field("path", &self.path)
            .field("leaf", &self.leaf)
            .field("group", &self.group)
            .field("pattern", &self.pattern)
            .field("kind", &self.kind)
            .field("value", &"[redacted]")
            .field("class", &self.class)
            .field("edit", &self.edit)
            .finish()
    }
}

/// The whole effective config, pushed on attach and after every applied
/// reload.
///
/// **Only the axes are drawn**: a client reads the `client` area's keys and
/// nothing else, so the display metadata a settings page needed - a version,
/// a source path, key and area totals, an area's name and note - went with
/// that page (2026-12-04).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsDocument {
    /// The fingerprint of the raw file text this document was built from.
    /// A save carries it, and a file that has moved since refuses the save.
    pub fingerprint: String,
    pub areas: Vec<SettingsArea>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame is a client's read, not a diagnostic: a token that rides in
    /// it must not print through a debug log.
    #[test]
    fn a_keys_debug_never_prints_its_value() {
        let key = SettingsKey {
            path: "accounts.Primary.token".to_owned(),
            leaf: "token".to_owned(),
            group: vec!["Primary".to_owned()],
            pattern: "accounts[].token".to_owned(),
            kind: SettingKind::String,
            value: serde_json::json!("sk-a-real-token"),
            class: EffectClass::Live,
            edit: SettingsEdit {
                kind: EditKind::String,
                allowed: Vec::new(),
                required: true,
                group: Some("account".to_owned()),
            },
        };
        let shown = format!("{key:?}");
        assert!(!shown.contains("sk-a-real-token"), "the value printed: {shown}");
        assert!(shown.contains("accounts.Primary.token"), "the path stayed legible: {shown}");
    }

    #[test]
    fn a_write_change_without_removed_decodes_removed_false() {
        let change: SettingsWriteChange = serde_json::from_value(serde_json::json!({
            "key": "client.theme",
            "current": null,
            "proposed": "dark",
            "unset": false,
        }))
        .expect("the older shape decodes");
        assert!(!change.removed);
    }
}
