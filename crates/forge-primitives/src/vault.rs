//! The vault family's ask shape: the draft one vault call parks for the
//! reader's approval, the answer a person gives it, and the tools those
//! calls name.
//!
//! **No secret value is a field here, and none crosses a tool result.** The
//! draft carries what a card draws: the call's id and tool, its one-line
//! summary, the item's id and (once the session is open) an existing item's
//! name, the field a reveal names, where a reveal's plaintext will land, a
//! masked diff for a change, and an attachment - a put's local file name and
//! size from the start, and, when the session is already open as the call
//! parks, a read's vault-side name and size and the attachment a replace
//! would remove.
//! Nothing here is a value a person would learn by reading it. A read
//! answers a path - a private temp file for a reveal, the caller's own
//! destination for an attachment - a write takes files, and a fill types the
//! value into the page in process. The path is a way to the plaintext, not
//! the value: the shipped rule is that the caller hands the path on and does
//! not open it, so the discipline is the instruction's, never an
//! impossibility this module could enforce.
//!
//! The shared session's lock state is not frozen into the draft: the core
//! fills [`VaultDraft::needs_unlock`] when it builds the card from the live
//! session, so a second parked call re-bases to an ordinary approve card the
//! moment another call unlocks the session.

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

/// One vault tool a held call can name. The wire spelling is the MCP tool
/// name, so the card and the agent's request cannot disagree about which
/// operation is being approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultTool {
    #[serde(rename = "vault__search")]
    Search,
    #[serde(rename = "vault__get")]
    Get,
    #[serde(rename = "vault__create")]
    Create,
    #[serde(rename = "vault__update")]
    Update,
    #[serde(rename = "vault__trash")]
    Trash,
    #[serde(rename = "vault__restore")]
    Restore,
    #[serde(rename = "vault__fill")]
    Fill,
    #[serde(rename = "vault__attachment_get")]
    AttachmentGet,
    #[serde(rename = "vault__attachment_put")]
    AttachmentPut,
    #[serde(rename = "vault__folder_list")]
    FolderList,
    #[serde(rename = "vault__folder_create")]
    FolderCreate,
    #[serde(rename = "vault__folder_update")]
    FolderUpdate,
    #[serde(rename = "vault__folder_delete")]
    FolderDelete,
}

impl VaultTool {
    /// Every tool the family exposes, in the order the plan lists them.
    pub const ALL: [Self; 13] = [
        Self::Search,
        Self::Get,
        Self::Create,
        Self::Update,
        Self::Trash,
        Self::Restore,
        Self::Fill,
        Self::AttachmentGet,
        Self::AttachmentPut,
        Self::FolderList,
        Self::FolderCreate,
        Self::FolderUpdate,
        Self::FolderDelete,
    ];

    /// The MCP tool name this operation answers to.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "vault__search",
            Self::Get => "vault__get",
            Self::Create => "vault__create",
            Self::Update => "vault__update",
            Self::Trash => "vault__trash",
            Self::Restore => "vault__restore",
            Self::Fill => "vault__fill",
            Self::AttachmentGet => "vault__attachment_get",
            Self::AttachmentPut => "vault__attachment_put",
            Self::FolderList => "vault__folder_list",
            Self::FolderCreate => "vault__folder_create",
            Self::FolderUpdate => "vault__folder_update",
            Self::FolderDelete => "vault__folder_delete",
        }
    }

    /// The operation a tool name names, or `None` when it is not one of the
    /// family's thirteen.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.as_str() == name)
    }
}

/// One attachment a held call names, as the card draws it: the file name and
/// size, and the attachment a replace would remove. The bytes never ride the
/// draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAttachmentDraft {
    /// The file's name, as the card draws it.
    pub name: String,
    /// The file's size in bytes, as the card draws it.
    pub size: u64,
    /// The attachment id a replace would remove, when the call replaces one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

/// One vault call held for the reader's approval.
///
/// The blocked MCP handler awaits the answer; no operation runs in the vault
/// unless the answer approved it. Every field here is safe to draw: no
/// secret value, no key, no TOTP seed, no card number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDraft {
    /// The call's own id, which is what an answer is addressed by.
    pub id: Uuid,
    /// The tool the call names.
    pub tool: VaultTool,
    /// The one-line summary the card draws. Written by the facade; never a
    /// secret value.
    pub summary: String,
    /// The item the call reads or changes, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// The item's name, so the card names what it is about without a second
    /// read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_name: Option<String>,
    /// The field a reveal names, or the field set a change touches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Where a reveal's plaintext will land, so the card names the
    /// destination before the write. Never a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// A diff with every secret value masked, when the call changes fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_diff: Option<String>,
    /// The attachment a call gets or puts, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<VaultAttachmentDraft>,
    /// Whether the shared session is locked as this card is drawn. The core
    /// fills this from the live session on every read, never at park time,
    /// so a card whose sibling unlocked first re-bases to an ordinary
    /// approve card.
    #[serde(default)]
    pub needs_unlock: bool,
}

impl VaultDraft {
    /// A draft for `tool` with the summary a card draws and no item, field,
    /// diff or attachment named yet.
    #[must_use]
    pub fn new(tool: VaultTool, summary: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            tool,
            summary: summary.into(),
            item_id: None,
            item_name: None,
            field: None,
            destination: None,
            masked_diff: None,
            attachment: None,
            needs_unlock: false,
        }
    }

    /// The draft with the live session's lock state stamped on it.
    #[must_use]
    pub fn with_unlock_state(mut self, needs_unlock: bool) -> Self {
        self.needs_unlock = needs_unlock;
        self
    }
}

/// What the reader decided about a held vault call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum VaultAskDecision {
    /// Run the call as the card described it.
    Approve,
    /// Send the call back with a note; the agent may revise and ask again.
    SendBack { note: String },
    /// Run nothing. The blocked call returns a refusal.
    Decline,
}

/// The material a client released through its platform authenticator, which
/// is what a start sends instead of the master password: the refresh token
/// the enrolment wrapped and the user key itself.
///
/// **It is a secret and rides the same local channel the password does.** The
/// manual `Debug` redacts both fields, and `Drop` wipes them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultReleased {
    /// The refresh token, which the core redeems for an access token.
    pub refresh_token: String,
    /// The account's user key, base64.
    pub user_key: String,
}

impl Drop for VaultReleased {
    fn drop(&mut self) {
        self.refresh_token.zeroize();
        self.user_key.zeroize();
    }
}

impl std::fmt::Debug for VaultReleased {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultReleased")
            .field("refresh_token", &"[redacted]")
            .field("user_key", &"[redacted]")
            .finish()
    }
}

/// The reader's answer to a held vault call, including the unlock material
/// when the card asked for it.
///
/// **The master password rides only this answer.** It never enters the
/// model's arguments and never reaches the transcript: the dock's masked
/// field sends it over the local answer channel, and the core hands it to
/// the unlock path and zeroizes it. The manual `Debug` redacts both it and
/// the 2FA code.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAskAnswer {
    /// What the reader decided.
    ///
    /// **Flattened, because the decision IS the answer's tag.** The client
    /// writes `{"decision":"approve", ...}`; without this the internally
    /// tagged enum nests one level down and no answer decodes.
    #[serde(flatten)]
    pub decision: VaultAskDecision,
    /// The master password, when this card asked for it and the reader
    /// entered one. Absent on every card the session was already unlocked
    /// for, and ignored when the session unlocked first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master_password: Option<String>,
    /// The 2FA code, when the account asks for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub two_factor: Option<String>,
    /// The material a platform authenticator released, when the card asked
    /// for the gesture instead of the password. The two are alternatives; a
    /// card carries one or the other, and a present release is the one tried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<VaultReleased>,
}

impl Drop for VaultAskAnswer {
    fn drop(&mut self) {
        if let Some(password) = &mut self.master_password {
            password.zeroize();
        }
        if let Some(code) = &mut self.two_factor {
            code.zeroize();
        }
    }
}

impl std::fmt::Debug for VaultAskAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultAskAnswer")
            .field("decision", &self.decision)
            .field("master_password", &self.master_password.as_ref().map(|_| "[redacted]"))
            .field("two_factor", &self.two_factor.as_ref().map(|_| "[redacted]"))
            .field("released", &self.released)
            .finish()
    }
}

/// What the settings page's direct unlock ended as.
///
/// The dialog draws a refusal in place; a success needs no payload, because
/// the session's own `VaultLockChanged` frame redraws the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum VaultUnlockOutcome {
    Unlocked,
    Refused { reason: String },
}

/// What ended a held vault call, which a view that did not answer it has no
/// other way to learn. The tool result carries the operation's own outcome;
/// this says only how the card was settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultAskEnding {
    /// The reader approved the call. The tool result reports whether the
    /// operation itself succeeded.
    Approved,
    /// The reader sent the call back with a note; nothing ran.
    SentBack,
    /// The reader declined; nothing ran.
    Declined,
    /// The asking session went away before the call was settled.
    Abandoned,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tool's wire name parses back to itself, so the card and the
    /// agent's request cannot disagree about which operation is approved.
    #[test]
    fn every_tool_name_round_trips() {
        for tool in VaultTool::ALL {
            assert_eq!(VaultTool::parse(tool.as_str()), Some(tool), "{}", tool.as_str());
        }
        assert_eq!(VaultTool::parse("vault__hard_delete"), None);
    }

    /// The draft's serialised keys are exactly the safe set: adding a secret
    /// field would fail this test rather than reach a card.
    #[test]
    fn a_draft_serialises_only_what_a_card_draws() {
        let mut draft = VaultDraft::new(VaultTool::Get, "read the password for 'bank'");
        draft.item_id = Some("cipher-id".to_owned());
        draft.item_name = Some("bank".to_owned());
        draft.field = Some("password".to_owned());
        draft.destination = Some("/tmp/forge-vault-1/password".to_owned());
        draft.masked_diff = Some("password changed".to_owned());
        draft.attachment =
            Some(VaultAttachmentDraft { name: "notes.txt".to_owned(), size: 97, replaces: None });
        let value = serde_json::to_value(&draft).expect("a draft serialises");
        let object = value.as_object().expect("a draft serialises as an object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "attachment",
                "destination",
                "field",
                "id",
                "item_id",
                "item_name",
                "masked_diff",
                "needs_unlock",
                "summary",
                "tool"
            ],
        );
    }

    /// The serde spelling and `as_str` are one name, not two that happen to
    /// round-trip through `parse`: the wire name is what the card and the
    /// audit line carry.
    #[test]
    fn every_tool_serde_name_is_its_as_str() {
        for tool in VaultTool::ALL {
            let value = serde_json::to_value(tool).expect("a tool encodes");
            assert_eq!(value.as_str(), Some(tool.as_str()), "{}", tool.as_str());
        }
    }

    /// A draft and an answer round-trip through serde, which is what the
    /// socket does with both.
    #[test]
    fn the_ask_shapes_round_trip() {
        let mut draft = VaultDraft::new(VaultTool::AttachmentPut, "upload 'notes.txt' (97 bytes)");
        draft.item_id = Some("cipher-id".to_owned());
        draft.item_name = Some("bank".to_owned());
        draft.attachment = Some(VaultAttachmentDraft {
            name: "notes.txt".to_owned(),
            size: 97,
            replaces: Some("old-attachment".to_owned()),
        });
        let json = serde_json::to_string(&draft).expect("serialise");
        let back: VaultDraft = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(draft, back);

        let answer = VaultAskAnswer {
            decision: VaultAskDecision::SendBack { note: "trim the summary".to_owned() },
            master_password: Some("never printed".to_owned()),
            two_factor: Some("123456".to_owned()),
            released: Some(VaultReleased {
                refresh_token: "never printed either".to_owned(),
                user_key: "nor this".to_owned(),
            }),
        };
        let json = serde_json::to_string(&answer).expect("serialise");
        let back: VaultAskAnswer = serde_json::from_str(&json).expect("deserialise");
        assert_eq!(answer, back);
        assert!(!format!("{answer:?}").contains("never printed"));
        assert!(!format!("{answer:?}").contains("123456"));
        assert!(!format!("{answer:?}").contains("nor this"), "the released user key is redacted");
    }

    /// The lock state is stamped per read, so a draft parked while locked
    /// can be re-based by the core without being rebuilt.
    #[test]
    fn the_unlock_state_is_stamped_not_frozen() {
        let draft = VaultDraft::new(VaultTool::Search, "find 'bank'").with_unlock_state(true);
        assert!(draft.needs_unlock);
        let rebased = draft.with_unlock_state(false);
        assert!(!rebased.needs_unlock);
    }

    /// The settings page's unlock answer crosses with its tag, so the dialog
    /// reads one shape for both endings.
    #[test]
    fn the_unlock_outcome_crosses_with_its_tag() {
        let done = serde_json::to_value(VaultUnlockOutcome::Unlocked).expect("encodes");
        assert_eq!(done["outcome"], "unlocked");
        let refused = serde_json::to_value(VaultUnlockOutcome::Refused {
            reason: "wrong password".to_owned(),
        })
        .expect("encodes");
        assert_eq!(refused["outcome"], "refused");
        assert_eq!(refused["reason"], "wrong password");
    }
}
