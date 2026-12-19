//! The vault family's facade: the thirteen single operations the tools call
//! plus the batch entry point, every one held for the reader's approval.
//!
//! The facade owns no session state: the process-wide `VaultSession` does.
//! It parks a `VaultDraft` in the family's registry and awaits its answer -
//! one card is the whole gate: an approval on a locked session unlocks it
//! (from the card's master password or the material a device released) and
//! runs the operation, and only a refused unlock or a lock under the
//! approval re-parks a retry card. The card draws only what the draft
//! carries; no secret value is put on it.
//!
//! The one exception is a destination confirmation card: a batch `get` whose
//! refreshed reveal destination moved parks a second `vault_batch_ask_pending`
//! under a fresh id naming the moved destination before any action runs, and
//! its decline or send-back runs nothing. Retry cards from that confirmation
//! re-park from the as-parked rows with the confirmed destinations, and a
//! lock during its wait fails the batch as `Locked` before any action runs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use forge_primitives::SessionSlot;
use forge_primitives::vault::{
    VaultAskAnswer, VaultAskDecision, VaultAskEnding, VaultAttachmentDraft, VaultBatchDraft,
    VaultBatchItem, VaultDraft, VaultTool,
};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroize;

use crate::vault::VaultError;
use crate::vault::VaultHost;
use crate::vault::ask::{CallIntent, VaultAsks};
use crate::vault::crypto::Unlocked;
use crate::vault::models::{Profile, SyncData};
use crate::vault::reveal::Prepared;
use crate::vault::session::VaultSession;
use crate::vault::session::reason_class;

/// The server's attachment ceiling, mirrored so forge refuses before a read
/// or write buffers more than the vault accepts.
const MAX_ATTACHMENT_BYTES: u64 = 525 * 1024 * 1024;

/// A credential is a password, a key or a token, not a payload. The
/// attachment ceiling would let a session point one input at a multi-GB file
/// and have the server read it whole.
const MAX_CREDENTIAL_BYTES: u64 = 64 * 1024;

/// What a call settles with when the `[vault]` section reloaded while it was
/// parked or reading: the account it was drawn against is gone.
const SESSION_CHANGED: &str =
    "the vault configuration changed while the call was parked; nothing ran";

/// Why a vault tool call did not return a result.
#[derive(Debug, thiserror::Error)]
pub enum VaultToolError {
    #[error("{0}")]
    Message(String),
    #[error("the vault call was declined, so nothing ran")]
    Rejected,
    #[error("the vault call was sent back: {note}")]
    SentBack { note: String },
    #[error("the vault session is locked; the next call asks for the master password")]
    Locked,
    #[error("the vault is not configured: add a [vault] section to forge.toml")]
    NotConfigured,
    #[error("the session went away before the vault call was answered")]
    Abandoned,
    #[error("vault request failed: {0}")]
    Vault(#[from] VaultError),
    #[error("vault crypto failed: {0}")]
    Crypto(#[from] anyhow::Error),
    #[error("{0}")]
    Io(String),
    /// A write's failure after its card was spent: the dock holds no live
    /// call, so the tool row is the only place the person learns that
    /// nothing ran, and the retry is the agent's.
    #[error("the operation did not run: {0}")]
    DidNotRun(Box<VaultToolError>),
    /// A write whose success status came back with a reply this client could
    /// not read: the request may have been carried out, so the copy says to
    /// check before retrying rather than claiming nothing ran.
    #[error("the server answered but the reply could not be read; check before retrying: {0}")]
    MayHaveLanded(Box<VaultToolError>),
    /// One batch action's prepare error, named by its 1-based position and
    /// tool. The inner error keeps its own class.
    #[error("action {position} ({tool}): {source}")]
    BatchAction { position: usize, tool: &'static str, source: Box<VaultToolError> },
}

impl From<std::io::Error> for VaultToolError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// The most actions one vault batch may carry.
pub(crate) const MAX_BATCH_ACTIONS: usize = 50;

/// One vault operation's parsed arguments, as the batch tool hands them to
/// the facade. The single tools parse into the same argument structs and
/// build the same variants.
#[derive(Clone)]
pub enum VaultAction {
    Search {
        query: String,
        limit: Option<usize>,
    },
    Get {
        id: String,
        fields: Vec<String>,
    },
    Create(CreateInput),
    Update {
        id: String,
        patch: PatchInput,
        files: WriteFiles,
    },
    Trash {
        id: String,
    },
    Restore {
        id: String,
    },
    Fill {
        item_id: String,
        field: String,
        target: Option<String>,
    },
    AttachmentGet {
        item_id: String,
        attachment_id: String,
        destination: String,
    },
    AttachmentPut {
        item_id: String,
        path: String,
        name: Option<String>,
        replace_attachment_id: Option<String>,
    },
    FolderList,
    FolderCreate {
        name: String,
    },
    FolderUpdate {
        id: String,
        name: String,
    },
    FolderDelete {
        id: String,
    },
}

impl VaultAction {
    #[must_use]
    pub fn tool(&self) -> VaultTool {
        match self {
            Self::Search { .. } => VaultTool::Search,
            Self::Get { .. } => VaultTool::Get,
            Self::Create(_) => VaultTool::Create,
            Self::Update { .. } => VaultTool::Update,
            Self::Trash { .. } => VaultTool::Trash,
            Self::Restore { .. } => VaultTool::Restore,
            Self::Fill { .. } => VaultTool::Fill,
            Self::AttachmentGet { .. } => VaultTool::AttachmentGet,
            Self::AttachmentPut { .. } => VaultTool::AttachmentPut,
            Self::FolderList => VaultTool::FolderList,
            Self::FolderCreate { .. } => VaultTool::FolderCreate,
            Self::FolderUpdate { .. } => VaultTool::FolderUpdate,
            Self::FolderDelete { .. } => VaultTool::FolderDelete,
        }
    }
}

/// One action's outcome after an approved batch ran it.
#[derive(Debug)]
pub struct BatchItemOutcome {
    pub tool: VaultTool,
    pub summary: String,
    /// The operation's own result, or its error text with the single
    /// operation's outcome class preserved (`DidNotRun` / `MayHaveLanded`).
    pub result: Result<Value, String>,
}

/// Every action's outcome, in the agent's listed order.
#[derive(Debug)]
pub struct VaultBatchOutcome {
    pub results: Vec<BatchItemOutcome>,
}

/// A custom field as `vault_create` / `vault_update` take it.
#[derive(Clone, Deserialize)]
pub struct CustomFieldInput {
    pub name: String,
    pub value: String,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

/// Hand-written because a custom field's value is a secret.
impl std::fmt::Debug for CustomFieldInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomFieldInput")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .field("kind", &self.kind)
            .finish()
    }
}

/// One custom field whose value arrives from a file. The path is not a
/// secret; the value never crosses the call.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomFieldFileInput {
    pub name: String,
    pub path: String,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
}

/// The file routes a write's secrets arrive by. **Every secret is a file**:
/// an inline value would be recorded in the call, the transcript and the
/// shell history that produced it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteFiles {
    #[serde(default)]
    pub password_file: Option<String>,
    #[serde(default)]
    pub notes_file: Option<String>,
    #[serde(default)]
    pub totp_file: Option<String>,
    #[serde(default)]
    pub number_file: Option<String>,
    #[serde(default)]
    pub code_file: Option<String>,
    #[serde(default)]
    pub custom_fields_files: Option<Vec<CustomFieldFileInput>>,
    /// Mint the password in process and never answer it back.
    #[serde(default)]
    pub generate: bool,
}

/// The arguments `vault_create` accepts.
///
/// **A secret can only arrive as a path.** `password`, `notes`, `totp`,
/// `number`, `code` and `custom_fields` are skipped by serde: they carry the
/// values the facade resolved from their files, and an argument with that
/// name is refused rather than silently ignored. **The fields stay on the
/// type for that resolved-value role**: a Rust caller may set one (in-crate
/// tests do), and nothing crossing the tool schema can.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateInput {
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    pub name: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(skip)]
    pub password: Option<String>,
    /// A path to a file holding the password, resolved inside the session's
    /// working directory.
    #[serde(default)]
    pub password_file: Option<String>,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(skip)]
    pub totp: Option<String>,
    /// A path to a file holding the TOTP seed (an otpauth:// URI or the bare
    /// base32 seed), resolved inside the session's working directory.
    #[serde(default)]
    pub totp_file: Option<String>,
    #[serde(skip)]
    pub notes: Option<String>,
    /// A path to a file holding the note body, resolved inside the session's
    /// working directory.
    #[serde(default)]
    pub notes_file: Option<String>,
    #[serde(default)]
    pub cardholder_name: Option<String>,
    #[serde(skip)]
    pub number: Option<String>,
    /// A path to a file holding the card number, resolved inside the
    /// session's working directory.
    #[serde(default)]
    pub number_file: Option<String>,
    #[serde(default)]
    pub exp_month: Option<String>,
    #[serde(default)]
    pub exp_year: Option<String>,
    #[serde(skip)]
    pub code: Option<String>,
    /// A path to a file holding the card CVV, resolved inside the session's
    /// working directory.
    #[serde(default)]
    pub code_file: Option<String>,
    #[serde(default)]
    pub brand: Option<String>,
    #[serde(default)]
    pub folder_id: Option<String>,
    #[serde(skip)]
    pub custom_fields: Option<Vec<CustomFieldInput>>,
    /// Custom fields whose values arrive from their own files.
    #[serde(default)]
    pub custom_fields_files: Option<Vec<CustomFieldFileInput>>,
    /// Mint the password in process and never answer it back.
    #[serde(default)]
    pub generate: bool,
}

/// Hand-written because its password, card number, CVV and custom values are
/// secrets.
impl std::fmt::Debug for CreateInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateInput")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("password_file", &self.password_file)
            .field("uri", &self.uri)
            .field("totp", &self.totp.as_ref().map(|_| "[redacted]"))
            .field("totp_file", &self.totp_file)
            .field("notes", &self.notes.as_ref().map(|_| "[redacted]"))
            .field("notes_file", &self.notes_file)
            .field("cardholder_name", &self.cardholder_name)
            .field("number", &self.number.as_ref().map(|_| "[redacted]"))
            .field("number_file", &self.number_file)
            .field("exp_month", &self.exp_month)
            .field("exp_year", &self.exp_year)
            .field("code", &self.code.as_ref().map(|_| "[redacted]"))
            .field("code_file", &self.code_file)
            .field("brand", &self.brand)
            .field("folder_id", &self.folder_id)
            .field("custom_fields", &self.custom_fields)
            .field("custom_fields_files", &self.custom_fields_files)
            .field("generate", &self.generate)
            .finish()
    }
}

/// The fields `vault_update` may change.
///
/// **A secret can only arrive as a file** ([`WriteFiles`]); the value fields
/// are skipped by serde, so an inline one is refused rather than ignored.
/// **They stay on the type for their resolved-value role**: the facade
/// writes the file's bytes into them before the card parks, and a Rust
/// caller may set one directly (in-crate tests do).
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(skip)]
    pub password: Option<String>,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(skip)]
    pub totp: Option<String>,
    #[serde(skip)]
    pub notes: Option<String>,
    #[serde(default)]
    pub cardholder_name: Option<String>,
    #[serde(skip)]
    pub number: Option<String>,
    #[serde(default)]
    pub exp_month: Option<String>,
    #[serde(default)]
    pub exp_year: Option<String>,
    #[serde(skip)]
    pub code: Option<String>,
    #[serde(default)]
    pub brand: Option<String>,
    #[serde(default)]
    pub folder_id: Option<String>,
    #[serde(skip)]
    pub custom_fields: Option<Vec<CustomFieldInput>>,
}

/// Hand-written because its password, card number, CVV and custom values are
/// secrets.
impl std::fmt::Debug for PatchInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PatchInput")
            .field("name", &self.name)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("uri", &self.uri)
            .field("totp", &self.totp.as_ref().map(|_| "[redacted]"))
            .field("notes", &self.notes.as_ref().map(|_| "[redacted]"))
            .field("cardholder_name", &self.cardholder_name)
            .field("number", &self.number.as_ref().map(|_| "[redacted]"))
            .field("exp_month", &self.exp_month)
            .field("exp_year", &self.exp_year)
            .field("code", &self.code.as_ref().map(|_| "[redacted]"))
            .field("brand", &self.brand)
            .field("folder_id", &self.folder_id)
            .field("custom_fields", &self.custom_fields)
            .finish()
    }
}

/// The thirteen single vault operations plus the batch entry point. Every
/// method parks a hold and awaits the reader's answer; the mock in tests
/// implements the same contract.
#[async_trait]
pub trait VaultFacade: Send + Sync {
    async fn search(
        &self,
        caller: &SessionSlot,
        query: &str,
        limit: Option<usize>,
    ) -> Result<Value, VaultToolError>;
    async fn get(
        &self,
        caller: &SessionSlot,
        id: &str,
        fields: &[String],
    ) -> Result<Value, VaultToolError>;
    async fn create(
        &self,
        caller: &SessionSlot,
        input: &CreateInput,
    ) -> Result<Value, VaultToolError>;
    async fn update(
        &self,
        caller: &SessionSlot,
        id: &str,
        patch: &PatchInput,
        files: &WriteFiles,
    ) -> Result<Value, VaultToolError>;
    async fn trash(&self, caller: &SessionSlot, id: &str) -> Result<Value, VaultToolError>;
    async fn restore(&self, caller: &SessionSlot, id: &str) -> Result<Value, VaultToolError>;
    /// Type one of an item's values into the seat's current tab, in process.
    async fn fill(
        &self,
        caller: &SessionSlot,
        item_id: &str,
        field: &str,
        target: Option<&str>,
    ) -> Result<Value, VaultToolError>;
    async fn attachment_get(
        &self,
        caller: &SessionSlot,
        item_id: &str,
        attachment_id: &str,
        destination: &str,
    ) -> Result<Value, VaultToolError>;
    async fn attachment_put(
        &self,
        caller: &SessionSlot,
        item_id: &str,
        path: &str,
        name: Option<&str>,
        replace_attachment_id: Option<&str>,
    ) -> Result<Value, VaultToolError>;
    async fn folder_list(&self, caller: &SessionSlot) -> Result<Value, VaultToolError>;
    async fn folder_create(
        &self,
        caller: &SessionSlot,
        name: &str,
    ) -> Result<Value, VaultToolError>;
    async fn folder_update(
        &self,
        caller: &SessionSlot,
        id: &str,
        name: &str,
    ) -> Result<Value, VaultToolError>;
    async fn folder_delete(&self, caller: &SessionSlot, id: &str) -> Result<Value, VaultToolError>;
    /// Submit several vault actions under one held card. Every action is
    /// prepared first and the batch parks under one approval card; when the
    /// shared session is locked the card's approval unlocks it and runs the
    /// batch directly, with no second card; the locked card shows only what
    /// needs no keys and the result rows are refilled with the names the
    /// unlock made readable. The one exception is a destination confirmation
    /// card: when a refreshed batch `get` reveal destination moved, a second
    /// `vault_batch_ask_pending` parks under a fresh id naming the moved
    /// destination, its decline or send-back runs nothing, its retry cards
    /// re-park from the as-parked rows with the confirmed destinations, and a
    /// lock during its wait fails the batch as `Locked` before any action
    /// runs. The call returns `Err` when the batch is refused
    /// at prepare, declined, sent back, torn down or loses the session, and
    /// an approved batch returns `Ok(VaultBatchOutcome)` whose per-item rows
    /// carry their own `Ok`/`Err(String)` results (a partial application is
    /// the normal failure shape, no rollback).
    async fn batch(
        &self,
        caller: &SessionSlot,
        actions: Vec<VaultAction>,
    ) -> Result<VaultBatchOutcome, VaultToolError>;
}

/// What a batch destination confirmation needs to park and resolve.
struct BatchConfirmation {
    /// The rows the confirmation card draws: the refreshed rows. The card
    /// always parks on an unlocked session, so the names and summaries a
    /// refill decrypted may appear here.
    rows: Vec<VaultBatchItem>,
    /// The as-parked rows with only each destination moved to the confirmed
    /// one: every retry card re-parks from these, never the refilled rows.
    retry_rows: Vec<VaultBatchItem>,
}

/// Build a destination confirmation's rows from the as-parked snapshot and
/// the refreshed drafts: the card's own rows are the refreshed rows, and the
/// retry rows never carry a name or summary a refill decrypted.
fn batch_confirmation(
    items: &[PreparedAction],
    parked_rows: &[VaultBatchItem],
) -> BatchConfirmation {
    let retry_rows: Vec<VaultBatchItem> = parked_rows
        .iter()
        .zip(items.iter())
        .map(|(parked, item)| {
            let mut row = parked.clone();
            row.destination.clone_from(&item.draft.destination);
            row
        })
        .collect();
    let rows = items.iter().map(|item| VaultBatchItem::from_draft(&item.draft)).collect();
    BatchConfirmation { rows, retry_rows }
}

/// The production facade: a weak host, so it reads the current `[vault]`
/// session after a reload rather than holding a stale one, and the registry
/// its calls park in.
pub struct ProdVaultFacade {
    host: Weak<dyn VaultHost>,
    asks: Arc<VaultAsks>,
}

impl ProdVaultFacade {
    pub fn new(host: Weak<dyn VaultHost>, asks: Arc<VaultAsks>) -> Self {
        Self { host, asks }
    }

    pub fn into_arc(self) -> Arc<dyn VaultFacade> {
        Arc::new(self)
    }

    fn host(&self) -> Result<Arc<dyn VaultHost>, VaultToolError> {
        self.host.upgrade().ok_or(VaultToolError::NotConfigured)
    }

    fn session(&self) -> Result<Arc<VaultSession>, VaultToolError> {
        self.host()?.session().ok_or(VaultToolError::NotConfigured)
    }

    /// Begin a call's intent, refusing when the seat is already gone. The
    /// intent drops on the error, so nothing is left registered for a dead
    /// seat, and no card can park before a teardown sweep has run.
    fn begin_intent(&self, caller: &SessionSlot) -> Result<CallIntent, VaultToolError> {
        let intent = self.asks.begin(caller);
        if let Ok(host) = self.host()
            && !host.seat_live(caller)
        {
            return Err(VaultToolError::Abandoned);
        }
        Ok(intent)
    }

    /// A decryption failure under a known key means the account rotated its
    /// keys: drop them and restamp every other parked card as needing the
    /// password again. Other error kinds pass through untouched.
    fn decrypt_failed(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        item: Option<&str>,
        error: VaultToolError,
    ) -> VaultToolError {
        if matches!(
            &error,
            VaultToolError::Vault(VaultError::Crypto(_)) | VaultToolError::Crypto(_)
        ) {
            session.note_decrypt_failure(caller, item);
            self.asks.rebase();
        }
        error
    }

    /// A card may draw `(unreadable)` for a field it has no key for, but a
    /// crypto failure means the keys are stale and must lock the session.
    fn fallback_or_lock<T>(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        item: Option<&str>,
        result: Result<T, VaultToolError>,
        fallback: T,
    ) -> Result<T, VaultToolError> {
        match result {
            Ok(value) => Ok(value),
            Err(VaultToolError::Vault(VaultError::MissingKey(_))) => Ok(fallback),
            Err(error) => Err(self.decrypt_failed(session, caller, item, error)),
        }
    }

    /// A write re-checks the account key immediately before it runs: a
    /// rotation during the park would store ciphertext the next unlock cannot
    /// read. The sync comes back for the write's `encryptedFor` stamp.
    async fn ensure_keys_current(
        &self,
        approved: &Approved,
        item: Option<&str>,
    ) -> Result<SyncData, VaultToolError> {
        match approved.session.ensure_keys_current(&approved.caller, item).await {
            Ok(sync) => Ok(sync),
            // No eager rebase: a transient HTTP failure on the check must not
            // ask for a password. `done` restamps when the session is locked,
            // which is the rotation case.
            Err(error) => approved.fail(VaultToolError::Vault(error)),
        }
    }

    /// Precondition checks every single unlock-then-run path makes before the
    /// operation: the seat's call intent is still live and no `[vault]` reload
    /// swapped the session. On failure it writes the call's audit line and
    /// returns `Abandoned` or `Message(SESSION_CHANGED)`.
    fn run_still_live_single(
        &self,
        session: &Arc<VaultSession>,
        caller: &SessionSlot,
        intent: &CallIntent,
        prepared: &PreparedAction,
    ) -> Result<(), VaultToolError> {
        let draft = &prepared.draft;
        if !self.asks.intent_live(intent) {
            session.audit(
                caller,
                prepared.tool,
                draft.item_id.as_deref(),
                draft.item_name.as_deref(),
                draft.field.as_deref(),
                "approve",
                "failed: the session went away before the operation ran",
            );
            return Err(VaultToolError::Abandoned);
        }
        if self.reloaded(session) {
            session.audit(
                caller,
                prepared.tool,
                draft.item_id.as_deref(),
                draft.item_name.as_deref(),
                draft.field.as_deref(),
                "approve",
                "failed: the vault configuration changed",
            );
            return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
        }
        Ok(())
    }

    /// The batch counterpart of [`Self::run_still_live_single`]: the same
    /// precondition checks before the actions run, audited per action.
    fn run_still_live_batch(
        &self,
        session: &Arc<VaultSession>,
        caller: &SessionSlot,
        intent: &CallIntent,
        items: &[PreparedAction],
    ) -> Result<(), VaultToolError> {
        if !self.asks.intent_live(intent) {
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the session went away before the operation ran",
            );
            return Err(VaultToolError::Abandoned);
        }
        if self.reloaded(session) {
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the vault configuration changed",
            );
            return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
        }
        Ok(())
    }

    /// Park the prepared call's draft, await its answer, and settle it.
    /// **One card is the whole gate**: an approval on a locked session
    /// unlocks it from the card's master password or the material a device
    /// released and runs the operation directly, with no second card. An
    /// approval on an unlocked session runs the operation directly too.
    /// Decline and send-back are audited here and returned as the tool's
    /// refusal; an approval returns the session and its keys, and the caller
    /// audits the outcome.
    ///
    /// **A refused unlock does not end the call.** The card whose answer
    /// failed is settled and a retry card re-parks under a fresh id naming
    /// the refusal, with the same as-parked draft; the blocked handler stays
    /// parked, so a retype can still run what the person approved. A card
    /// drawn unlocked that locked while it waited re-parks the lock retry
    /// card the same way, and its retry unlock runs the operation the person
    /// already approved: the door is what was lost, not the approval.
    async fn gate_prepared(
        &self,
        caller: &SessionSlot,
        intent: &CallIntent,
        prepared: &mut PreparedAction,
    ) -> Result<Approved, VaultToolError> {
        let session = Arc::clone(&prepared.session);
        let tool = prepared.tool;
        // Remember whether this card parked locked, and keep the draft
        // exactly as the person saw it: every retry card re-parks from this
        // snapshot, never from the refilled draft, so a retry never shows a
        // name or summary the unlock refilled.
        let parked_locked = session.is_locked();
        let parked_draft = prepared.draft.clone();
        let Some((id, receiver)) =
            self.asks.register_intent(intent, caller, parked_draft.clone(), parked_locked)
        else {
            session.audit(
                caller,
                tool,
                prepared.draft.item_id.as_deref(),
                prepared.draft.item_name.as_deref(),
                prepared.draft.field.as_deref(),
                "approve",
                "failed: the session went away before the card was shown",
            );
            return Err(VaultToolError::Abandoned);
        };
        let mut guard =
            SettleOnDrop { asks: Arc::clone(&self.asks), id, caller: caller.clone(), armed: true };
        let Ok(mut answer) = receiver.await else {
            return Err(VaultToolError::Abandoned);
        };
        match &answer.decision {
            VaultAskDecision::Decline => {
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::Declined);
                session.audit(
                    caller,
                    tool,
                    prepared.draft.item_id.as_deref(),
                    prepared.draft.item_name.as_deref(),
                    prepared.draft.field.as_deref(),
                    "decline",
                    "not run",
                );
                return Err(VaultToolError::Rejected);
            }
            VaultAskDecision::SendBack { note } => {
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::SentBack);
                session.audit(
                    caller,
                    tool,
                    prepared.draft.item_id.as_deref(),
                    prepared.draft.item_name.as_deref(),
                    prepared.draft.field.as_deref(),
                    "send_back",
                    "not run",
                );
                return Err(VaultToolError::SentBack { note: note.clone() });
            }
            VaultAskDecision::Approve => {}
        }

        // A `[vault]` reload builds a new session. The answer was drawn against
        // the old account, so running it would send the old account's password
        // hash to the old URL - or spend a password on a session that is gone.
        if self.reloaded(&session) {
            wipe_answer(&mut answer);
            session.audit(
                caller,
                tool,
                prepared.draft.item_id.as_deref(),
                prepared.draft.item_name.as_deref(),
                prepared.draft.field.as_deref(),
                "approve",
                "failed: the vault configuration changed",
            );
            guard.armed = false;
            self.asks.settle(id, caller, VaultAskEnding::Approved);
            return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
        }

        let mut retried = false;
        if session.is_locked() {
            // The card was drawn locked, or locked while it waited. The answer
            // offers both doors: the material a platform authenticator
            // released, or the master password. Either opens the session, and
            // that approval IS the operation's approval: no second card.
            match open_with_answer(&session, &mut answer).await {
                Some(Ok(())) => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                }
                None if parked_locked => {
                    session.audit(
                        caller,
                        tool,
                        prepared.draft.item_id.as_deref(),
                        prepared.draft.item_name.as_deref(),
                        prepared.draft.field.as_deref(),
                        "approve",
                        "failed: a locked session was approved without the master password",
                    );
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    return Err(VaultToolError::Locked);
                }
                None => {
                    // A card drawn unlocked that locked while it waited: the
                    // operation's approval already landed, so the failure
                    // card's retry unlock runs it without another card.
                    session.audit(
                        caller,
                        tool,
                        prepared.draft.item_id.as_deref(),
                        prepared.draft.item_name.as_deref(),
                        prepared.draft.field.as_deref(),
                        "approve",
                        "failed: the session locked after the operation was approved; the door was lost",
                    );
                    wipe_answer(&mut answer);
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    self.unlock_again_single(
                        &session,
                        caller,
                        intent,
                        prepared,
                        &parked_draft,
                        LOCKED_UNDER_CARD,
                    )
                    .await?;
                    retried = true;
                    self.asks.rebase();
                    self.run_still_live_single(&session, caller, intent, prepared)?;
                }
                Some(Err(error)) => {
                    session.audit(
                        caller,
                        tool,
                        prepared.draft.item_id.as_deref(),
                        prepared.draft.item_name.as_deref(),
                        prepared.draft.field.as_deref(),
                        "approve",
                        &format!("failed: {}", reason_class(&error)),
                    );
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    let Some(sentence) = refusal_sentence(&error) else {
                        return Err(VaultToolError::Vault(error));
                    };
                    // **The answer did not unlock, but the call is not over.**
                    // A failure card asks for the material again under a fresh
                    // id, and its retry unlock runs what this card approved.
                    self.unlock_again_single(
                        &session,
                        caller,
                        intent,
                        prepared,
                        &parked_draft,
                        sentence,
                    )
                    .await?;
                    retried = true;
                    self.asks.rebase();
                    self.run_still_live_single(&session, caller, intent, prepared)?;
                }
            }
        } else {
            wipe_answer(&mut answer);
            guard.armed = false;
            self.asks.settle(id, caller, VaultAskEnding::Approved);
        }
        // **The unlock is the approval.** The draft is never re-registered or
        // re-emitted; its id stays the spent id and its lock stamp clears.
        prepared.draft.needs_unlock = false;
        self.asks.rebase();
        // Every path here (an unlocked card, an in-place unlock with material,
        // or a retry that opened the door) must still have a live intent and
        // the same session before it runs.
        self.run_still_live_single(&session, caller, intent, prepared)?;
        if parked_locked {
            // Only a card parked locked needs the refill: it was drawn with
            // the key-free facts, and the names now go to the audit line and
            // the result. A card parked unlocked already carries its names.
            self.refill_action(&session, prepared).await;
            self.run_still_live_single(&session, caller, intent, prepared)?;
        }
        if session.is_locked() {
            // A lock that landed after the unlock (the idle bound, a failed
            // refresh): the door is lost, the approval is not. Re-park the
            // unlock failure card and retry once; a second relock fails the
            // call as locked rather than looping forever, and a lock after a
            // retry round already ran fails locked rather than parking another
            // retry card.
            session.audit(
                caller,
                tool,
                prepared.draft.item_id.as_deref(),
                prepared.draft.item_name.as_deref(),
                prepared.draft.field.as_deref(),
                "approve",
                "failed: the session locked after the operation was approved; the door was lost",
            );
            if retried {
                return Err(VaultToolError::Locked);
            }
            self.unlock_again_single(
                &session,
                caller,
                intent,
                prepared,
                &parked_draft,
                LOCKED_UNDER_CARD,
            )
            .await?;
            self.asks.rebase();
            self.run_still_live_single(&session, caller, intent, prepared)?;
            if parked_locked {
                self.refill_action(&session, prepared).await;
                self.run_still_live_single(&session, caller, intent, prepared)?;
            }
            if session.is_locked() {
                session.audit(
                    caller,
                    tool,
                    prepared.draft.item_id.as_deref(),
                    prepared.draft.item_name.as_deref(),
                    prepared.draft.field.as_deref(),
                    "approve",
                    "failed: the session locked after the operation was approved; the door was lost",
                );
                return Err(VaultToolError::Locked);
            }
        }
        self.approved_call(session, caller, &prepared.draft, tool)
    }

    /// Ask for the unlock material again on a failure card, until the session
    /// opens or the reader ends the call. **The card is re-parked under a
    /// fresh id each time from the as-parked draft**, naming the failure that
    /// brought the reader back and never carrying a name or summary the
    /// unlock refilled; the blocked handler stays parked the whole time, and
    /// on `Ok` the caller runs the already-approved operation with no further
    /// approve card. A refusal a retype cannot fix leaves the tool row as the
    /// whole record.
    async fn unlock_again_single(
        &self,
        session: &Arc<VaultSession>,
        caller: &SessionSlot,
        intent: &CallIntent,
        prepared: &PreparedAction,
        parked_draft: &VaultDraft,
        first: &'static str,
    ) -> Result<(), VaultToolError> {
        let mut sentence = first;
        let tool = prepared.tool;
        loop {
            if self.reloaded(session) {
                // A reload during the unlock attempt that parked this retry
                // card has already replaced the account: park nothing for it.
                session.audit(
                    caller,
                    tool,
                    prepared.draft.item_id.as_deref(),
                    prepared.draft.item_name.as_deref(),
                    prepared.draft.field.as_deref(),
                    "approve",
                    "failed: the vault configuration changed",
                );
                return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
            }
            let mut draft = parked_draft.clone();
            sentence.clone_into(&mut draft.summary);
            draft.id = uuid::Uuid::new_v4();
            let Some((id, receiver)) = self.asks.register_intent(intent, caller, draft, true)
            else {
                session.audit(
                    caller,
                    tool,
                    prepared.draft.item_id.as_deref(),
                    prepared.draft.item_name.as_deref(),
                    prepared.draft.field.as_deref(),
                    "approve",
                    "failed: the session went away before the operation ran",
                );
                return Err(VaultToolError::Abandoned);
            };
            let mut guard = SettleOnDrop {
                asks: Arc::clone(&self.asks),
                id,
                caller: caller.clone(),
                armed: true,
            };
            let Ok(mut answer) = receiver.await else {
                return Err(VaultToolError::Abandoned);
            };
            match &answer.decision {
                VaultAskDecision::Decline => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Declined);
                    session.audit(
                        caller,
                        tool,
                        prepared.draft.item_id.as_deref(),
                        prepared.draft.item_name.as_deref(),
                        prepared.draft.field.as_deref(),
                        "decline",
                        "not run",
                    );
                    return Err(VaultToolError::Rejected);
                }
                VaultAskDecision::SendBack { note } => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::SentBack);
                    session.audit(
                        caller,
                        tool,
                        prepared.draft.item_id.as_deref(),
                        prepared.draft.item_name.as_deref(),
                        prepared.draft.field.as_deref(),
                        "send_back",
                        "not run",
                    );
                    return Err(VaultToolError::SentBack { note: note.clone() });
                }
                VaultAskDecision::Approve => {}
            }
            if self.reloaded(session) {
                wipe_answer(&mut answer);
                session.audit(
                    caller,
                    tool,
                    prepared.draft.item_id.as_deref(),
                    prepared.draft.item_name.as_deref(),
                    prepared.draft.field.as_deref(),
                    "approve",
                    "failed: the vault configuration changed",
                );
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::Approved);
                return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
            }
            // Another card's unlock may have opened the session while this
            // one waited; the retry then only has to stand the card down.
            if !session.is_locked() {
                wipe_answer(&mut answer);
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::Approved);
                return Ok(());
            }
            match open_with_answer(session, &mut answer).await {
                None => {
                    session.audit(
                        caller,
                        tool,
                        prepared.draft.item_id.as_deref(),
                        prepared.draft.item_name.as_deref(),
                        prepared.draft.field.as_deref(),
                        "approve",
                        "failed: a locked session was approved without the master password",
                    );
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    return Err(VaultToolError::Locked);
                }
                Some(Ok(())) => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    return Ok(());
                }
                Some(Err(error)) => {
                    guard.armed = false;
                    if self.reloaded(session) {
                        // A reload that landed while this unlock was on the
                        // network outranks the unlock outcome: nothing parks
                        // and nothing runs for the old account.
                        session.audit(
                            caller,
                            tool,
                            prepared.draft.item_id.as_deref(),
                            prepared.draft.item_name.as_deref(),
                            prepared.draft.field.as_deref(),
                            "approve",
                            "failed: the vault configuration changed",
                        );
                        self.asks.settle(id, caller, VaultAskEnding::Approved);
                        return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
                    }
                    if matches!(error, VaultError::Locked) {
                        // A lock overtook this retry's own unlock work: the one
                        // retry already happened, so the second relock fails
                        // the call as locked rather than parking another card.
                        session.audit(
                            caller,
                            tool,
                            prepared.draft.item_id.as_deref(),
                            prepared.draft.item_name.as_deref(),
                            prepared.draft.field.as_deref(),
                            "approve",
                            "failed: the session locked after the operation was approved; the door was lost",
                        );
                        self.asks.settle(id, caller, VaultAskEnding::Approved);
                        return Err(VaultToolError::Locked);
                    }
                    session.audit(
                        caller,
                        tool,
                        prepared.draft.item_id.as_deref(),
                        prepared.draft.item_name.as_deref(),
                        prepared.draft.field.as_deref(),
                        "approve",
                        &format!("failed: {}", reason_class(&error)),
                    );
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    match refusal_sentence(&error) {
                        Some(next) => sentence = next,
                        None => return Err(VaultToolError::Vault(error)),
                    }
                }
            }
        }
    }

    /// Fill a prepared action's draft once an unlock has named the item and
    /// made its facts readable: the name and summary feed the audit line and
    /// the tool or batch result, and no card is re-emitted.
    async fn refill_action(&self, session: &Arc<VaultSession>, prepared: &mut PreparedAction) {
        match &mut prepared.state {
            PreparedState::Get { id, fields, .. } => {
                if let Ok(cipher) = session.get_cipher(id).await
                    && let Ok(keys) = session.keys()
                {
                    if let Ok(name) = decrypt_name(&keys, &cipher) {
                        prepared.draft.item_name = Some(name);
                    }
                    // The origins ride along on the single gate's refill; a
                    // get's summary does not name them.
                    let _origins = item_uri_origins(&keys, &cipher);
                }
                let name = prepared.draft.item_name.clone();
                let fields_label = (!fields.is_empty()).then(|| fields.join(", "));
                prepared.draft.summary = match (name.as_deref(), fields_label.as_deref()) {
                    (Some(name), Some(fields)) => format!("read {fields} for '{name}'"),
                    (Some(name), None) => format!("read metadata for '{name}'"),
                    (None, Some(fields)) => format!("read {fields} for item {id}"),
                    (None, None) => format!("read metadata for item {id}"),
                };
            }
            PreparedState::Update { id, changed, .. } => {
                if let Ok(cipher) = session.get_cipher(id).await
                    && let Ok(keys) = session.keys()
                    && let Ok(name) = decrypt_name(&keys, &cipher)
                {
                    prepared.draft.item_name = Some(name);
                }
                let name = prepared.draft.item_name.clone();
                prepared.draft.summary = format!(
                    "change {} on '{}'",
                    changed.join(", "),
                    name.as_deref().unwrap_or(id.as_str())
                );
            }
            PreparedState::Trash { id } => {
                if let Ok(cipher) = session.get_cipher(id).await
                    && let Ok(keys) = session.keys()
                    && let Ok(name) = decrypt_name(&keys, &cipher)
                {
                    prepared.draft.item_name = Some(name);
                }
                let name = prepared.draft.item_name.clone();
                prepared.draft.summary =
                    format!("move '{}' to the trash", name.as_deref().unwrap_or(id.as_str()));
            }
            PreparedState::Restore { id } => {
                if let Ok(cipher) = session.get_cipher(id).await
                    && let Ok(keys) = session.keys()
                    && let Ok(name) = decrypt_name(&keys, &cipher)
                {
                    prepared.draft.item_name = Some(name);
                }
                let name = prepared.draft.item_name.clone();
                prepared.draft.summary =
                    format!("restore '{}' from the trash", name.as_deref().unwrap_or(id.as_str()));
            }
            PreparedState::Fill { item_id, field, tab, origins, .. } => {
                if let Ok(cipher) = session.get_cipher(item_id).await
                    && let Ok(keys) = session.keys()
                {
                    if let Ok(name) = decrypt_name(&keys, &cipher) {
                        prepared.draft.item_name = Some(name);
                    }
                    if let Ok(item_origins) = item_uri_origins(&keys, &cipher) {
                        *origins = item_origins;
                    }
                }
                // A failed later lookup keeps the origins an earlier refill
                // already decrypted; only a fresh answer replaces them.
                let name = prepared.draft.item_name.clone();
                prepared.draft.summary = fill_summary(
                    field.as_str(),
                    name.as_deref(),
                    item_id.as_str(),
                    tab.as_str(),
                    origins.as_slice(),
                );
            }
            PreparedState::AttachmentGet { item_id, attachment_id, destination_shown, .. } => {
                if let Ok(cipher) = session.get_cipher(item_id).await
                    && let Ok(keys) = session.keys()
                    && let Ok(name) = decrypt_name(&keys, &cipher)
                {
                    prepared.draft.item_name = Some(name);
                }
                let name = prepared.draft.item_name.clone();
                prepared.draft.summary = match name.as_deref() {
                    Some(name) => format!(
                        "download attachment {attachment_id} from '{name}' to {destination_shown}"
                    ),
                    None => format!(
                        "download attachment {attachment_id} from item {item_id} to {destination_shown}"
                    ),
                };
            }
            PreparedState::AttachmentPut {
                item_id,
                data,
                file_name,
                replace_attachment_id,
                replaced_name,
            } => {
                if let Ok(cipher) = session.get_cipher(item_id).await
                    && let Ok(keys) = session.keys()
                    && let Ok(name) = decrypt_name(&keys, &cipher)
                {
                    prepared.draft.item_name = Some(name);
                }
                let replaced =
                    replacement_label(replace_attachment_id.as_deref(), replaced_name.clone());
                prepared.draft.attachment = Some(VaultAttachmentDraft {
                    name: file_name.clone(),
                    size: data.len() as u64,
                    replaces: replaced.clone(),
                });
                let name = prepared.draft.item_name.clone();
                prepared.draft.summary = match &replaced {
                    Some(old) => format!(
                        "replace '{old}' on '{}' with '{file_name}'",
                        name.as_deref().unwrap_or(item_id.as_str())
                    ),
                    None => format!(
                        "upload '{file_name}' to '{}'",
                        name.as_deref().unwrap_or(item_id.as_str())
                    ),
                };
            }
            PreparedState::FolderDelete { id, .. } => {
                let name = match (session.keys(), session.list_folders().await) {
                    (Ok(keys), Ok(folders)) => folders
                        .iter()
                        .find(|folder| folder.id.as_str() == id.as_str())
                        .and_then(|folder| keys.decrypt_user_str(&folder.name).ok()),
                    _ => None,
                };
                // A failed second lookup keeps a name an earlier refill
                // already decrypted; only a fresh answer replaces it.
                if let Some(name) = name {
                    prepared.draft.item_name = Some(name);
                }
                let name = prepared.draft.item_name.clone();
                prepared.draft.summary = match name {
                    Some(name) => format!("delete folder '{name}' (its items move to No Folder)"),
                    None => format!("delete folder {id} (its items move to No Folder)"),
                };
            }
            PreparedState::Search { .. }
            | PreparedState::Create { .. }
            | PreparedState::FolderList
            | PreparedState::FolderCreate { .. }
            | PreparedState::FolderUpdate { .. }
            | PreparedState::Taken => {}
        }
    }

    /// Re-prepare every batch `get` slot whose directory the reveal root no
    /// longer holds: a lock clears the root, so a slot prepared before a lock
    /// names a dead destination. Each stale slot is re-prepared under its
    /// batch group, the old one abandoned, and the action's draft destination
    /// followed to the fresh path. A prepare failure propagates rather than
    /// leaving the card pointing at a spent directory.
    fn refresh_batch_slots(
        session: &Arc<VaultSession>,
        items: &mut [PreparedAction],
    ) -> Result<(), VaultToolError> {
        for item in items {
            let PreparedState::Get { prepared: Some(guard), group: Some(group), .. } =
                &mut item.state
            else {
                continue;
            };
            if session.reveal().is_live(guard.prepared()) {
                continue;
            }
            let fresh = session.reveal().prepare_slot(*group)?;
            item.draft.destination = Some(fresh.path.display().to_string());
            let old_guard =
                std::mem::replace(guard, SlotGuard::new(Arc::clone(session), fresh, true));
            drop(old_guard);
        }
        Ok(())
    }

    /// Park the whole batch under one card and await its answer. **One card
    /// is the whole gate**: an approval on a locked batch unlocks the shared
    /// session and runs the actions directly, with no second card. A refused
    /// unlock or a relock re-parks a retry card whose unlock runs the
    /// already-approved actions. The one exception is a refreshed batch `get`
    /// destination that moved after a lock or cleared reveal root, during the
    /// card's wait or the post-unlock refill: a confirmation card
    /// parks under a fresh id on an unlocked session naming the moved
    /// destination, its decline or
    /// send-back runs nothing, its retry cards re-park from the as-parked
    /// rows with the confirmed destinations, a lock during its wait fails
    /// the batch as `Locked` before any action runs, and a destination that
    /// moves again after its unlock fails it with `the reveal destination
    /// moved again; nothing ran`.
    async fn gate_batch(
        &self,
        caller: &SessionSlot,
        intent: &CallIntent,
        session: &Arc<VaultSession>,
        items: &mut [PreparedAction],
    ) -> Result<BatchApproval, VaultToolError> {
        // The as-parked rows: every retry card re-parks from this snapshot,
        // never from the refilled item drafts, so a retry never shows a name
        // or summary the unlock refilled.
        let parked_rows: Vec<VaultBatchItem> =
            items.iter().map(|item| VaultBatchItem::from_draft(&item.draft)).collect();
        let draft = VaultBatchDraft::new(parked_rows.clone());
        let parked_locked = session.is_locked();
        let Some((id, receiver)) =
            self.asks.register_batch_intent(intent, caller, draft, parked_locked)
        else {
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the session went away before the card was shown",
            );
            return Err(VaultToolError::Abandoned);
        };
        let mut guard =
            SettleOnDrop { asks: Arc::clone(&self.asks), id, caller: caller.clone(), armed: true };
        let Ok(mut answer) = receiver.await else {
            return Err(VaultToolError::Abandoned);
        };
        match &answer.decision {
            VaultAskDecision::Decline => {
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::Declined);
                Self::audit_batch(session, caller, items, "decline", "not run");
                return Err(VaultToolError::Rejected);
            }
            VaultAskDecision::SendBack { note } => {
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::SentBack);
                Self::audit_batch(session, caller, items, "send_back", "not run");
                return Err(VaultToolError::SentBack { note: note.clone() });
            }
            VaultAskDecision::Approve => {}
        }
        if self.reloaded(session) {
            wipe_answer(&mut answer);
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the vault configuration changed",
            );
            guard.armed = false;
            self.asks.settle(id, caller, VaultAskEnding::Approved);
            return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
        }
        let mut retried = false;
        if session.is_locked() {
            match open_with_answer(session, &mut answer).await {
                Some(Ok(())) => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                }
                None if parked_locked => {
                    Self::audit_batch(
                        session,
                        caller,
                        items,
                        "approve",
                        "failed: a locked session was approved without the master password",
                    );
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    return Err(VaultToolError::Locked);
                }
                None => {
                    Self::audit_batch(
                        session,
                        caller,
                        items,
                        "approve",
                        "failed: the session locked after the operation was approved; the door was lost",
                    );
                    wipe_answer(&mut answer);
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    self.unlock_again_batch(
                        session,
                        caller,
                        intent,
                        items,
                        &parked_rows,
                        LOCKED_UNDER_CARD,
                    )
                    .await?;
                    retried = true;
                    self.asks.rebase();
                    self.run_still_live_batch(session, caller, intent, items)?;
                }
                Some(Err(error)) => {
                    Self::audit_batch(
                        session,
                        caller,
                        items,
                        "approve",
                        &format!("failed: {}", reason_class(&error)),
                    );
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    let Some(sentence) = refusal_sentence(&error) else {
                        return Err(VaultToolError::Vault(error));
                    };
                    self.unlock_again_batch(session, caller, intent, items, &parked_rows, sentence)
                        .await?;
                    retried = true;
                    self.asks.rebase();
                    self.run_still_live_batch(session, caller, intent, items)?;
                }
            }
        } else {
            wipe_answer(&mut answer);
            guard.armed = false;
            self.asks.settle(id, caller, VaultAskEnding::Approved);
        }
        // **The unlock is the approval.** The drafts are never re-registered
        // or re-emitted; their ids stay the spent id and their stamps clear.
        for item in items.iter_mut() {
            item.draft.needs_unlock = false;
        }
        self.asks.rebase();
        if parked_locked {
            // Only a batch parked locked needs the refill: it was drawn with
            // key-free rows, and the names now go to the audit lines and the
            // result rows. A batch parked unlocked already carries its names.
            for item in items.iter_mut() {
                self.refill_action(session, item).await;
            }
        }
        if let Err(error) = Self::refresh_batch_slots(session, items) {
            Self::audit_batch(session, caller, items, "approve", &audit_outcome(&error));
            return Err(error);
        }
        self.run_still_live_batch(session, caller, intent, items)?;
        if session.is_locked() {
            // A lock that landed after the unlock: retry once through the
            // failure card; a second relock fails the batch as locked, and a
            // lock after a retry round already ran fails locked rather than
            // parking another retry card.
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the session locked after the operation was approved; the door was lost",
            );
            if retried {
                return Err(VaultToolError::Locked);
            }
            self.unlock_again_batch(
                session,
                caller,
                intent,
                items,
                &parked_rows,
                LOCKED_UNDER_CARD,
            )
            .await?;
            self.asks.rebase();
            self.run_still_live_batch(session, caller, intent, items)?;
            if parked_locked {
                for item in items.iter_mut() {
                    self.refill_action(session, item).await;
                }
            }
            if let Err(error) = Self::refresh_batch_slots(session, items) {
                Self::audit_batch(session, caller, items, "approve", &audit_outcome(&error));
                return Err(error);
            }
            self.run_still_live_batch(session, caller, intent, items)?;
            if session.is_locked() {
                Self::audit_batch(
                    session,
                    caller,
                    items,
                    "approve",
                    "failed: the session locked after the operation was approved; the door was lost",
                );
                return Err(VaultToolError::Locked);
            }
        }
        // **A destination the approved card never named is never written.**
        // A lock clears the reveal root, and `refresh_batch_slots` prepares
        // fresh slots the approved card did not draw. Any changed destination
        // parks one confirmation card under a fresh id; once that card is
        // approved the destination is fixed, and a lock during its wait fails
        // the batch as locked before any action runs.
        let destination_changed = items
            .iter()
            .zip(parked_rows.iter())
            .any(|(item, parked)| item.draft.destination != parked.destination);
        if destination_changed {
            self.confirm_moved_destination(caller, intent, session, items, &parked_rows).await?;
        }
        // Every path through the confirmation (or past it) still holds a live
        // intent and the same session before any action runs.
        self.run_still_live_batch(session, caller, intent, items)?;
        Self::batch_approved(session, caller, items)
    }

    /// Take the moved-destination confirmation path. A lock that landed
    /// before the confirmation could park already cleared the reveal root the
    /// refresh prepared into, so the moved slot is dead and a confirmation
    /// card could never run: fail the batch as `Locked` with the door-lost
    /// audit per action instead of parking one. Otherwise park the
    /// confirmation card on the unlocked session.
    async fn confirm_moved_destination(
        &self,
        caller: &SessionSlot,
        intent: &CallIntent,
        session: &Arc<VaultSession>,
        items: &mut [PreparedAction],
        parked_rows: &[VaultBatchItem],
    ) -> Result<(), VaultToolError> {
        if session.is_locked() {
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the session locked after the operation was approved; the door was lost",
            );
            return Err(VaultToolError::Locked);
        }
        let confirmation = batch_confirmation(items, parked_rows);
        self.confirm_batch_destination(caller, intent, session, items, confirmation).await
    }

    /// Park the destination confirmation card for a batch `get` whose
    /// refreshed slot landed somewhere the approved card did not name, and
    /// await its answer. The card always parks on an unlocked session.
    /// Decline and send-back run nothing; an approval settles the
    /// confirmation and continues. A refused unlock or a lock under the card
    /// re-parks retry cards from the as-parked rows with the confirmed
    /// destinations, never from the refilled rows; an approval without unlock
    /// material on this card re-parks the lock retry card; a lock during its
    /// wait fails the batch as `Locked` before any action runs, and a
    /// destination that moves again after its unlock fails it with `the
    /// reveal destination moved again; nothing ran`.
    async fn confirm_batch_destination(
        &self,
        caller: &SessionSlot,
        intent: &CallIntent,
        session: &Arc<VaultSession>,
        items: &mut [PreparedAction],
        confirmation: BatchConfirmation,
    ) -> Result<(), VaultToolError> {
        let BatchConfirmation { rows: confirm_rows, retry_rows: confirm_retry_rows } = confirmation;
        let mut confirm_draft = VaultBatchDraft::new(confirm_rows.clone());
        CONFIRM_DESTINATION_MOVED.clone_into(&mut confirm_draft.summary);
        let Some((confirm_id, confirm_receiver)) =
            self.asks.register_batch_intent(intent, caller, confirm_draft, false)
        else {
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the session went away before the card was shown",
            );
            return Err(VaultToolError::Abandoned);
        };
        let mut confirm_guard = SettleOnDrop {
            asks: Arc::clone(&self.asks),
            id: confirm_id,
            caller: caller.clone(),
            armed: true,
        };
        let Ok(mut confirm_answer) = confirm_receiver.await else {
            return Err(VaultToolError::Abandoned);
        };
        match &confirm_answer.decision {
            VaultAskDecision::Decline => {
                confirm_guard.armed = false;
                self.asks.settle(confirm_id, caller, VaultAskEnding::Declined);
                Self::audit_batch(session, caller, items, "decline", "not run");
                return Err(VaultToolError::Rejected);
            }
            VaultAskDecision::SendBack { note } => {
                confirm_guard.armed = false;
                self.asks.settle(confirm_id, caller, VaultAskEnding::SentBack);
                Self::audit_batch(session, caller, items, "send_back", "not run");
                return Err(VaultToolError::SentBack { note: note.clone() });
            }
            VaultAskDecision::Approve => {}
        }
        if self.reloaded(session) {
            wipe_answer(&mut confirm_answer);
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the vault configuration changed",
            );
            confirm_guard.armed = false;
            self.asks.settle(confirm_id, caller, VaultAskEnding::Approved);
            return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
        }
        if session.is_locked() {
            match open_with_answer(session, &mut confirm_answer).await {
                Some(Ok(())) => {
                    confirm_guard.armed = false;
                    self.asks.settle(confirm_id, caller, VaultAskEnding::Approved);
                    self.asks.rebase();
                    self.run_still_live_batch(session, caller, intent, items)?;
                }
                None => {
                    Self::audit_batch(
                        session,
                        caller,
                        items,
                        "approve",
                        "failed: the session locked after the operation was approved; the door was lost",
                    );
                    wipe_answer(&mut confirm_answer);
                    confirm_guard.armed = false;
                    self.asks.settle(confirm_id, caller, VaultAskEnding::Approved);
                    self.unlock_again_batch(
                        session,
                        caller,
                        intent,
                        items,
                        &confirm_retry_rows,
                        LOCKED_UNDER_CARD,
                    )
                    .await?;
                    self.asks.rebase();
                    self.run_still_live_batch(session, caller, intent, items)?;
                }
                Some(Err(error)) => {
                    Self::audit_batch(
                        session,
                        caller,
                        items,
                        "approve",
                        &format!("failed: {}", reason_class(&error)),
                    );
                    confirm_guard.armed = false;
                    self.asks.settle(confirm_id, caller, VaultAskEnding::Approved);
                    let Some(sentence) = refusal_sentence(&error) else {
                        return Err(VaultToolError::Vault(error));
                    };
                    self.unlock_again_batch(
                        session,
                        caller,
                        intent,
                        items,
                        &confirm_retry_rows,
                        sentence,
                    )
                    .await?;
                    self.asks.rebase();
                    self.run_still_live_batch(session, caller, intent, items)?;
                }
            }
        } else {
            wipe_answer(&mut confirm_answer);
            confirm_guard.armed = false;
            self.asks.settle(confirm_id, caller, VaultAskEnding::Approved);
        }
        // **A destination the confirmation card never named is never run.**
        // A lock during the confirmation's wait clears the reveal root; the
        // refresh prepares a slot the card did not draw, so a lock fails the
        // batch as locked before any action runs. When the card's own material
        // opened the session, the same refresh moved the destination again
        // under an unlocked session: that fails with the moved-again message
        // (not the locked error, which would claim the session is locked
        // while it is open), with the audit naming the moved destination.
        // Never hand `batch_approved` a dead slot or an unnamed path.
        if let Err(error) = Self::refresh_batch_slots(session, items) {
            Self::audit_batch(session, caller, items, "approve", &audit_outcome(&error));
            return Err(error);
        }
        if session.is_locked() {
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the session locked after the operation was approved; the door was lost",
            );
            return Err(VaultToolError::Locked);
        }
        if items
            .iter()
            .zip(confirm_rows.iter())
            .any(|(item, confirm)| item.draft.destination != confirm.destination)
        {
            Self::audit_batch(
                session,
                caller,
                items,
                "approve",
                "failed: the reveal destination moved again; nothing ran",
            );
            return Err(VaultToolError::Message(
                "the reveal destination moved again; nothing ran".to_owned(),
            ));
        }
        Ok(())
    }

    /// Ask for the unlock material again on a failure card, until the session
    /// opens or the reader ends the call: the batch's copy of the single
    /// retry loop. Each retry card is re-parked under a fresh id from the
    /// as-parked rows, never from the refilled item drafts; on `Ok` the
    /// caller runs the already-approved batch with no further approval card.
    async fn unlock_again_batch(
        &self,
        session: &Arc<VaultSession>,
        caller: &SessionSlot,
        intent: &CallIntent,
        items: &[PreparedAction],
        parked_rows: &[VaultBatchItem],
        first: &'static str,
    ) -> Result<(), VaultToolError> {
        let mut sentence = first;
        loop {
            if self.reloaded(session) {
                // A reload during the unlock attempt that parked this retry
                // card has already replaced the account: park nothing for it.
                Self::audit_batch(
                    session,
                    caller,
                    items,
                    "approve",
                    "failed: the vault configuration changed",
                );
                return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
            }
            let mut draft = VaultBatchDraft::new(parked_rows.to_vec());
            draft.summary = sentence.to_owned();
            draft.needs_unlock = true;
            let Some((id, receiver)) = self.asks.register_batch_intent(intent, caller, draft, true)
            else {
                Self::audit_batch(
                    session,
                    caller,
                    items,
                    "approve",
                    "failed: the session went away before the operation ran",
                );
                return Err(VaultToolError::Abandoned);
            };
            let mut guard = SettleOnDrop {
                asks: Arc::clone(&self.asks),
                id,
                caller: caller.clone(),
                armed: true,
            };
            let Ok(mut answer) = receiver.await else {
                return Err(VaultToolError::Abandoned);
            };
            match &answer.decision {
                VaultAskDecision::Decline => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Declined);
                    Self::audit_batch(session, caller, items, "decline", "not run");
                    return Err(VaultToolError::Rejected);
                }
                VaultAskDecision::SendBack { note } => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::SentBack);
                    Self::audit_batch(session, caller, items, "send_back", "not run");
                    return Err(VaultToolError::SentBack { note: note.clone() });
                }
                VaultAskDecision::Approve => {}
            }
            if self.reloaded(session) {
                wipe_answer(&mut answer);
                Self::audit_batch(
                    session,
                    caller,
                    items,
                    "approve",
                    "failed: the vault configuration changed",
                );
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::Approved);
                return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
            }
            if !session.is_locked() {
                wipe_answer(&mut answer);
                guard.armed = false;
                self.asks.settle(id, caller, VaultAskEnding::Approved);
                return Ok(());
            }
            match open_with_answer(session, &mut answer).await {
                None => {
                    Self::audit_batch(
                        session,
                        caller,
                        items,
                        "approve",
                        "failed: a locked session was approved without the master password",
                    );
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    return Err(VaultToolError::Locked);
                }
                Some(Ok(())) => {
                    guard.armed = false;
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    return Ok(());
                }
                Some(Err(error)) => {
                    guard.armed = false;
                    if self.reloaded(session) {
                        // A reload that landed while this unlock was on the
                        // network outranks the unlock outcome: nothing parks
                        // and nothing runs for the old account.
                        Self::audit_batch(
                            session,
                            caller,
                            items,
                            "approve",
                            "failed: the vault configuration changed",
                        );
                        self.asks.settle(id, caller, VaultAskEnding::Approved);
                        return Err(VaultToolError::Message(SESSION_CHANGED.to_owned()));
                    }
                    if matches!(error, VaultError::Locked) {
                        // A lock overtook this retry's own unlock work: the one
                        // retry already happened, so the second relock fails
                        // the call as locked rather than parking another card.
                        Self::audit_batch(
                            session,
                            caller,
                            items,
                            "approve",
                            "failed: the session locked after the operation was approved; the door was lost",
                        );
                        self.asks.settle(id, caller, VaultAskEnding::Approved);
                        return Err(VaultToolError::Locked);
                    }
                    Self::audit_batch(
                        session,
                        caller,
                        items,
                        "approve",
                        &format!("failed: {}", reason_class(&error)),
                    );
                    self.asks.settle(id, caller, VaultAskEnding::Approved);
                    match refusal_sentence(&error) {
                        Some(next) => sentence = next,
                        None => return Err(VaultToolError::Vault(error)),
                    }
                }
            }
        }
    }

    /// One audit line per action of a batch, carrying the item facts the
    /// prepared draft drew and never a value.
    fn audit_batch(
        session: &VaultSession,
        caller: &SessionSlot,
        items: &[PreparedAction],
        decision: &str,
        outcome: &str,
    ) {
        for item in items {
            session.audit(
                caller,
                item.tool,
                item.draft.item_id.as_deref(),
                item.draft.item_name.as_deref(),
                item.draft.field.as_deref(),
                decision,
                outcome,
            );
        }
    }

    /// The approved batch: the session and keys every action runs with. A
    /// missing key audit-lines every action as failed and returns the error.
    fn batch_approved(
        session: &Arc<VaultSession>,
        caller: &SessionSlot,
        items: &[PreparedAction],
    ) -> Result<BatchApproval, VaultToolError> {
        match session.keys() {
            Ok(keys) => Ok(BatchApproval { session: Arc::clone(session), keys }),
            Err(error) => {
                Self::audit_batch(
                    session,
                    caller,
                    items,
                    "approve",
                    &format!("failed: {}", reason_class(&error)),
                );
                Err(VaultToolError::Vault(error))
            }
        }
    }

    /// The approved call: the keys the operation runs with. Every card it
    /// came through is spent by the caller.
    fn approved_call(
        &self,
        session: Arc<VaultSession>,
        caller: &SessionSlot,
        draft: &VaultDraft,
        tool: VaultTool,
    ) -> Result<Approved, VaultToolError> {
        let keys = session.keys().map_err(|error| {
            session.audit(
                caller,
                tool,
                draft.item_id.as_deref(),
                draft.item_name.as_deref(),
                draft.field.as_deref(),
                "approve",
                &format!("failed: {}", reason_class(&error)),
            );
            VaultToolError::Vault(error)
        })?;
        Ok(Approved {
            asks: Arc::clone(&self.asks),
            session,
            keys,
            caller: caller.clone(),
            tool,
            item_id: draft.item_id.clone(),
            item_name: draft.item_name.clone(),
            field: draft.field.clone(),
        })
    }

    /// Whether a `[vault]` reload swapped the session under a call.
    fn reloaded(&self, session: &Arc<VaultSession>) -> bool {
        match self.session() {
            Ok(current) => !Arc::ptr_eq(&current, session),
            Err(_) => true,
        }
    }

    /// Prepare one action before its card parks: resolve its inputs, fetch
    /// what the card draws, and keep the pre-gate facts its run needs. The
    /// single tools and the batch both come through here.
    async fn prepare_action(
        &self,
        session: &Arc<VaultSession>,
        caller: &SessionSlot,
        action: VaultAction,
        reveal: RevealSlot,
        attachment_budget: Option<(u64, u64)>,
    ) -> Result<PreparedAction, VaultToolError> {
        match action {
            VaultAction::Search { query, limit } => {
                let limit = limit.unwrap_or(20).clamp(1, 100);
                let (items, hits) = if session.is_locked() {
                    (None, None)
                } else {
                    let sync = session.sync().await?;
                    let keys = session.keys()?;
                    let items =
                        self.search_items(session.as_ref(), caller, &keys, &sync, &query, limit)?;
                    let hits = items.len();
                    (Some(items), Some(hits))
                };
                let draft = VaultDraft::new(
                    VaultTool::Search,
                    match hits {
                        Some(hits) => {
                            format!(
                                "search for '{query}' ({hits} hit{})",
                                if hits == 1 { "" } else { "s" }
                            )
                        }
                        None => format!("search for '{query}'"),
                    },
                );
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: None,
                    tool: VaultTool::Search,
                    draft,
                    state: PreparedState::Search { query, limit, items },
                })
            }
            VaultAction::Get { id, fields } => {
                for field in &fields {
                    validate_reveal(Some(field.as_str()))?;
                }
                // **Settle the idle lock before the destination is named.** The
                // gate's own lock check would otherwise fire after the prepare and
                // clear the very directory the card named, failing the first read
                // after an idle expiry while blaming the card wait.
                let _ = session.is_locked();
                let group = match reveal {
                    RevealSlot::Root => None,
                    RevealSlot::Batch(group) => Some(group),
                };
                let prepared = if fields.is_empty() {
                    None
                } else {
                    let slot = match reveal {
                        RevealSlot::Root => session.reveal().prepare()?,
                        RevealSlot::Batch(group) => session.reveal().prepare_slot(group)?,
                    };
                    Some(SlotGuard::new(Arc::clone(session), slot, group.is_some()))
                };
                let fields_label = (!fields.is_empty()).then(|| fields.join(", "));
                let name = if session.is_locked() {
                    None
                } else {
                    let cipher = session.get_cipher(&id).await?;
                    let keys = session.keys()?;
                    self.fallback_or_lock(
                        session.as_ref(),
                        caller,
                        Some(id.as_str()),
                        decrypt_name(&keys, &cipher).map(Some),
                        None,
                    )?
                };
                let mut draft = VaultDraft::new(VaultTool::Get, String::new());
                draft.item_id = Some(id.clone());
                draft.item_name = name;
                draft.field.clone_from(&fields_label);
                draft.destination =
                    prepared.as_ref().map(|held| held.prepared().path.display().to_string());
                draft.summary = match (draft.item_name.as_deref(), fields_label.as_deref()) {
                    (Some(name), Some(fields)) => format!("read {fields} for '{name}'"),
                    (Some(name), None) => format!("read metadata for '{name}'"),
                    (None, Some(fields)) => format!("read {fields} for item {id}"),
                    (None, None) => format!("read metadata for item {id}"),
                };
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: None,
                    tool: VaultTool::Get,
                    draft,
                    state: PreparedState::Get { id, fields, prepared, group },
                })
            }
            VaultAction::Create(input) => {
                // The file inputs are read before the card parks: the value reaches
                // the vault from the file itself, so it never crosses the call. The
                // wrapper wipes whatever was resolved if the arm exits early.
                let host = self.host()?;
                let mut resolved = WipingCreate::new(input);
                let password = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.password.as_deref(),
                    resolved.password_file.as_deref(),
                    "password",
                )
                .await?;
                resolved.password = password;
                let notes = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.notes.as_deref(),
                    resolved.notes_file.as_deref(),
                    "notes",
                )
                .await?;
                resolved.notes = notes;
                let totp = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.totp.as_deref(),
                    resolved.totp_file.as_deref(),
                    "totp",
                )
                .await?;
                resolved.totp = totp;
                let number = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.number.as_deref(),
                    resolved.number_file.as_deref(),
                    "number",
                )
                .await?;
                resolved.number = number;
                let code = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.code.as_deref(),
                    resolved.code_file.as_deref(),
                    "code",
                )
                .await?;
                resolved.code = code;
                let custom_fields = resolve_custom_field_files(
                    host.as_ref(),
                    caller,
                    resolved.custom_fields.as_ref(),
                    resolved.custom_fields_files.as_ref(),
                )
                .await?;
                resolved.custom_fields = custom_fields;
                let generate = resolved.generate;
                apply_generate(&mut resolved.password, generate)?;
                let kind: &'static str = match resolved.kind.as_deref().unwrap_or("login") {
                    "login" => "login",
                    "note" => "note",
                    "card" => "card",
                    other => {
                        return Err(VaultToolError::Message(format!(
                            "unknown item type '{other}'; the types are login, note, card"
                        )));
                    }
                };
                check_create_fields(&resolved, kind)?;
                let mut draft = VaultDraft::new(
                    VaultTool::Create,
                    match kind {
                        "card" => format!("create a card '{}'", resolved.name),
                        "note" => format!("create a note '{}'", resolved.name),
                        _ => format!("create a login '{}'", resolved.name),
                    },
                );
                draft.item_name = Some(resolved.name.clone());
                draft.masked_diff = Some(masked_create_diff(&resolved, kind));
                let input = resolved.into_inner();
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: Some(host),
                    tool: VaultTool::Create,
                    draft,
                    state: PreparedState::Create { input, kind },
                })
            }
            VaultAction::Update { id, patch, files } => {
                // The file inputs are read before the card parks, as on create: the
                // value never crosses the call. The wrapper wipes whatever was
                // resolved if the arm exits early.
                let host = self.host()?;
                let mut resolved = WipingPatch::new(patch);
                let password = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.password.as_deref(),
                    files.password_file.as_deref(),
                    "password",
                )
                .await?;
                resolved.password = password;
                let notes = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.notes.as_deref(),
                    files.notes_file.as_deref(),
                    "notes",
                )
                .await?;
                resolved.notes = notes;
                let totp = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.totp.as_deref(),
                    files.totp_file.as_deref(),
                    "totp",
                )
                .await?;
                resolved.totp = totp;
                let number = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.number.as_deref(),
                    files.number_file.as_deref(),
                    "number",
                )
                .await?;
                resolved.number = number;
                let code = resolve_credential_file(
                    host.as_ref(),
                    caller,
                    resolved.code.as_deref(),
                    files.code_file.as_deref(),
                    "code",
                )
                .await?;
                resolved.code = code;
                let custom_fields = resolve_custom_field_files(
                    host.as_ref(),
                    caller,
                    resolved.custom_fields.as_ref(),
                    files.custom_fields_files.as_ref(),
                )
                .await?;
                resolved.custom_fields = custom_fields;
                let generate = files.generate;
                apply_generate(&mut resolved.password, generate)?;
                let changed = patch_fields(&resolved);
                if changed.is_empty() {
                    return Err(VaultToolError::Message("the patch changes no fields".to_owned()));
                }
                let name = if session.is_locked() {
                    None
                } else {
                    let cipher = session.get_cipher(&id).await?;
                    let keys = session.keys()?;
                    self.fallback_or_lock(
                        session.as_ref(),
                        caller,
                        Some(id.as_str()),
                        decrypt_name(&keys, &cipher).map(Some),
                        None,
                    )?
                };
                let mut draft = VaultDraft::new(VaultTool::Update, String::new());
                draft.item_id = Some(id.clone());
                draft.item_name = name;
                draft.masked_diff = Some(masked_update_diff(&changed));
                draft.summary = format!(
                    "change {} on '{}'",
                    changed.join(", "),
                    draft.item_name.as_deref().unwrap_or(id.as_str())
                );
                let patch = resolved.into_inner();
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: Some(host),
                    tool: VaultTool::Update,
                    draft,
                    state: PreparedState::Update { id, patch, changed },
                })
            }
            VaultAction::Trash { id } => {
                let name = if session.is_locked() {
                    None
                } else {
                    let cipher = session.get_cipher(&id).await?;
                    let keys = session.keys()?;
                    self.fallback_or_lock(
                        session.as_ref(),
                        caller,
                        Some(id.as_str()),
                        decrypt_name(&keys, &cipher).map(Some),
                        None,
                    )?
                };
                let mut draft = VaultDraft::new(VaultTool::Trash, String::new());
                draft.item_id = Some(id.clone());
                draft.item_name = name;
                draft.summary = format!(
                    "move '{}' to the trash",
                    draft.item_name.as_deref().unwrap_or(id.as_str())
                );
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: None,
                    tool: VaultTool::Trash,
                    draft,
                    state: PreparedState::Trash { id },
                })
            }
            VaultAction::Restore { id } => {
                let name = if session.is_locked() {
                    None
                } else {
                    let cipher = session.get_cipher(&id).await?;
                    let keys = session.keys()?;
                    self.fallback_or_lock(
                        session.as_ref(),
                        caller,
                        Some(id.as_str()),
                        decrypt_name(&keys, &cipher).map(Some),
                        None,
                    )?
                };
                let mut draft = VaultDraft::new(VaultTool::Restore, String::new());
                draft.item_id = Some(id.clone());
                draft.item_name = name;
                draft.summary = format!(
                    "restore '{}' from the trash",
                    draft.item_name.as_deref().unwrap_or(id.as_str())
                );
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: None,
                    tool: VaultTool::Restore,
                    draft,
                    state: PreparedState::Restore { id },
                })
            }
            VaultAction::Fill { item_id, field, target } => {
                validate_fill_field(&field)?;
                let host = self.host()?;
                // The tab's origin needs no keys, so it is read before the card parks
                // and the card names where the value goes.
                let tab = tab_origin(host.as_ref(), caller).await?;
                let mut draft = VaultDraft::new(VaultTool::Fill, String::new());
                draft.item_id = Some(item_id.clone());
                draft.field = Some(field.clone());
                let mut fill_origins = Vec::new();
                if session.is_locked() {
                    draft.summary = format!("type {field} for item {item_id} into {tab}");
                } else {
                    // **The item's own origins are read before the card**, so the
                    // person sees both sides and a mismatch never parks a card at all.
                    let cipher = session.get_cipher(&item_id).await?;
                    let keys = session.keys()?;
                    let name = self.fallback_or_lock(
                        session.as_ref(),
                        caller,
                        Some(item_id.as_str()),
                        decrypt_name(&keys, &cipher).map(Some),
                        None,
                    )?;
                    let origins = self.fallback_or_lock(
                        session.as_ref(),
                        caller,
                        Some(item_id.as_str()),
                        item_uri_origins(&keys, &cipher),
                        Vec::new(),
                    )?;
                    if origins.is_empty() {
                        return Err(VaultToolError::Message(
                            "the item has no URI, so there is nothing to check the tab against"
                                .to_owned(),
                        ));
                    }
                    if !origins.contains(&tab) {
                        return Err(VaultToolError::Message(format!(
                            "the tab is on {tab} but {}; nothing was typed",
                            uris_phrase(&origins)
                        )));
                    }
                    draft.item_name = name;
                    let name = draft.item_name.clone();
                    draft.summary = fill_summary(&field, name.as_deref(), &item_id, &tab, &origins);
                    fill_origins = origins;
                }
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: Some(host),
                    tool: VaultTool::Fill,
                    draft,
                    state: PreparedState::Fill {
                        item_id,
                        field,
                        target,
                        tab,
                        origins: fill_origins,
                    },
                })
            }
            VaultAction::AttachmentGet { item_id, attachment_id, destination } => {
                let host = self.host()?;
                // The destination is resolved before the card parks: it needs no keys,
                // and the reader must see where the file would land even on a locked
                // card that cannot name the item.
                let path = resolve_destination(host.as_ref(), caller, &destination)?;
                let (name, file_name, size) = if session.is_locked() {
                    (None, None, None)
                } else {
                    let cipher = session.get_cipher(&item_id).await?;
                    let keys = session.keys()?;
                    let name = decrypt_name(&keys, &cipher).map_err(|error| {
                        self.decrypt_failed(session.as_ref(), caller, Some(item_id.as_str()), error)
                    })?;
                    let (file_name, size) = attachment_named(&keys, &cipher, &attachment_id)
                        .map_err(|error| {
                            self.decrypt_failed(
                                session.as_ref(),
                                caller,
                                Some(item_id.as_str()),
                                error,
                            )
                        })?;
                    (Some(name), Some(file_name), Some(size))
                };
                let destination_shown = path.display().to_string();
                let mut draft = VaultDraft::new(
                    VaultTool::AttachmentGet,
                    match (&name, &file_name) {
                        (Some(name), Some(file_name)) => {
                            format!("download '{file_name}' from '{name}' to {destination_shown}")
                        }
                        _ => format!(
                            "download attachment {attachment_id} from item {item_id} to \
                             {destination_shown}"
                        ),
                    },
                );
                draft.item_id = Some(item_id.clone());
                draft.item_name = name;
                if let (Some(file_name), Some(size)) = (&file_name, size) {
                    draft.attachment = Some(VaultAttachmentDraft {
                        name: file_name.clone(),
                        size,
                        replaces: None,
                    });
                }
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: Some(host),
                    tool: VaultTool::AttachmentGet,
                    draft,
                    state: PreparedState::AttachmentGet {
                        item_id,
                        attachment_id,
                        destination_shown,
                        destination,
                        path,
                    },
                })
            }
            VaultAction::AttachmentPut { item_id, path, name, replace_attachment_id } => {
                let host = self.host()?;
                let source = resolve_source(host.as_ref(), caller, &path, "attachment file")?;
                // **The batch's running total is checked from metadata before a
                // byte is read**: the file that crosses the cap never allocates
                // the memory the cap was meant to refuse.
                if let Some((remaining, cap)) = attachment_budget {
                    let declared = std::fs::metadata(&source)
                        .map_err(|error| {
                            VaultToolError::Io(format!("the attachment file: {error}"))
                        })?
                        .len();
                    if declared > remaining {
                        return Err(VaultToolError::Message(format!(
                            "the batch's attachment files exceed the {cap} byte cap"
                        )));
                    }
                }
                let cap = match attachment_budget {
                    Some((remaining, _)) => remaining.min(MAX_ATTACHMENT_BYTES),
                    None => MAX_ATTACHMENT_BYTES,
                };
                // The size is checked from metadata before a byte is read, and the
                // read itself runs off the async thread.
                let read_path = source.clone();
                let data = tokio::task::spawn_blocking(move || read_attachment(&read_path, cap))
                    .await
                    .map_err(|error| {
                        VaultToolError::Io(format!("the attachment read: {error}"))
                    })??;
                let data = zeroize::Zeroizing::new(data);
                let file_name = name
                    .or_else(|| source.file_name().map(|name| name.to_string_lossy().into_owned()))
                    .ok_or_else(|| {
                        VaultToolError::Message("the path has no file name".to_owned())
                    })?;
                let size = data.len() as u64;
                // The card names the file being replaced, which needs the keys. A
                // locked session parks with the id instead, and says only that it
                // replaces one.
                let replaced_name = if let Some(old) = replace_attachment_id.as_deref() {
                    if session.is_locked() {
                        None
                    } else {
                        let cipher = session.get_cipher(&item_id).await?;
                        let keys = session.keys()?;
                        let (name, _) = attachment_named(&keys, &cipher, old).map_err(|error| {
                            self.decrypt_failed(
                                session.as_ref(),
                                caller,
                                Some(item_id.as_str()),
                                error,
                            )
                        })?;
                        Some(name)
                    }
                } else {
                    None
                };
                let name = if session.is_locked() {
                    None
                } else {
                    let cipher = session.get_cipher(&item_id).await?;
                    let keys = session.keys()?;
                    self.fallback_or_lock(
                        session.as_ref(),
                        caller,
                        Some(item_id.as_str()),
                        decrypt_name(&keys, &cipher).map(Some),
                        None,
                    )?
                };
                let mut draft = VaultDraft::new(VaultTool::AttachmentPut, String::new());
                draft.item_id = Some(item_id.clone());
                draft.item_name = name;
                let replaced =
                    replacement_label(replace_attachment_id.as_deref(), replaced_name.clone());
                draft.attachment = Some(VaultAttachmentDraft {
                    name: file_name.clone(),
                    size,
                    replaces: replaced.clone(),
                });
                draft.summary = match &replaced {
                    Some(old) => format!(
                        "replace '{old}' on '{}' with '{file_name}'",
                        draft.item_name.as_deref().unwrap_or(item_id.as_str())
                    ),
                    None => format!(
                        "upload '{file_name}' to '{}'",
                        draft.item_name.as_deref().unwrap_or(item_id.as_str())
                    ),
                };
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: Some(host),
                    tool: VaultTool::AttachmentPut,
                    draft,
                    state: PreparedState::AttachmentPut {
                        item_id,
                        data,
                        file_name,
                        replace_attachment_id,
                        replaced_name,
                    },
                })
            }
            VaultAction::FolderList => Ok(PreparedAction {
                session: Arc::clone(session),
                host: None,
                tool: VaultTool::FolderList,
                draft: VaultDraft::new(VaultTool::FolderList, "list folders"),
                state: PreparedState::FolderList,
            }),
            VaultAction::FolderCreate { name } => {
                let mut draft =
                    VaultDraft::new(VaultTool::FolderCreate, format!("create folder '{name}'"));
                draft.item_name = Some(name.clone());
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: None,
                    tool: VaultTool::FolderCreate,
                    draft,
                    state: PreparedState::FolderCreate { name },
                })
            }
            VaultAction::FolderUpdate { id, name } => {
                let mut draft = VaultDraft::new(
                    VaultTool::FolderUpdate,
                    format!("rename a folder to '{name}'"),
                );
                draft.item_id = Some(id.clone());
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: None,
                    tool: VaultTool::FolderUpdate,
                    draft,
                    state: PreparedState::FolderUpdate { id, name },
                })
            }
            VaultAction::FolderDelete { id } => {
                let name = if session.is_locked() {
                    None
                } else {
                    let keys = session.keys()?;
                    let folders = session.list_folders().await?;
                    match folders.iter().find(|folder| folder.id == id) {
                        Some(folder) => Some(self.fallback_or_lock(
                            session.as_ref(),
                            caller,
                            Some(id.as_str()),
                            keys.decrypt_user_str(&folder.name).map_err(VaultToolError::Crypto),
                            "(unreadable)".to_owned(),
                        )?),
                        None => None,
                    }
                };
                let mut draft = VaultDraft::new(
                    VaultTool::FolderDelete,
                    match &name {
                        Some(name) => {
                            format!("delete folder '{name}' (its items move to No Folder)")
                        }
                        None => format!("delete folder {id} (its items move to No Folder)"),
                    },
                );
                draft.item_id = Some(id.clone());
                draft.item_name = name;
                // The operation's result carries the folder name the unlock
                // refilled, or the id when that name is unreadable.
                let result_name = draft.item_name.clone();
                Ok(PreparedAction {
                    session: Arc::clone(session),
                    host: None,
                    tool: VaultTool::FolderDelete,
                    draft,
                    state: PreparedState::FolderDelete { id, result_name },
                })
            }
        }
    }

    /// Run one approved action: the operation's post-gate block, verbatim
    /// from the single method it came from.
    async fn run_action(
        &self,
        approved: Approved,
        mut prepared: PreparedAction,
    ) -> Result<Value, VaultToolError> {
        let host = prepared.host.take();
        let draft = prepared.draft.clone();
        let state = prepared.take_state();
        match state {
            PreparedState::Search { query, limit, items } => {
                let session = Arc::clone(&approved.session);
                let caller = &approved.caller;
                let result = async move {
                    let items = if let Some(items) = items {
                        items
                    } else {
                        let sync = session.sync().await?;
                        let keys = session.keys()?;
                        self.search_items(&session, caller, &keys, &sync, &query, limit)?
                    };
                    Ok(json!({ "items": items }))
                }
                .await;
                approved.done(result)
            }
            PreparedState::Get { id, fields, prepared: mut guard, .. } => {
                let keys = Arc::clone(&approved.keys);
                let result = async {
                    // **The item as it stands after the gate**, never the copy read
                    // before the card parked: a value changed while the card waited
                    // is the value the person approved reading.
                    let cipher = match approved.session.get_cipher(&id).await {
                        Ok(cipher) => cipher,
                        // The outer `done` writes the single audit line for
                        // this failure; auditing here too would double it.
                        Err(error) => return Err(VaultToolError::Vault(error)),
                    };
                    let mut result = self.item_metadata(&approved, &keys, &cipher)?;
                    if let Some(guard) = guard.as_mut() {
                        let reveals = reveal_files(&keys, &cipher, &fields)?;
                        let files: Vec<(String, Vec<u8>)> = reveals
                            .iter()
                            .map(|reveal| (reveal.name.clone(), reveal.bytes.clone()))
                            .collect();
                        // **Only into the directory the card named.** A lock while
                        // the card waited cleared it, and the plaintext must not land
                        // in a new one. A failed write leaves the guard armed so its
                        // drop abandons the slot; a successful write keeps it.
                        let paths = approved.session.reveal().write_at(guard.prepared(), &files)?;
                        guard.disarm();
                        let values: Vec<Value> = reveals
                            .iter()
                            .zip(paths)
                            .map(|(reveal, path)| {
                                let mut row = json!({
                                    "field": reveal.field,
                                    "path": path.display().to_string(),
                                });
                                if let Some((period, remaining)) = reveal.totp {
                                    row["period"] = json!(period);
                                    row["remaining"] = json!(remaining);
                                }
                                row
                            })
                            .collect();
                        result["values"] = json!(values);
                    }
                    Ok(result)
                }
                .await;
                approved.done(result)
            }
            PreparedState::Create { input, kind } => {
                // Wiped when this arm ends, however it ends.
                let input = WipingCreate::new(input);
                let sync = self.ensure_keys_current(&approved, None).await.map_err(did_not_run)?;
                let user_id = match account_user_id(&sync.profile) {
                    Ok(user_id) => user_id,
                    Err(error) => return approved.write_failed(error),
                };
                let body = match build_new_cipher(&approved.keys, &user_id, &input, kind) {
                    Ok(body) => body,
                    Err(error) => return approved.write_failed(error),
                };
                let created = match approved.session.create_cipher(&body).await {
                    Ok(created) => created,
                    Err(error) => return approved.write_failed(VaultToolError::Vault(error)),
                };
                // **From here the item exists.** `create_cipher` answered 2xx, so a
                // failure below reports what landed; "the operation did not run"
                // would be false, and a retry would create a second item.
                let Some(id) = created.get("id").and_then(Value::as_str) else {
                    return approved.fail(VaultToolError::Message(
                        "the vault created the item but returned no id".to_owned(),
                    ));
                };
                // A missing name field falls back to what the caller asked for. A
                // decrypt failure on a created item is the stale-key class the rest
                // of the cell handles; its copy names the item that landed.
                let name = match created.get("name").and_then(Value::as_str) {
                    Some(enc) => match approved.keys.decrypt_item_str(&created, enc) {
                        Ok(name) => name,
                        Err(error) => {
                            let mut approved = approved;
                            approved.item_id = Some(id.to_owned());
                            return approved.fail(VaultToolError::Vault(VaultError::Crypto(
                                anyhow::anyhow!(
                                    "the item '{id}' was created but its name could not be read: {error}"
                                ),
                            )));
                        }
                    },
                    None => input.name.clone(),
                };
                approved.write_done(Ok(json!({ "id": id, "name": name, "type": kind })))
            }
            PreparedState::Update { id, patch, changed: _ } => {
                // Wiped when this arm ends, however it ends.
                let patch = WipingPatch::new(patch);
                let sync =
                    self.ensure_keys_current(&approved, Some(&id)).await.map_err(did_not_run)?;
                let user_id = match account_user_id(&sync.profile) {
                    Ok(user_id) => user_id,
                    Err(error) => return approved.write_failed(error),
                };
                // **The item as it stands after the gate**: a whole-object PUT built
                // from the copy read before the card parked would clobber whatever
                // changed while it waited. An item deleted in that window is a
                // failure, never a re-create from the stale copy.
                let fresh =
                    match sync.ciphers.iter().find(|cipher| {
                        cipher.get("id").and_then(Value::as_str) == Some(id.as_str())
                    }) {
                        Some(cipher) => cipher.clone(),
                        None => {
                            return approved.write_failed(VaultToolError::Message(format!(
                                "the item '{id}' no longer exists; the change was not written"
                            )));
                        }
                    };
                let session = Arc::clone(&approved.session);
                let keys = Arc::clone(&approved.keys);
                let result = async move {
                    // **The name as it stands after the gate**: a rename in this
                    // patch answers its new name; anything else answers the item's
                    // current name, never the card's pre-gate copy.
                    let name = match patch.name.clone() {
                        Some(name) => name,
                        None => decrypt_name(&keys, &fresh)?,
                    };
                    let body = apply_patch(&keys, &user_id, fresh, &patch)?;
                    session.update_cipher(&id, &body).await?;
                    Ok(json!({ "id": id, "name": name, "updated": true }))
                }
                .await;
                approved.write_done(result)
            }
            PreparedState::Trash { id } => {
                let mut approved = approved;
                // **A best-effort name never fails the operation.** A deleted item
                // fails at `trash_cipher` itself, so a successful trash with an
                // unreadable name answers the card's label - but the audit records
                // no name rather than one a rename may have made stale, and the
                // read's own event says why.
                let name = self.current_name(&approved, &id).await;
                if name.is_none() {
                    approved.item_name = None;
                }
                let session = Arc::clone(&approved.session);
                let result = async move {
                    session.trash_cipher(&id).await?;
                    let name = name.or(draft.item_name).unwrap_or_else(|| id.clone());
                    Ok(json!({ "id": id, "name": name, "trashed": true }))
                }
                .await;
                approved.write_done(result)
            }
            PreparedState::Restore { id } => {
                let mut approved = approved;
                // The same rule the trash keeps: a deleted item fails at the
                // operation, and an unconfirmed name is answered from the card but
                // never audited as confirmed.
                let name = self.current_name(&approved, &id).await;
                if name.is_none() {
                    approved.item_name = None;
                }
                let session = Arc::clone(&approved.session);
                let result = async move {
                    session.restore_cipher(&id).await?;
                    let name = name.or(draft.item_name).unwrap_or_else(|| id.clone());
                    Ok(json!({ "id": id, "name": name, "restored": true }))
                }
                .await;
                approved.write_done(result)
            }
            PreparedState::Fill { item_id, field, target, .. } => {
                let Some(host) = host else {
                    return approved.fail(VaultToolError::NotConfigured);
                };
                // **The item and the tab as they stand after the gate**: either may
                // have moved while the card waited.
                let cipher = match approved.session.get_cipher(&item_id).await {
                    Ok(cipher) => cipher,
                    Err(error) => return approved.fail(VaultToolError::Vault(error)),
                };
                let origins = match item_uri_origins(&approved.keys, &cipher) {
                    Ok(origins) => origins,
                    Err(error) => return approved.fail(error),
                };
                if origins.is_empty() {
                    return approved.fail(VaultToolError::Message(
                        "the item has no URI, so there is nothing to check the tab against"
                            .to_owned(),
                    ));
                }
                let current = match tab_origin(host.as_ref(), &approved.caller).await {
                    Ok(origin) => origin,
                    Err(error) => return approved.fail(error),
                };
                if !origins.contains(&current) {
                    return approved.fail(VaultToolError::Message(format!(
                        "the tab is on {current} but {}; nothing was typed",
                        uris_phrase(&origins)
                    )));
                }
                let value = match fill_value(&approved.keys, &cipher, &field) {
                    Ok(value) => value,
                    Err(error) => return approved.fail(error),
                };
                let caller = &approved.caller;
                let result = async {
                    // **The origin read after the gate rides the typing call**,
                    // which checks it in the same page context that sets the value: a
                    // page that navigated between the check above and the typing
                    // takes nothing.
                    host.browser_fill(caller, target.as_deref(), &value, &current)
                        .await
                        .map_err(VaultToolError::Message)?;
                    Ok(json!({ "filled": true, "field": field }))
                }
                .await;
                approved.done(result)
            }
            PreparedState::AttachmentGet { item_id, attachment_id, destination, path, .. } => {
                let Some(host) = host else {
                    return approved.fail(VaultToolError::NotConfigured);
                };
                let result = async {
                    // **The item as it stands after the gate**, never the copy read
                    // before the card parked: an item moved to another organization
                    // while the card waited must not be downloaded against a stale
                    // key.
                    let cipher = match approved.session.get_cipher(&item_id).await {
                        Ok(cipher) => cipher,
                        // The outer `done` writes the single audit line for
                        // this failure; auditing here too would double it.
                        Err(error) => return Err(VaultToolError::Vault(error)),
                    };
                    let meta =
                        approved.session.get_attachment_meta(&item_id, &attachment_id).await?;
                    let url = meta.url.clone().ok_or_else(|| {
                        VaultToolError::Message(
                            "the vault did not return a download URL".to_owned(),
                        )
                    })?;
                    let wrapped = meta.key.clone().ok_or_else(|| {
                        VaultToolError::Message(
                            "the vault did not return the attachment key".to_owned(),
                        )
                    })?;
                    // **The key is unwrapped, never the blob decrypted whole**: the
                    // ciphertext streams through the decryptor into a temp file in
                    // the destination directory, the MAC is verified at the end, and
                    // only then is the file renamed into place.
                    let key = approved.keys.open_attachment_key(&cipher, &wrapped)?;
                    let key_bytes = key.to_encoded().to_vec();
                    let stream = approved
                        .session
                        .download_attachment_stream(&url, MAX_ATTACHMENT_BYTES)
                        .await?;
                    // The parent can be swapped at any point up to the write - the
                    // gate wait, the metadata read, the download - so the path is
                    // resolved and containment-checked inside the blocking closure
                    // that creates the temp file, never before it. The directory
                    // descriptor that check covered is then held to the commit, so
                    // the plaintext's own write and rename are pinned to that
                    // directory. **The cleanup is not**: the temp's guard unlinks by
                    // pathname, so a same-uid process that swaps the parent
                    // mid-download can strand an unauthenticated temp in the moved
                    // directory rather than have it unlinked.
                    let write_host = Arc::clone(&host);
                    let write_caller = approved.caller.clone();
                    let expected = path.clone();
                    let temp = tokio::task::spawn_blocking(move || {
                        let write_path = recheck_destination(
                            write_host.as_ref(),
                            &write_caller,
                            &destination,
                            &expected,
                        )?;
                        create_private_temp(&write_path)
                    })
                    .await
                    .map_err(|error| {
                        VaultToolError::Io(format!("the attachment write: {error}"))
                    })??;
                    let PrivateTemp { path: temp_path, file, dir, name: temp_name, final_name } =
                        temp;
                    // **Every path out of here unlinks the temp**: an error, a failed
                    // rename, or a future the caller dropped mid-download.
                    let guard = TempAttachment::new(temp_path);
                    let file = tokio::fs::File::from_std(file);
                    let (size, sha256) = write_attachment_stream(stream, file, &key_bytes).await?;
                    // **The commit goes through the verified directory descriptor**,
                    // so a parent swapped during the download cannot redirect it.
                    commit_private_temp(&dir, &temp_name, &final_name)?;
                    guard.disarm();
                    Ok(json!({
                        "path": path.display().to_string(),
                        "size": size,
                        "sha256": sha256,
                    }))
                }
                .await;
                approved.done(result)
            }
            PreparedState::AttachmentPut {
                item_id,
                data,
                file_name,
                replace_attachment_id,
                replaced_name: _,
            } => {
                self.ensure_keys_current(&approved, Some(&item_id)).await.map_err(did_not_run)?;
                // **The item as it stands after the gate**, never the copy read
                // before the card parked. This read sends nothing, so its failure is
                // the read's own - never the write's did-not-run or may-have-landed.
                let cipher = match approved.session.get_cipher(&item_id).await {
                    Ok(cipher) => cipher,
                    Err(error) => return approved.fail(VaultToolError::Vault(error)),
                };
                // **Nothing has been sent yet.** The encryption runs locally and the
                // cap is checked before the server sees a byte, so a failure here is
                // the one that can truthfully say the operation did not run.
                let (wrapped, encrypted_name, blob) =
                    match approved.keys.prepare_attachment(&cipher, &file_name, &data) {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            return approved.write_done(Err(VaultToolError::Vault(error)));
                        }
                    };
                if blob.len() as u64 > MAX_ATTACHMENT_BYTES {
                    return approved.write_failed(VaultToolError::Message(format!(
                        "the encrypted attachment is {} bytes, over the {} byte cap",
                        blob.len(),
                        MAX_ATTACHMENT_BYTES
                    )));
                }
                let slot_body = json!({
                    "key": wrapped,
                    "fileName": encrypted_name,
                    "fileSize": blob.len() as u64,
                    "adminRequest": false,
                });
                let slot = match approved.session.create_attachment_slot(&item_id, &slot_body).await
                {
                    Ok(slot) => slot,
                    Err(error) => return approved.write_failed(VaultToolError::Vault(error)),
                };
                // **From here the slot exists.** A failure below names what landed;
                // a retry of the whole call would create a second slot, so the copy
                // must not claim nothing ran.
                let Some(attachment_id) = slot.get("attachmentId").and_then(Value::as_str) else {
                    return approved.fail(VaultToolError::Message(
                        "the vault created the attachment slot but returned no attachment id"
                            .to_owned(),
                    ));
                };
                let blob_len = blob.len();
                let result = async {
                    if let Err(error) =
                        approved.session.upload_attachment(&item_id, attachment_id, &blob).await
                    {
                        return Err(VaultToolError::Message(format!(
                            "the slot was created but the upload did not complete: {error}"
                        )));
                    }
                    let meta =
                        match approved.session.get_attachment_meta(&item_id, attachment_id).await {
                            Ok(meta) => meta,
                            Err(error) => {
                                return Err(VaultToolError::Message(format!(
                                    "the attachment was uploaded but its stored size could not be \
                                 read: {error}"
                                )));
                            }
                        };
                    if let Err(error) = check_stored_size(meta.size, blob_len) {
                        return Err(VaultToolError::Message(format!(
                            "the attachment was uploaded but {error}"
                        )));
                    }
                    // The replace's old attachment is deleted only after the new one
                    // is stored and its size checked; a failed upload leaves the old
                    // there.
                    if let Some(old) = replace_attachment_id.as_deref()
                        && let Err(error) = approved.session.delete_attachment(&item_id, old).await
                    {
                        return Err(VaultToolError::Message(format!(
                            "the new attachment was stored but the old one was not removed: \
                             {error}"
                        )));
                    }
                    Ok(json!({
                        "id": attachment_id,
                        "name": file_name,
                        "size": blob_len,
                        "sha256": crate::vault::crypto::sha256_hex(&data),
                        "replaced": replace_attachment_id,
                    }))
                }
                .await;
                approved.done(result)
            }
            PreparedState::FolderList => {
                self.ensure_keys_current(&approved, None).await?;
                let result = async {
                    let folders = approved.session.list_folders().await?;
                    let mut rows = Vec::new();
                    for folder in &folders {
                        let name = self.fallback_or_lock(
                            &approved.session,
                            &approved.caller,
                            Some(&folder.id),
                            approved
                                .keys
                                .decrypt_user_str(&folder.name)
                                .map_err(VaultToolError::Crypto),
                            "(unreadable)".to_owned(),
                        )?;
                        rows.push(json!({ "id": folder.id, "name": name }));
                    }
                    Ok(json!({ "folders": rows }))
                }
                .await;
                approved.done(result)
            }
            PreparedState::FolderCreate { name } => {
                self.ensure_keys_current(&approved, None).await.map_err(did_not_run)?;
                let encrypted = match approved.keys.encrypt_user_str(&name) {
                    Ok(encrypted) => encrypted,
                    Err(error) => return approved.write_done(Err(VaultToolError::Crypto(error))),
                };
                let created = match approved.session.create_folder(&encrypted).await {
                    Ok(created) => created,
                    Err(error) => return approved.write_failed(VaultToolError::Vault(error)),
                };
                // **From here the folder exists.** A 2xx with no id is a created
                // folder the call cannot name, not a call that ran nothing.
                let Some(id) = created.get("id").and_then(Value::as_str) else {
                    return approved.fail(VaultToolError::Message(
                        "the vault created the folder but returned no id".to_owned(),
                    ));
                };
                approved.done(Ok(json!({ "id": id, "name": name })))
            }
            PreparedState::FolderUpdate { id, name } => {
                self.ensure_keys_current(&approved, Some(&id)).await.map_err(did_not_run)?;
                let result = async {
                    let encrypted = approved.keys.encrypt_user_str(&name)?;
                    approved.session.update_folder(&id, &encrypted).await?;
                    Ok(json!({ "id": id, "name": name }))
                }
                .await;
                approved.write_done(result)
            }
            PreparedState::FolderDelete { id, result_name } => {
                let result = async {
                    approved.session.delete_folder(&id).await?;
                    // The refilled draft names the folder the unlock made
                    // readable; the pre-gate snapshot is the fallback.
                    let name =
                        draft.item_name.clone().or(result_name).unwrap_or_else(|| id.clone());
                    Ok(json!({ "id": id, "name": name, "deleted": true }))
                }
                .await;
                approved.write_done(result)
            }
            PreparedState::Taken => approved.fail(VaultToolError::Message(
                "the action's prepared state was already taken".to_owned(),
            )),
        }
    }
}

/// Whether a `get`'s reveal destination is the session's root (a single
/// call, unchanged) or its own private subdirectory (one action of a batch).
#[derive(Clone, Copy)]
enum RevealSlot {
    Root,
    /// A batch's own slot group: every `get` action of one batch shares the
    /// group id, so its slots coexist while a later reveal of another group
    /// replaces them.
    Batch(uuid::Uuid),
}

/// A batch `get` action's prepared reveal slot, kept alive until the action
/// runs or is dropped. A root slot (single call, `armed` false) never abandons;
/// a guarded batch slot abandons on drop unless disarmed after a successful
/// write.
struct SlotGuard {
    session: Arc<VaultSession>,
    slot: Prepared,
    armed: bool,
}

impl SlotGuard {
    fn new(session: Arc<VaultSession>, slot: Prepared, armed: bool) -> Self {
        Self { session, slot, armed }
    }

    fn prepared(&self) -> &Prepared {
        &self.slot
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if self.armed {
            self.session.reveal().abandon_slot(&self.slot);
        }
    }
}

/// One action prepared before its card parks: the session it was prepared
/// against, the host it reached (when its prepare needed one), the tool, the
/// draft its card draws, and the pre-gate facts its run needs.
struct PreparedAction {
    session: Arc<VaultSession>,
    host: Option<Arc<dyn VaultHost>>,
    tool: VaultTool,
    draft: VaultDraft,
    state: PreparedState,
}

enum PreparedState {
    Search {
        query: String,
        limit: usize,
        items: Option<Vec<Value>>,
    },
    Get {
        id: String,
        fields: Vec<String>,
        prepared: Option<SlotGuard>,
        /// The batch's reveal slot group, when the action rode a batch: the
        /// post-unlock refill re-prepares the slot under it so a lock that
        /// cleared the root during prepare leaves the card a live destination.
        group: Option<uuid::Uuid>,
    },
    Create {
        input: CreateInput,
        kind: &'static str,
    },
    Update {
        id: String,
        patch: PatchInput,
        changed: Vec<&'static str>,
    },
    Trash {
        id: String,
    },
    Restore {
        id: String,
    },
    Fill {
        item_id: String,
        field: String,
        target: Option<String>,
        tab: String,
        /// The item URI origins the last successful lookup decrypted: kept
        /// across a failed later lookup so the summary stays origin-bearing.
        origins: Vec<String>,
    },
    AttachmentGet {
        item_id: String,
        attachment_id: String,
        destination_shown: String,
        /// The caller's raw destination argument, kept for the write-time
        /// recheck: a relative destination must resolve against the cwd as it
        /// stands then, so a moved cwd is caught, never hidden by an absolute
        /// path.
        destination: String,
        path: PathBuf,
    },
    AttachmentPut {
        item_id: String,
        data: zeroize::Zeroizing<Vec<u8>>,
        file_name: String,
        replace_attachment_id: Option<String>,
        replaced_name: Option<String>,
    },
    FolderList,
    FolderCreate {
        name: String,
    },
    FolderUpdate {
        id: String,
        name: String,
    },
    FolderDelete {
        id: String,
        result_name: Option<String>,
    },
    /// The state has been moved into `run_action`; nothing is left to wipe.
    Taken,
}

impl PreparedAction {
    fn attachment_bytes(&self) -> u64 {
        match &self.state {
            PreparedState::AttachmentPut { data, .. } => data.len() as u64,
            _ => 0,
        }
    }

    /// Take the state out of the action so it can be matched by value; the
    /// action's `Drop` sees `Taken` and wipes nothing.
    fn take_state(&mut self) -> PreparedState {
        std::mem::replace(&mut self.state, PreparedState::Taken)
    }
}

/// A prepared action's resolved secrets are wiped when it drops: a declined,
/// failed, cancelled or torn-down call must leave no plaintext in freed
/// memory. The attachment bytes are held in a `Zeroizing` vector and wipe
/// themselves; the create and update inputs are wiped here. A batch `get`
/// action's reveal slot abandons through its `SlotGuard`.
impl Drop for PreparedAction {
    fn drop(&mut self) {
        wipe_prepared_state(&mut self.state);
    }
}

/// Zeroize the resolved secrets a prepared state holds, when its state was
/// never taken into `run_action`.
fn wipe_prepared_state(state: &mut PreparedState) {
    match state {
        PreparedState::Create { input, .. } => wipe_create_secrets(input),
        PreparedState::Update { patch, .. } => wipe_patch_secrets(patch),
        _ => {}
    }
}

fn wipe_create_secrets(input: &mut CreateInput) {
    for value in
        [&mut input.password, &mut input.totp, &mut input.notes, &mut input.number, &mut input.code]
            .into_iter()
            .flatten()
    {
        value.zeroize();
    }
    if let Some(fields) = input.custom_fields.as_mut() {
        for field in fields {
            field.value.zeroize();
        }
    }
}

fn wipe_patch_secrets(patch: &mut PatchInput) {
    for value in
        [&mut patch.password, &mut patch.totp, &mut patch.notes, &mut patch.number, &mut patch.code]
            .into_iter()
            .flatten()
    {
        value.zeroize();
    }
    if let Some(fields) = patch.custom_fields.as_mut() {
        for field in fields {
            field.value.zeroize();
        }
    }
}

/// A create input being prepared or run, wiped whenever it drops: a failed
/// resolution, a refused card or an arm that ends mid-await leaves no
/// resolved secret in freed memory.
struct WipingCreate(CreateInput);

impl WipingCreate {
    fn new(inner: CreateInput) -> Self {
        Self(inner)
    }

    fn into_inner(mut self) -> CreateInput {
        std::mem::take(&mut self.0)
    }
}

impl std::ops::Deref for WipingCreate {
    type Target = CreateInput;
    fn deref(&self) -> &CreateInput {
        &self.0
    }
}

impl std::ops::DerefMut for WipingCreate {
    fn deref_mut(&mut self) -> &mut CreateInput {
        &mut self.0
    }
}

impl Drop for WipingCreate {
    fn drop(&mut self) {
        wipe_create_secrets(&mut self.0);
    }
}

/// An update input being prepared or run, wiped whenever it drops.
struct WipingPatch(PatchInput);

impl WipingPatch {
    fn new(inner: PatchInput) -> Self {
        Self(inner)
    }

    fn into_inner(mut self) -> PatchInput {
        std::mem::take(&mut self.0)
    }
}

impl std::ops::Deref for WipingPatch {
    type Target = PatchInput;
    fn deref(&self) -> &PatchInput {
        &self.0
    }
}

impl std::ops::DerefMut for WipingPatch {
    fn deref_mut(&mut self) -> &mut PatchInput {
        &mut self.0
    }
}

impl Drop for WipingPatch {
    fn drop(&mut self) {
        wipe_patch_secrets(&mut self.0);
    }
}

/// Add one prepared action's attachment bytes to the batch's running total,
/// refusing when it crosses `cap` and naming the action that crossed it. The
/// production caller passes `MAX_ATTACHMENT_BYTES`; the cap is a parameter so
/// the test exercises the refusal with a handful of bytes instead of half a
/// gigabyte.
fn add_attachment_bytes(
    position: usize,
    tool: VaultTool,
    total: u64,
    next: u64,
    cap: u64,
) -> Result<u64, VaultToolError> {
    let total = total.saturating_add(next);
    if total > cap {
        return Err(VaultToolError::Message(format!(
            "action {position} ({}): the batch's attachment files exceed the {cap} byte cap",
            tool.as_str()
        )));
    }
    Ok(total)
}

/// An approved batch: the session and keys every action runs with.
struct BatchApproval {
    session: Arc<VaultSession>,
    keys: Arc<Unlocked>,
}

/// Wrap a failure that applied nothing, so its copy says nothing ran.
fn did_not_run(error: VaultToolError) -> VaultToolError {
    match error {
        // Already says it, and a second prefix would read as two failures.
        VaultToolError::DidNotRun(_) => error,
        other => VaultToolError::DidNotRun(Box::new(other)),
    }
}

/// Classify a write's failure by what it can prove. **A reply the client
/// could not read came after a success status**, so the write may have
/// landed and a blind retry could duplicate it; only a failure that applied
/// nothing says so.
fn write_outcome(error: VaultToolError) -> VaultToolError {
    match error {
        VaultToolError::DidNotRun(_) | VaultToolError::MayHaveLanded(_) => error,
        // The class's own sentence already names the unreadable reply;
        // carrying it whole under the may-have-landed prefix would render
        // the phrase twice. Only the reason is new here.
        VaultToolError::Vault(VaultError::UnreadableReply(error)) => VaultToolError::MayHaveLanded(
            Box::new(VaultToolError::Message(crate::vault::http_class(&error).to_owned())),
        ),
        VaultToolError::Vault(VaultError::InvalidResponse(_)) => {
            VaultToolError::MayHaveLanded(Box::new(error))
        }
        other => did_not_run(other),
    }
}

/// The audit's failure words: a class for a connector failure, whose Display
/// can carry a server body or a signed URL, and the fixed message otherwise.
fn audit_outcome(error: &VaultToolError) -> String {
    match error {
        VaultToolError::Vault(error) => format!("failed: {}", reason_class(error)),
        other => format!("failed: {other}"),
    }
}

/// The headline a destination confirmation card carries: a refreshed batch
/// `get` slot landed somewhere the approved card did not name.
const CONFIRM_DESTINATION_MOVED: &str =
    "the reveal destination moved; approving runs the batch at the new destination";

/// The failure card a refused master password re-parks: the person retypes
/// it on the same dock.
const PASSWORD_REFUSED: &str = "the master password was refused; type it again to retry";

/// The failure card a session that locked under a waiting card re-parks.
/// Door-agnostic on purpose: an enrolled device's card leads with the
/// gesture, with the password field one link beneath it.
const LOCKED_UNDER_CARD: &str = "the vault locked while the card waited; unlock it again to retry";

/// The failure card a refused device release re-parks: the enrolment's
/// token is spent, and the password is the door that still opens the vault.
const RELEASE_REFUSED: &str = "the device unlock was refused; enter the master password to retry";

/// The sentence a refused unlock retries under, or `None` when the failure
/// is not one a retype fixes (a transport failure, keys the account rotated):
/// those leave the tool row as the whole record, and the agent owns the retry.
fn refusal_sentence(error: &VaultError) -> Option<&'static str> {
    match error {
        // The identity login's own refusal: a wrong master password, or a
        // 2FA code the server would not take. A retype is the fix.
        VaultError::LoginRefused => Some(PASSWORD_REFUSED),
        // The device release's refusal: a spent enrolment token is bypassed
        // by the master password, which the card offers beneath the gesture.
        VaultError::ReleaseRefused => Some(RELEASE_REFUSED),
        // A lock overtook the unlock's own network work.
        VaultError::Locked => Some(LOCKED_UNDER_CARD),
        // Everything else - a prelogin, sync or key failure, a transport
        // error - is not a refusal a retype fixes, and re-asking would only
        // loop. The tool row carries it and the agent owns the retry.
        _ => None,
    }
}

/// Open the session from an answer's unlock material, whichever door it
/// carries: the password with its optional 2FA code, or the material a
/// platform authenticator released. `None` when the answer carries neither.
/// The secret material is wiped before its result is read.
async fn open_with_answer(
    session: &VaultSession,
    answer: &mut VaultAskAnswer,
) -> Option<Result<(), VaultError>> {
    let attempt = if let Some(released) = answer.released.as_ref() {
        Some(session.unlock_released(&released.refresh_token, &released.user_key).await)
    } else if let Some(password) =
        answer.master_password.as_deref().filter(|password| !password.is_empty())
    {
        let two_factor = answer.two_factor.as_deref().filter(|code| !code.is_empty());
        Some(session.unlock(password, two_factor).await)
    } else {
        None
    };
    wipe_answer(answer);
    attempt
}

/// Wipe every secret an answer carries, whichever door it used.
fn wipe_answer(answer: &mut VaultAskAnswer) {
    if let Some(mut password) = answer.master_password.take() {
        password.zeroize();
    }
    if let Some(mut code) = answer.two_factor.take() {
        code.zeroize();
    }
    if let Some(mut released) = answer.released.take() {
        released.refresh_token.zeroize();
        released.user_key.zeroize();
    }
}

/// Settle a held call as abandoned when the blocked tool future is dropped
/// before it answered.
struct SettleOnDrop {
    asks: Arc<VaultAsks>,
    id: uuid::Uuid,
    caller: SessionSlot,
    armed: bool,
}

impl Drop for SettleOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.asks.settle(self.id, &self.caller, VaultAskEnding::Abandoned);
        }
    }
}

/// An approved call: the session and keys it runs with, plus the facts its
/// audit line records. [`Approved::done`] writes that line from the
/// operation's own result, never before it has run.
struct Approved {
    asks: Arc<VaultAsks>,
    session: Arc<VaultSession>,
    keys: Arc<Unlocked>,
    caller: SessionSlot,
    tool: VaultTool,
    item_id: Option<String>,
    item_name: Option<String>,
    field: Option<String>,
}

impl Approved {
    fn done<T>(&self, result: Result<T, VaultToolError>) -> Result<T, VaultToolError> {
        // A decryption failure under a key that has not changed means the
        // account rotated its keys; the stale ones are dropped so the next
        // held call asks for the master password.
        if matches!(
            &result,
            Err(VaultToolError::Vault(VaultError::Crypto(_)) | VaultToolError::Crypto(_))
        ) {
            self.session.note_decrypt_failure(&self.caller, self.item_id.as_deref());
        }
        // A call's own 401 path may have locked the session (a failed refresh),
        // so every card still parked asks for the password again.
        if self.session.is_locked() {
            self.asks.rebase();
        }
        let outcome = match &result {
            Ok(_) => "ok".to_owned(),
            Err(error) => audit_outcome(error),
        };
        self.session.audit(
            &self.caller,
            self.tool,
            self.item_id.as_deref(),
            self.item_name.as_deref(),
            self.field.as_deref(),
            "approve",
            &outcome,
        );
        result
    }

    /// Settle a failure that happened after the gate - a step that did not
    /// run, or one whose server reply could not be read: the audit line is
    /// written from here, never skipped.
    fn fail<T>(&self, error: VaultToolError) -> Result<T, VaultToolError> {
        self.done(Err(error))
    }

    /// A write's answer. Its card is spent by the time the tool row is read,
    /// so the row is the only place the person learns what the write did:
    /// `write_outcome` says nothing ran, or that the reply was unreadable
    /// and a retry must check first. The agent owns the retry either way.
    fn write_done<T>(&self, result: Result<T, VaultToolError>) -> Result<T, VaultToolError> {
        self.done(result).map_err(write_outcome)
    }

    /// A write's failure after the gate, before the operation's next step.
    /// The wrapper goes on after `done`, so its crypto detection and its
    /// audit line read the failure's own class, never the wrapper.
    fn write_failed<T>(&self, error: VaultToolError) -> Result<T, VaultToolError> {
        self.fail(error).map_err(write_outcome)
    }
}

#[async_trait]
impl VaultFacade for ProdVaultFacade {
    async fn search(
        &self,
        caller: &SessionSlot,
        query: &str,
        limit: Option<usize>,
    ) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::Search { query: query.to_owned(), limit };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn get(
        &self,
        caller: &SessionSlot,
        id: &str,
        fields: &[String],
    ) -> Result<Value, VaultToolError> {
        // The argument refusal precedes the session lookup, as it did before
        // the prepare/run split: a bad field names itself even with no vault.
        for field in fields {
            validate_reveal(Some(field.as_str()))?;
        }
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::Get { id: id.to_owned(), fields: fields.to_vec() };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn create(
        &self,
        caller: &SessionSlot,
        input: &CreateInput,
    ) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::Create(input.clone());
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn update(
        &self,
        caller: &SessionSlot,
        id: &str,
        patch: &PatchInput,
        files: &WriteFiles,
    ) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action =
            VaultAction::Update { id: id.to_owned(), patch: patch.clone(), files: files.clone() };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn trash(&self, caller: &SessionSlot, id: &str) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::Trash { id: id.to_owned() };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn restore(&self, caller: &SessionSlot, id: &str) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::Restore { id: id.to_owned() };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn fill(
        &self,
        caller: &SessionSlot,
        item_id: &str,
        field: &str,
        target: Option<&str>,
    ) -> Result<Value, VaultToolError> {
        // The argument refusal precedes the session lookup, as it did before
        // the prepare/run split: a bad field names itself even with no vault.
        validate_fill_field(field)?;
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::Fill {
            item_id: item_id.to_owned(),
            field: field.to_owned(),
            target: target.map(str::to_owned),
        };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn attachment_get(
        &self,
        caller: &SessionSlot,
        item_id: &str,
        attachment_id: &str,
        destination: &str,
    ) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::AttachmentGet {
            item_id: item_id.to_owned(),
            attachment_id: attachment_id.to_owned(),
            destination: destination.to_owned(),
        };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn attachment_put(
        &self,
        caller: &SessionSlot,
        item_id: &str,
        path: &str,
        name: Option<&str>,
        replace_attachment_id: Option<&str>,
    ) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::AttachmentPut {
            item_id: item_id.to_owned(),
            path: path.to_owned(),
            name: name.map(str::to_owned),
            replace_attachment_id: replace_attachment_id.map(str::to_owned),
        };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn folder_list(&self, caller: &SessionSlot) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::FolderList;
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn folder_create(
        &self,
        caller: &SessionSlot,
        name: &str,
    ) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::FolderCreate { name: name.to_owned() };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn folder_update(
        &self,
        caller: &SessionSlot,
        id: &str,
        name: &str,
    ) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::FolderUpdate { id: id.to_owned(), name: name.to_owned() };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn folder_delete(&self, caller: &SessionSlot, id: &str) -> Result<Value, VaultToolError> {
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let action = VaultAction::FolderDelete { id: id.to_owned() };
        let mut prepared =
            self.prepare_action(&session, caller, action, RevealSlot::Root, None).await?;
        let approved = self.gate_prepared(caller, &intent, &mut prepared).await?;
        self.run_action(approved, prepared).await
    }

    async fn batch(
        &self,
        caller: &SessionSlot,
        actions: Vec<VaultAction>,
    ) -> Result<VaultBatchOutcome, VaultToolError> {
        self.batch_with_cap(caller, actions, MAX_ATTACHMENT_BYTES).await
    }
}

impl ProdVaultFacade {
    /// The batch with an explicit total attachment cap. The production entry
    /// passes `MAX_ATTACHMENT_BYTES`; the cap is a parameter so a test can
    /// drive the real refusal with a handful of bytes.
    async fn batch_with_cap(
        &self,
        caller: &SessionSlot,
        actions: Vec<VaultAction>,
        attachment_cap: u64,
    ) -> Result<VaultBatchOutcome, VaultToolError> {
        if actions.is_empty() {
            return Err(VaultToolError::Message(
                "a vault batch takes at least one action".to_owned(),
            ));
        }
        if actions.len() > MAX_BATCH_ACTIONS {
            return Err(VaultToolError::Message(format!(
                "a vault batch takes at most {MAX_BATCH_ACTIONS} actions; this one has {}",
                actions.len()
            )));
        }
        let session = self.session()?;
        let intent = self.begin_intent(caller)?;
        let group = uuid::Uuid::new_v4();
        let mut prepared = Vec::with_capacity(actions.len());
        let mut attachment_bytes = 0u64;
        for (index, action) in actions.into_iter().enumerate() {
            let position = index + 1;
            let tool = action.tool();
            let budget = Some((attachment_cap.saturating_sub(attachment_bytes), attachment_cap));
            let item = self
                .prepare_action(&session, caller, action, RevealSlot::Batch(group), budget)
                .await
                .map_err(|error| VaultToolError::BatchAction {
                    position,
                    tool: tool.as_str(),
                    source: Box::new(error),
                })?;
            attachment_bytes = add_attachment_bytes(
                position,
                tool,
                attachment_bytes,
                item.attachment_bytes(),
                attachment_cap,
            )?;
            prepared.push(item);
        }
        let approval = self.gate_batch(caller, &intent, &session, &mut prepared).await?;
        let mut results = Vec::with_capacity(prepared.len());
        for item in prepared {
            let tool = item.tool;
            let summary = item.draft.summary.clone();
            let approved = Approved {
                asks: Arc::clone(&self.asks),
                session: Arc::clone(&approval.session),
                keys: Arc::clone(&approval.keys),
                caller: caller.clone(),
                tool,
                item_id: item.draft.item_id.clone(),
                item_name: item.draft.item_name.clone(),
                field: item.draft.field.clone(),
            };
            let result = if self.reloaded(&approval.session) {
                approved
                    .fail::<Value>(VaultToolError::Message(SESSION_CHANGED.to_owned()))
                    .map_err(|error| error.to_string())
            } else {
                self.run_action(approved, item).await.map_err(|error| error.to_string())
            };
            results.push(BatchItemOutcome { tool, summary, result });
        }
        Ok(VaultBatchOutcome { results })
    }

    /// The metadata hits for one query: name, username and URIs are decrypted,
    /// and nothing else is. Trashed items are skipped, as a vault search does.
    /// A field the item's key cannot decrypt draws `(unreadable)`; a stale
    /// key lock the session instead.
    fn search_items(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        keys: &Unlocked,
        sync: &SyncData,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>, VaultToolError> {
        let needle = query.trim().to_lowercase();
        let mut items = Vec::new();
        for cipher in &sync.ciphers {
            if cipher.get("deletedDate").and_then(Value::as_str).is_some() {
                continue;
            }
            let item = cipher.get("id").and_then(Value::as_str);
            let name = self.fallback_or_lock(
                session,
                caller,
                item,
                decrypt_name(keys, cipher),
                "(unreadable)".to_owned(),
            )?;
            let username = self.decrypt_username(session, caller, item, keys, cipher)?;
            let uris = self.decrypt_uris(session, caller, item, keys, cipher)?;
            let hit = needle.is_empty()
                || name.to_lowercase().contains(&needle)
                || username.as_deref().is_some_and(|u| u.to_lowercase().contains(&needle))
                || uris.iter().any(|uri| uri.to_lowercase().contains(&needle));
            if !hit {
                continue;
            }
            let folder = self.folder_name(session, caller, item, keys, sync, cipher)?;
            items.push(json!({
                "id": cipher.get("id").and_then(Value::as_str),
                "name": name,
                "username": username,
                "uris": uris,
                "folder": folder,
                "collection": Value::Null,
                "updated_at": cipher.get("revisionDate").and_then(Value::as_str),
            }));
            if items.len() >= limit {
                break;
            }
        }
        Ok(items)
    }

    fn decrypt_username(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        item: Option<&str>,
        keys: &Unlocked,
        cipher: &Value,
    ) -> Result<Option<String>, VaultToolError> {
        let Some(enc) = cipher.pointer("/login/username").and_then(Value::as_str) else {
            return Ok(None);
        };
        let value = self.fallback_or_lock(
            session,
            caller,
            item,
            keys.decrypt_item_str(cipher, enc).map_err(VaultToolError::Vault),
            String::new(),
        )?;
        Ok((!value.is_empty()).then_some(value))
    }

    fn decrypt_uris(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        item: Option<&str>,
        keys: &Unlocked,
        cipher: &Value,
    ) -> Result<Vec<String>, VaultToolError> {
        let mut uris = Vec::new();
        if let Some(list) = cipher.pointer("/login/uris").and_then(Value::as_array) {
            for entry in list {
                if let Some(enc) = entry.get("uri").and_then(Value::as_str) {
                    let uri = self.fallback_or_lock(
                        session,
                        caller,
                        item,
                        keys.decrypt_item_str(cipher, enc).map_err(VaultToolError::Vault),
                        String::new(),
                    )?;
                    if !uri.is_empty() {
                        uris.push(uri);
                    }
                }
            }
        }
        if uris.is_empty()
            && let Some(enc) = cipher.pointer("/login/uri").and_then(Value::as_str)
        {
            let uri = self.fallback_or_lock(
                session,
                caller,
                item,
                keys.decrypt_item_str(cipher, enc).map_err(VaultToolError::Vault),
                String::new(),
            )?;
            if !uri.is_empty() {
                uris.push(uri);
            }
        }
        Ok(uris)
    }

    fn folder_name(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        item: Option<&str>,
        keys: &Unlocked,
        sync: &SyncData,
        cipher: &Value,
    ) -> Result<Option<String>, VaultToolError> {
        let Some(id) = cipher.get("folderId").and_then(Value::as_str) else {
            return Ok(None);
        };
        let Some(folder) = sync.folders.iter().find(|folder| folder.id == id) else {
            return Ok(None);
        };
        let name = self.fallback_or_lock(
            session,
            caller,
            item,
            keys.decrypt_user_str(&folder.name).map_err(VaultToolError::Crypto),
            String::new(),
        )?;
        Ok((!name.is_empty()).then_some(name))
    }

    /// The item's name as it stands after the gate, for a result's label.
    ///
    /// **The label is best-effort; the operation is the truth.** An item
    /// deleted while the card waited fails at the operation itself, so a
    /// failure here is a transient read or an item this session cannot
    /// decrypt, never a reason to report a successful trash or restore as a
    /// failure. The caller answers the card's name then, and keeps it out of
    /// the audit: an unconfirmed name is not recorded as a confirmed one.
    async fn current_name(&self, approved: &Approved, id: &str) -> Option<String> {
        let cipher = match approved.session.get_cipher(id).await {
            Ok(cipher) => cipher,
            Err(error) => {
                tracing::debug!(
                    event_name = "vault_item_name_stale",
                    id,
                    reason = reason_class(&error),
                    "the item's name could not be re-read after the gate; the card's name is answered"
                );
                return None;
            }
        };
        if let Ok(name) = decrypt_name(&approved.keys, &cipher) {
            return Some(name);
        }
        tracing::debug!(
            event_name = "vault_item_name_unreadable",
            id,
            "the item's name could not be read after the gate; the card's name is answered"
        );
        None
    }

    fn item_metadata(
        &self,
        approved: &Approved,
        keys: &Unlocked,
        cipher: &Value,
    ) -> Result<Value, VaultToolError> {
        let session = approved.session.as_ref();
        let caller = &approved.caller;
        let item = cipher.get("id").and_then(Value::as_str);
        let mut metadata = json!({
            "id": item,
            "name": decrypt_name(keys, cipher)?,
            "type": cipher.get("type").and_then(Value::as_u64),
            "folder_id": cipher.get("folderId").and_then(Value::as_str),
            "collection_ids": cipher.get("collectionIds").cloned().unwrap_or(Value::Null),
            "favorite": cipher.get("favorite").and_then(Value::as_bool).unwrap_or(false),
            "revision_date": cipher.get("revisionDate").and_then(Value::as_str),
            "deleted_date": cipher.get("deletedDate").and_then(Value::as_str),
            "attachments": self.attachment_rows(session, caller, item, keys, cipher)?,
        });
        if let Some(username) = self.decrypt_username(session, caller, item, keys, cipher)? {
            metadata["username"] = json!(username);
        }
        let uris = self.decrypt_uris(session, caller, item, keys, cipher)?;
        if !uris.is_empty() {
            metadata["uris"] = json!(uris);
        }
        if let Some(brand) = cipher.pointer("/card/brand").and_then(Value::as_str) {
            let brand = self.fallback_or_lock(
                session,
                caller,
                item,
                keys.decrypt_item_str(cipher, brand).map_err(VaultToolError::Vault),
                String::new(),
            )?;
            if !brand.is_empty() {
                metadata["card_brand"] = json!(brand);
            }
        }
        // **The TOTP block is non-secret**: presence, and the parameters an
        // otpauth URI states. The seed itself never rides the metadata.
        let mut totp = json!({ "present": false });
        if let Some(enc) = cipher.pointer("/login/totp").and_then(Value::as_str) {
            match keys.decrypt_item_str(cipher, enc) {
                Ok(seed) if !seed.is_empty() => {
                    let mut block = json!({ "present": true });
                    if let Some(facts) = crate::vault::crypto::totp_facts(&seed) {
                        if let Some(issuer) = facts.issuer {
                            block["issuer"] = json!(issuer);
                        }
                        if let Some(account) = facts.account {
                            block["account"] = json!(account);
                        }
                        block["digits"] = json!(facts.digits);
                        block["period"] = json!(facts.period);
                        block["algorithm"] = json!(facts.algorithm);
                    }
                    totp = block;
                }
                // An empty seed stores no second factor.
                Ok(_) => {}
                // **A seed this session cannot read is not "no second
                // factor"**: a false absence would tell a caller the item has
                // no TOTP when it has one it could not open. The rest of the
                // metadata read the item with the same key, so a failure here
                // is the field's own, not a stale-key lock.
                Err(_) => {
                    totp = json!({ "present": true, "unreadable": true });
                }
            }
        }
        metadata["totp"] = totp;
        if let Some(factor) = self.factor_field(session, caller, item, keys, cipher)? {
            metadata["factor"] = json!(factor);
        }
        // **The custom-field names, never their values**: a caller can see
        // what an item carries without a reveal.
        let mut names = Vec::new();
        if let Some(fields) = cipher.get("fields").and_then(Value::as_array) {
            for field in fields {
                if let Some(enc) = field.get("name").and_then(Value::as_str) {
                    let name = self.fallback_or_lock(
                        session,
                        caller,
                        item,
                        keys.decrypt_item_str(cipher, enc).map_err(VaultToolError::Vault),
                        String::new(),
                    )?;
                    if !name.is_empty() {
                        names.push(name);
                    }
                }
            }
        }
        metadata["custom_fields"] = json!(names);
        Ok(metadata)
    }

    /// **The site's real second factor**, by the documented custom-field
    /// convention: a field named `2fa` whose value is one of the known
    /// factors. An unknown value reports nothing rather than guessing.
    fn factor_field(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        item: Option<&str>,
        keys: &Unlocked,
        cipher: &Value,
    ) -> Result<Option<String>, VaultToolError> {
        let Some(fields) = cipher.get("fields").and_then(Value::as_array) else {
            return Ok(None);
        };
        for field in fields {
            let name = field
                .get("name")
                .and_then(Value::as_str)
                .map(|enc| {
                    self.fallback_or_lock(
                        session,
                        caller,
                        item,
                        keys.decrypt_item_str(cipher, enc).map_err(VaultToolError::Vault),
                        String::new(),
                    )
                })
                .transpose()?;
            if name.as_deref() != Some("2fa") {
                continue;
            }
            let value = field
                .get("value")
                .and_then(Value::as_str)
                .map(|enc| {
                    self.fallback_or_lock(
                        session,
                        caller,
                        item,
                        keys.decrypt_item_str(cipher, enc).map_err(VaultToolError::Vault),
                        String::new(),
                    )
                })
                .transpose()?;
            let factor = value.unwrap_or_default().trim().to_lowercase();
            return Ok(matches!(factor.as_str(), "totp" | "sms" | "passkey" | "push" | "recovery")
                .then_some(factor));
        }
        Ok(None)
    }

    fn attachment_rows(
        &self,
        session: &VaultSession,
        caller: &SessionSlot,
        item: Option<&str>,
        keys: &Unlocked,
        cipher: &Value,
    ) -> Result<Value, VaultToolError> {
        let Some(list) = cipher.get("attachments").and_then(Value::as_array) else {
            return Ok(Value::Array(Vec::new()));
        };
        let mut rows = Vec::new();
        for attachment in list {
            let name = match attachment.get("fileName").and_then(Value::as_str) {
                Some(enc) => self.fallback_or_lock(
                    session,
                    caller,
                    item,
                    keys.decrypt_item_str(cipher, enc).map_err(VaultToolError::Vault),
                    "(unreadable)".to_owned(),
                )?,
                None => "(unreadable)".to_owned(),
            };
            rows.push(json!({
                "id": attachment.get("id").and_then(Value::as_str),
                "file_name": name,
                "size": attachment.get("size").and_then(Value::as_u64),
            }));
        }
        Ok(Value::Array(rows))
    }
}

fn decrypt_name(keys: &Unlocked, cipher: &Value) -> Result<String, VaultToolError> {
    let enc = cipher
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| VaultToolError::Message("the item has no name".to_owned()))?;
    Ok(keys.decrypt_item_str(cipher, enc)?)
}

fn attachment_named(
    keys: &Unlocked,
    cipher: &Value,
    attachment_id: &str,
) -> Result<(String, u64), VaultToolError> {
    let list = cipher
        .get("attachments")
        .and_then(Value::as_array)
        .ok_or_else(|| VaultToolError::Message("the item has no attachments".to_owned()))?;
    let attachment = list
        .iter()
        .find(|attachment| attachment.get("id").and_then(Value::as_str) == Some(attachment_id))
        .ok_or_else(|| {
            VaultToolError::Message(format!("the item has no attachment '{attachment_id}'"))
        })?;
    let name = match attachment.get("fileName").and_then(Value::as_str) {
        Some(enc) => match keys.decrypt_item_str(cipher, enc) {
            Ok(name) => name,
            // A card can still draw the size for a file whose key did not
            // unlock; that is a display gap, not a stale-key failure.
            Err(VaultError::MissingKey(_)) => "(unreadable)".to_owned(),
            Err(error) => return Err(VaultToolError::Vault(error)),
        },
        None => "(unreadable)".to_owned(),
    };
    let size = attachment.get("size").and_then(Value::as_u64).unwrap_or(0);
    Ok((name, size))
}

fn validate_reveal(reveal: Option<&str>) -> Result<(), VaultToolError> {
    let Some(reveal) = reveal else { return Ok(()) };
    if let Some(name) = reveal.strip_prefix("custom:") {
        if name.trim().is_empty() {
            return Err(VaultToolError::Message(
                "the custom field has no name; pass custom:<name>".to_owned(),
            ));
        }
        return Ok(());
    }
    let accepted = matches!(
        reveal,
        "password"
            | "notes"
            | "totp"
            | "card.cardholder"
            | "card.number"
            | "card.expiry"
            | "card.code"
    );
    if accepted {
        Ok(())
    } else {
        Err(VaultToolError::Message(format!(
            "unknown reveal '{reveal}'; use password, notes, totp, custom:<name>, \
             card.cardholder, card.number, card.expiry or card.code"
        )))
    }
}

/// The argument checks a fill runs before it looks anything up: the field is
/// one this family can type, and never the card expiry pair.
fn validate_fill_field(field: &str) -> Result<(), VaultToolError> {
    validate_reveal(Some(field))?;
    // A card's expiry is a month and a year; stringifying the pair into one
    // page field would type something no form reads. Refused before any card
    // parks or any page call runs.
    if field == "card.expiry" {
        return Err(VaultToolError::Message(
            "a card's expiry is two values (month and year) and cannot be typed as one; type \
             it yourself"
                .to_owned(),
        ));
    }
    Ok(())
}

/// One field a reveal writes: the field it answers as, the plain name it
/// lands under, its bytes, and the TOTP window when it is the computed code.
struct RevealFile {
    field: String,
    name: String,
    bytes: Vec<u8>,
    totp: Option<(u64, u64)>,
}

/// Every field of one reveal, computed before the directory is touched so a
/// field that cannot be read fails the call with nothing written.
fn reveal_files(
    keys: &Unlocked,
    cipher: &Value,
    fields: &[String],
) -> Result<Vec<RevealFile>, VaultToolError> {
    let mut taken = Vec::new();
    let mut files = Vec::with_capacity(fields.len());
    for field in fields {
        let name = reveal_file_name(field, &mut taken);
        if field == "totp" {
            let enc = cipher.pointer("/login/totp").and_then(Value::as_str).ok_or_else(|| {
                VaultToolError::Message(
                    "the item has no TOTP seed, so it cannot produce a code".to_owned(),
                )
            })?;
            let seed = keys.decrypt_item_str(cipher, enc)?;
            let totp = crate::vault::crypto::totp_from_uri(&seed, std::time::SystemTime::now())?;
            files.push(RevealFile {
                field: field.clone(),
                name,
                bytes: totp.code.clone().into_bytes(),
                totp: Some((totp.period, totp.remaining)),
            });
            continue;
        }
        let bytes = match reveal_value(keys, cipher, field)? {
            Value::String(text) => text.into_bytes(),
            // A structured value (the card expiry pair) lands as its JSON
            // text: a file cannot carry a nested shape any better.
            other => other.to_string().into_bytes(),
        };
        files.push(RevealFile { field: field.clone(), name, bytes, totp: None });
    }
    Ok(files)
}

/// The tab's origin as a normalised string, refusing a value that is not a
/// URL.
async fn tab_origin(host: &dyn VaultHost, caller: &SessionSlot) -> Result<String, VaultToolError> {
    let reported = host.browser_origin(caller).await.map_err(VaultToolError::Message)?;
    url_origin(&reported).ok_or_else(|| {
        VaultToolError::Message(format!("the tab's origin '{reported}' is not a URL"))
    })
}

/// A URL's origin: scheme, host and port. A value that does not parse has no
/// origin to compare.
fn url_origin(value: &str) -> Option<String> {
    let parsed = url::Url::parse(value.trim()).ok()?;
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    })
}

/// The origin of the item's first URI, or `None` when it names none.
fn item_uri_origins(keys: &Unlocked, cipher: &Value) -> Result<Vec<String>, VaultToolError> {
    let mut uris = Vec::new();
    if let Some(list) = cipher.pointer("/login/uris").and_then(Value::as_array) {
        for entry in list {
            if let Some(enc) = entry.get("uri").and_then(Value::as_str) {
                let uri = keys.decrypt_item_str(cipher, enc)?;
                if !uri.is_empty() {
                    uris.push(uri);
                }
            }
        }
    }
    if uris.is_empty()
        && let Some(enc) = cipher.pointer("/login/uri").and_then(Value::as_str)
    {
        let uri = keys.decrypt_item_str(cipher, enc)?;
        if !uri.is_empty() {
            uris.push(uri);
        }
    }
    // A login usually carries one URI, but the API allows several and any of
    // them is a legitimate tab to fill.
    let mut origins: Vec<String> = Vec::new();
    for uri in &uris {
        if let Some(origin) = url_origin(uri)
            && !origins.contains(&origin)
        {
            origins.push(origin);
        }
    }
    Ok(origins)
}

/// How a card or a refusal names the item's side of the origin comparison.
fn uris_phrase(origins: &[String]) -> String {
    match origins {
        [] => "the item has no URI".to_owned(),
        [one] => format!("the item's URI is {one}"),
        many => format!("the item's URIs are {}", many.join(", ")),
    }
}

/// What a fill card draws: the field, the item and the origins the check
/// compares.
fn fill_summary(
    field: &str,
    name: Option<&str>,
    item_id: &str,
    tab_origin: &str,
    item_origins: &[String],
) -> String {
    let item = match name {
        Some(name) => format!("'{name}'"),
        None => format!("item {item_id}"),
    };
    match item_origins {
        [] => format!("type {field} for {item} into {tab_origin}"),
        origins => {
            format!("type {field} for {item} into {tab_origin} ({})", uris_phrase(origins))
        }
    }
}

/// The value a fill types: a revealed field's text, or the computed TOTP
/// code. It crosses no tool result and no model context; it does reach the
/// browser host and its driver, which type it into the page.
fn fill_value(keys: &Unlocked, cipher: &Value, field: &str) -> Result<String, VaultToolError> {
    if field == "totp" {
        let enc = cipher.pointer("/login/totp").and_then(Value::as_str).ok_or_else(|| {
            VaultToolError::Message(
                "the item has no TOTP seed, so it cannot produce a code".to_owned(),
            )
        })?;
        let seed = keys.decrypt_item_str(cipher, enc)?;
        return Ok(crate::vault::crypto::totp_from_uri(&seed, std::time::SystemTime::now())?.code);
    }
    match reveal_value(keys, cipher, field)? {
        Value::String(text) => Ok(text),
        other => Ok(other.to_string()),
    }
}

/// The plain name one reveal field lands under: its own characters where
/// they are safe, a dash elsewhere, and a suffix when two fields collide.
fn reveal_file_name(field: &str, taken: &mut Vec<String>) -> String {
    let base: String = field
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    let base = base.trim_matches('-').to_owned();
    let base = if base.is_empty() { "value".to_owned() } else { base };
    let mut name = base.clone();
    let mut suffix = 2;
    while taken.contains(&name) {
        name = format!("{base}-{suffix}");
        suffix += 1;
    }
    taken.push(name.clone());
    name
}

fn reveal_value(keys: &Unlocked, cipher: &Value, reveal: &str) -> Result<Value, VaultToolError> {
    match reveal {
        "password" => {
            let enc = cipher
                .pointer("/login/password")
                .and_then(Value::as_str)
                .ok_or_else(|| VaultToolError::Message("the item has no password".to_owned()))?;
            Ok(json!(keys.decrypt_item_str(cipher, enc)?))
        }
        "notes" => {
            let enc = cipher
                .get("notes")
                .and_then(Value::as_str)
                .ok_or_else(|| VaultToolError::Message("the item has no notes".to_owned()))?;
            Ok(json!(keys.decrypt_item_str(cipher, enc)?))
        }
        "card.cardholder" => card_field(keys, cipher, "cardholderName"),
        "card.number" => card_field(keys, cipher, "number"),
        "card.code" => card_field(keys, cipher, "code"),
        "card.expiry" => {
            let month = card_field(keys, cipher, "expMonth")?;
            let year = card_field(keys, cipher, "expYear")?;
            Ok(json!({ "expMonth": month, "expYear": year }))
        }
        custom if custom.starts_with("custom:") => {
            let wanted = &custom["custom:".len()..];
            let fields = cipher.get("fields").and_then(Value::as_array).ok_or_else(|| {
                VaultToolError::Message("the item has no custom fields".to_owned())
            })?;
            for field in fields {
                let name = field
                    .get("name")
                    .and_then(Value::as_str)
                    .map(|enc| keys.decrypt_item_str(cipher, enc))
                    .transpose()?;
                if name.as_deref() == Some(wanted)
                    && let Some(enc) = field.get("value").and_then(Value::as_str)
                {
                    return Ok(json!(keys.decrypt_item_str(cipher, enc)?));
                }
            }
            Err(VaultToolError::Message(format!("the item has no custom field '{wanted}'")))
        }
        other => Err(VaultToolError::Message(format!("unknown reveal '{other}'"))),
    }
}

fn card_field(keys: &Unlocked, cipher: &Value, field: &str) -> Result<Value, VaultToolError> {
    let enc = cipher
        .pointer(&format!("/card/{field}"))
        .and_then(Value::as_str)
        .ok_or_else(|| VaultToolError::Message(format!("the item has no card {field}")))?;
    Ok(json!(keys.decrypt_item_str(cipher, enc)?))
}

/// **The card lists the fields the create actually sets**, named and never
/// drawn as values. A field the item's type cannot carry was refused before
/// the card parked, so every name here applies.
fn masked_create_diff(input: &CreateInput, kind: &str) -> String {
    let mut fields = vec!["name"];
    for (label, set) in [
        ("username", input.username.is_some()),
        ("password", input.password.is_some()),
        ("uri", input.uri.is_some()),
        ("totp", input.totp.is_some()),
        ("notes", input.notes.is_some()),
        ("cardholder", input.cardholder_name.is_some()),
        ("brand", input.brand.is_some()),
        ("card number", input.number.is_some()),
        ("expiry", input.exp_month.is_some() || input.exp_year.is_some()),
        ("CVV", input.code.is_some()),
        ("custom fields", input.custom_fields.as_ref().is_some_and(|fields| !fields.is_empty())),
        ("folder", input.folder_id.is_some()),
    ] {
        if set {
            fields.push(label);
        }
    }
    format!("new {kind}: {}", fields.join(", "))
}

/// Refuse the fields an item's type cannot carry, naming each mismatch: a
/// create that silently dropped one would store an item the caller did not
/// describe.
fn check_create_fields(input: &CreateInput, kind: &str) -> Result<(), VaultToolError> {
    let login_only = [
        ("username", input.username.is_some()),
        ("password", input.password.is_some()),
        ("uri", input.uri.is_some()),
        ("totp", input.totp.is_some()),
    ];
    let card_only = [
        ("cardholder_name", input.cardholder_name.is_some()),
        ("number", input.number.is_some()),
        ("exp_month", input.exp_month.is_some()),
        ("exp_year", input.exp_year.is_some()),
        ("code", input.code.is_some()),
        ("brand", input.brand.is_some()),
    ];
    let mut misplaced: Vec<&str> = Vec::new();
    match kind {
        "note" => {
            for (field, set) in login_only.iter().chain(card_only.iter()) {
                if *set {
                    misplaced.push(field);
                }
            }
        }
        "card" => {
            for (field, set) in login_only {
                if set {
                    misplaced.push(field);
                }
            }
        }
        _ => {
            for (field, set) in card_only {
                if set {
                    misplaced.push(field);
                }
            }
        }
    }
    if misplaced.is_empty() {
        return Ok(());
    }
    let type_name = match kind {
        "note" => "a note",
        "card" => "a card",
        _ => "a login",
    };
    Err(VaultToolError::Message(format!(
        "{type_name} takes no {}; pass the field only where it applies",
        misplaced.join(", ")
    )))
}

/// **The create's item-type rule, on the item as it stands after the gate.**
/// A login takes no card fields, a card no login fields, and a note neither;
/// a file route and an inline value are the same field here, because both
/// arrive in the patch by the time it is applied.
fn check_patch_fields(cipher: &Value, patch: &PatchInput) -> Result<(), VaultToolError> {
    let kind = match cipher.get("type").and_then(Value::as_u64) {
        Some(1) => "login",
        Some(2) => "note",
        Some(3) => "card",
        // **A TOTP seed is a login's field whatever the item's type.** The
        // rule this check replaced refused it on every non-login item, and a
        // type this check has no arm for (4, 5, or absent) is not a login.
        // The other fields are not checked here at all: apply_patch writes
        // them onto whatever type the item carries, and that gap is its own
        // row, not a refusal this comment may claim.
        _ => {
            if patch.totp.is_some() {
                return Err(VaultToolError::Message(
                    "a TOTP seed applies to a login item".to_owned(),
                ));
            }
            return Ok(());
        }
    };
    let login_only = [
        ("username", patch.username.is_some()),
        ("password", patch.password.is_some()),
        ("uri", patch.uri.is_some()),
        ("totp", patch.totp.is_some()),
    ];
    let card_only = [
        ("cardholder_name", patch.cardholder_name.is_some()),
        ("number", patch.number.is_some()),
        ("exp_month", patch.exp_month.is_some()),
        ("exp_year", patch.exp_year.is_some()),
        ("code", patch.code.is_some()),
        ("brand", patch.brand.is_some()),
    ];
    let misplaced: Vec<&str> = match kind {
        "note" => login_only
            .iter()
            .chain(card_only.iter())
            .filter(|(_, set)| *set)
            .map(|(field, _)| *field)
            .collect(),
        "card" => login_only.iter().filter(|(_, set)| *set).map(|(field, _)| *field).collect(),
        _ => card_only.iter().filter(|(_, set)| *set).map(|(field, _)| *field).collect(),
    };
    if misplaced.is_empty() {
        return Ok(());
    }
    let type_name = match kind {
        "note" => "a note",
        "card" => "a card",
        _ => "a login",
    };
    Err(VaultToolError::Message(format!(
        "{type_name} takes no {}; pass the field only where it applies",
        misplaced.join(", ")
    )))
}

fn patch_fields(patch: &PatchInput) -> Vec<&'static str> {
    let mut fields = Vec::new();
    if patch.name.is_some() {
        fields.push("name");
    }
    if patch.username.is_some() {
        fields.push("username");
    }
    if patch.password.is_some() {
        fields.push("password");
    }
    if patch.uri.is_some() {
        fields.push("uri");
    }
    if patch.totp.is_some() {
        fields.push("totp");
    }
    if patch.notes.is_some() {
        fields.push("notes");
    }
    if patch.cardholder_name.is_some()
        || patch.number.is_some()
        || patch.exp_month.is_some()
        || patch.exp_year.is_some()
        || patch.code.is_some()
        || patch.brand.is_some()
    {
        fields.push("card details");
    }
    if patch.folder_id.is_some() {
        fields.push("folder");
    }
    if patch.custom_fields.is_some() {
        fields.push("custom fields");
    }
    fields
}

fn masked_update_diff(changed: &[&str]) -> String {
    if changed.contains(&"password") {
        let mut parts: Vec<&str> =
            changed.iter().copied().filter(|field| *field != "password").collect();
        parts.push("password changed");
        return parts.join(", ");
    }
    if changed.contains(&"card details") {
        let mut parts: Vec<&str> =
            changed.iter().copied().filter(|field| *field != "card details").collect();
        parts.push("card details changed");
        return parts.join(", ");
    }
    changed.join(", ")
}

/// The account id a write stamps on `encryptedFor`. Vaultwarden 1.37
/// deserializes it as a required field and compares it with the token's own
/// user, so a sync that omits it cannot produce a valid write.
fn account_user_id(profile: &Profile) -> Result<String, VaultToolError> {
    profile.id.as_deref().filter(|id| !id.is_empty()).map(str::to_owned).ok_or_else(|| {
        VaultToolError::Message(
            "the vault sync carried no account id, so the item cannot be stamped with encryptedFor"
                .to_owned(),
        )
    })
}

/// A seed that cannot produce a code would store a permanent broken second
/// factor with the card masking the typo, so it is refused before encrypting.
fn check_totp_seed(seed: &str) -> Result<(), VaultToolError> {
    if seed.trim().is_empty() {
        return Err(VaultToolError::Message("the TOTP seed is empty".to_owned()));
    }
    crate::vault::crypto::totp_from_uri(seed, std::time::SystemTime::now()).map(|_| ()).map_err(
        |error| VaultToolError::Message(format!("the TOTP seed cannot produce a code: {error}")),
    )
}

fn build_new_cipher(
    keys: &Unlocked,
    user_id: &str,
    input: &CreateInput,
    kind: &str,
) -> Result<Value, VaultToolError> {
    if input.totp.is_some() && kind != "login" {
        return Err(VaultToolError::Message(format!(
            "a TOTP seed applies to a login item, not a {kind}"
        )));
    }
    let base = Value::Null;
    let mut cipher = json!({
        "type": match kind { "card" => 3, "note" => 2, _ => 1 },
        "name": keys.encrypt_item_str(&base, &input.name)?,
        "favorite": false,
        "reprompt": 0,
        "encryptedFor": user_id,
    });
    if let Some(notes) = &input.notes {
        cipher["notes"] = json!(keys.encrypt_item_str(&base, notes)?);
    }
    if let Some(folder) = &input.folder_id {
        cipher["folderId"] = json!(folder);
    }
    match kind {
        "card" => {
            let mut card = serde_json::Map::new();
            for (field, value) in [
                ("cardholderName", input.cardholder_name.as_ref()),
                ("brand", input.brand.as_ref()),
                ("number", input.number.as_ref()),
                ("expMonth", input.exp_month.as_ref()),
                ("expYear", input.exp_year.as_ref()),
                ("code", input.code.as_ref()),
            ] {
                if let Some(value) = value {
                    card.insert(field.to_owned(), json!(keys.encrypt_item_str(&base, value)?));
                }
            }
            cipher["card"] = Value::Object(card);
        }
        "note" => {
            cipher["secureNote"] = json!({ "type": 0 });
        }
        _ => {
            let mut login = serde_json::Map::new();
            if let Some(username) = &input.username {
                login.insert("username".to_owned(), json!(keys.encrypt_item_str(&base, username)?));
            }
            if let Some(password) = &input.password {
                login.insert("password".to_owned(), json!(keys.encrypt_item_str(&base, password)?));
            }
            if let Some(uri) = &input.uri {
                let encrypted = keys.encrypt_item_str(&base, uri)?;
                login.insert("uri".to_owned(), json!(encrypted));
                login
                    .insert("uris".to_owned(), json!([{ "uri": encrypted, "match": Value::Null }]));
            }
            if let Some(totp) = &input.totp {
                check_totp_seed(totp)?;
                login.insert("totp".to_owned(), json!(keys.encrypt_item_str(&base, totp)?));
            }
            cipher["login"] = Value::Object(login);
        }
    }
    if let Some(fields) = &input.custom_fields {
        cipher["fields"] = custom_fields(keys, &base, fields)?;
    }
    Ok(cipher)
}

fn custom_fields(
    keys: &Unlocked,
    cipher: &Value,
    fields: &[CustomFieldInput],
) -> Result<Value, VaultToolError> {
    let mut rows = Vec::new();
    for field in fields {
        let kind = match field.kind.as_deref() {
            Some("hidden") => 1,
            Some("boolean") => 2,
            _ => 0,
        };
        rows.push(json!({
            "name": keys.encrypt_item_str(cipher, &field.name)?,
            "value": keys.encrypt_item_str(cipher, &field.value)?,
            "type": kind,
        }));
    }
    Ok(Value::Array(rows))
}

fn apply_patch(
    keys: &Unlocked,
    user_id: &str,
    mut cipher: Value,
    patch: &PatchInput,
) -> Result<Value, VaultToolError> {
    // A PUT deserializes the same CipherData a create does, and the fetched
    // cipher does not carry this field, so the update stamps it here. A body
    // that already names its owner keeps it: an organization cipher's value
    // describes the ciphertext, and rewriting it to the personal id would
    // contradict what was encrypted.
    let carried =
        cipher.get("encryptedFor").and_then(Value::as_str).is_some_and(|owner| !owner.is_empty());
    if !carried {
        cipher["encryptedFor"] = json!(user_id);
    }
    check_patch_fields(&cipher, patch)?;
    if let Some(totp) = &patch.totp {
        check_totp_seed(totp)?;
    }
    if let Some(name) = &patch.name {
        cipher["name"] = json!(keys.encrypt_item_str(&cipher, name)?);
    }
    if let Some(notes) = &patch.notes {
        cipher["notes"] = json!(keys.encrypt_item_str(&cipher, notes)?);
    }
    if let Some(folder) = &patch.folder_id {
        cipher["folderId"] = json!(folder);
    }
    if patch.username.is_some()
        || patch.password.is_some()
        || patch.uri.is_some()
        || patch.totp.is_some()
    {
        if cipher.get("login").is_none() {
            cipher["login"] = json!({});
        }
        if let Some(username) = &patch.username {
            cipher["login"]["username"] = json!(keys.encrypt_item_str(&cipher, username)?);
        }
        if let Some(password) = &patch.password {
            cipher["login"]["password"] = json!(keys.encrypt_item_str(&cipher, password)?);
        }
        if let Some(uri) = &patch.uri {
            patch_uri(keys, &mut cipher, uri)?;
        }
        if let Some(totp) = &patch.totp {
            cipher["login"]["totp"] = json!(keys.encrypt_item_str(&cipher, totp)?);
        }
    }
    let card_fields = [
        ("cardholderName", patch.cardholder_name.as_ref()),
        ("brand", patch.brand.as_ref()),
        ("number", patch.number.as_ref()),
        ("expMonth", patch.exp_month.as_ref()),
        ("expYear", patch.exp_year.as_ref()),
        ("code", patch.code.as_ref()),
    ];
    if card_fields.iter().any(|(_, value)| value.is_some()) {
        if cipher.get("card").is_none() {
            cipher["card"] = json!({});
        }
        for (field, value) in card_fields {
            if let Some(value) = value {
                cipher["card"][field] = json!(keys.encrypt_item_str(&cipher, value)?);
            }
        }
    }
    if let Some(fields) = &patch.custom_fields {
        merge_custom_fields(keys, &mut cipher, fields)?;
    }
    Ok(cipher)
}

/// **A fail-closed refusal is not a stale-key signal.** An entry this session
/// cannot read refuses the change with a plain sentence: propagating the
/// crypto error would drop the keys and lock the shared session, which the
/// TOTP metadata read already refuses to do for its own field.
fn unreadable_entry(what: &str) -> VaultToolError {
    VaultToolError::Message(format!("{what} could not be read, so the change was refused"))
}

/// Set a login's primary URI and keep its other URIs: the entry that held
/// the previous primary is replaced, and an entry that held another is
/// untouched. A copy with no matching entry gains the new one at the front.
fn patch_uri(keys: &Unlocked, cipher: &mut Value, uri: &str) -> Result<(), VaultToolError> {
    let previous = cipher
        .pointer("/login/uri")
        .and_then(Value::as_str)
        .map(|enc| keys.decrypt_item_str(cipher, enc))
        .transpose()
        .map_err(|_| unreadable_entry("the item's current URI"))?;
    let encrypted = keys.encrypt_item_str(cipher, uri)?;
    cipher["login"]["uri"] = json!(encrypted);
    let mut uris: Vec<Value> =
        cipher.pointer("/login/uris").and_then(Value::as_array).cloned().unwrap_or_default();
    // **A URI this session cannot read fails the patch**: treating it as no
    // match would append a duplicate and answer `updated: true`.
    let mut matched = None;
    if let Some(previous) = &previous {
        for entry in &mut uris {
            let Some(enc) = entry.get("uri").and_then(Value::as_str) else { continue };
            let value = keys
                .decrypt_item_str(cipher, enc)
                .map_err(|_| unreadable_entry("a URI on the item"))?;
            if &value == previous {
                matched = Some(entry);
                break;
            }
        }
    }
    match matched {
        Some(entry) => entry["uri"] = json!(encrypted),
        None => uris.insert(0, json!({ "uri": encrypted, "match": Value::Null })),
    }
    cipher["login"]["uris"] = Value::Array(uris);
    Ok(())
}

/// Merge a custom-field patch by the field's decrypted name: a named field
/// keeps its place and takes the new value (and the type, when the patch
/// names one); an unnamed field is appended; every field the patch does not
/// name survives.
fn merge_custom_fields(
    keys: &Unlocked,
    cipher: &mut Value,
    patch: &[CustomFieldInput],
) -> Result<(), VaultToolError> {
    let mut rows: Vec<Value> =
        cipher.get("fields").and_then(Value::as_array).cloned().unwrap_or_default();
    for field in patch {
        // **A field name this session cannot read fails the patch**: treating
        // it as no match would append a duplicate and answer `updated: true`.
        let mut index = None;
        for (at, row) in rows.iter().enumerate() {
            let Some(enc) = row.get("name").and_then(Value::as_str) else { continue };
            let name = keys
                .decrypt_item_str(cipher, enc)
                .map_err(|_| unreadable_entry("a custom field's name"))?;
            if name == field.name {
                index = Some(at);
                break;
            }
        }
        let kind = field.kind.as_deref().map(|kind| match kind {
            "hidden" => 1,
            "boolean" => 2,
            _ => 0,
        });
        match index {
            Some(index) => {
                rows[index]["value"] = json!(keys.encrypt_item_str(cipher, &field.value)?);
                if let Some(kind) = kind {
                    rows[index]["type"] = json!(kind);
                }
            }
            None => rows.push(json!({
                "name": keys.encrypt_item_str(cipher, &field.name)?,
                "value": keys.encrypt_item_str(cipher, &field.value)?,
                "type": kind.unwrap_or(0),
            })),
        }
    }
    cipher["fields"] = Value::Array(rows);
    Ok(())
}

fn resolve_destination(
    host: &dyn VaultHost,
    caller: &SessionSlot,
    destination: &str,
) -> Result<PathBuf, VaultToolError> {
    let cwd = host.cwd(caller).ok_or_else(|| {
        VaultToolError::Message("the session has no working directory".to_owned())
    })?;
    let cwd = std::fs::canonicalize(cwd)
        .map_err(|error| VaultToolError::Io(format!("the working directory: {error}")))?;
    let target = Path::new(destination);
    let absolute = if target.is_absolute() { target.to_path_buf() } else { cwd.join(target) };
    let parent = absolute.parent().ok_or_else(|| {
        VaultToolError::Message("the destination has no parent directory".to_owned())
    })?;
    let parent = std::fs::canonicalize(parent)
        .map_err(|error| VaultToolError::Io(format!("the destination directory: {error}")))?;
    if !parent.starts_with(&cwd) {
        return Err(VaultToolError::Message(
            "the destination is outside this session's working directory".to_owned(),
        ));
    }
    let name = absolute
        .file_name()
        .ok_or_else(|| VaultToolError::Message("the destination has no file name".to_owned()))?;
    Ok(parent.join(name))
}

/// Resolve one secret field that may arrive inline or as a path. Inline and
/// file are mutually exclusive so a caller never has to know a precedence
/// rule; a file's single trailing newline is dropped because a generated
/// file ends with one and a password must not carry it. The read runs off
/// the async thread, as the attachment read does, so a blocking file cannot
/// starve a runtime worker.
async fn resolve_credential_file(
    host: &dyn VaultHost,
    caller: &SessionSlot,
    inline: Option<&str>,
    file: Option<&str>,
    field: &str,
) -> Result<Option<String>, VaultToolError> {
    match (inline, file) {
        (Some(_), Some(_)) => Err(VaultToolError::Message(format!(
            "`{field}` and `{field}_file` are both set; pass one"
        ))),
        (Some(value), None) => Ok(Some(value.to_owned())),
        (None, Some(path)) => {
            let what = format!("{field} file");
            let path = resolve_source(host, caller, path, &what)?;
            let read = tokio::task::spawn_blocking(move || read_credential(&path, &what))
                .await
                .map_err(|error| VaultToolError::Io(format!("the {field} file read: {error}")))?;
            Ok(Some(read?))
        }
        (None, None) => Ok(None),
    }
}

/// Custom fields resolved so far while their file inputs are read: every
/// value gathered wipes on drop unless taken out on success, so a later
/// file's refusal leaves no earlier plaintext in freed memory.
struct WipingFields(Vec<CustomFieldInput>);

impl WipingFields {
    fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    fn push(&mut self, field: CustomFieldInput) {
        self.0.push(field);
    }

    fn into_inner(mut self) -> Vec<CustomFieldInput> {
        std::mem::take(&mut self.0)
    }
}

impl Drop for WipingFields {
    fn drop(&mut self) {
        for field in &mut self.0 {
            field.value.zeroize();
        }
    }
}

/// Resolve custom fields whose values arrive from their own files. A value
/// comes from the file through the same reader and the same size cap the
/// other credentials use; the field's name and type are not secrets.
async fn resolve_custom_field_files(
    host: &dyn VaultHost,
    caller: &SessionSlot,
    inline: Option<&Vec<CustomFieldInput>>,
    files: Option<&Vec<CustomFieldFileInput>>,
) -> Result<Option<Vec<CustomFieldInput>>, VaultToolError> {
    match (inline, files) {
        (Some(_), Some(_)) => Err(VaultToolError::Message(
            "`custom_fields` and `custom_fields_files` are both set; pass one".to_owned(),
        )),
        (Some(fields), None) => Ok(Some(fields.clone())),
        (None, Some(files)) => {
            let mut resolved = WipingFields::with_capacity(files.len());
            for field in files {
                let what = format!("custom field '{}' file", field.name);
                let path = resolve_source(host, caller, &field.path, &what)?;
                let read = tokio::task::spawn_blocking(move || read_credential(&path, &what))
                    .await
                    .map_err(|error| {
                        VaultToolError::Io(format!("the {} read: {error}", field.name))
                    })?;
                resolved.push(CustomFieldInput {
                    name: field.name.clone(),
                    value: read?,
                    kind: field.kind.clone(),
                });
            }
            Ok(Some(resolved.into_inner()))
        }
        (None, None) => Ok(None),
    }
}

/// Mint a password in process when the call asks for one. **The value never
/// exists in the caller's context**: it is stored, and the result does not
/// answer it. A generated password and a password source are two answers to
/// one question, refused together.
fn apply_generate(password: &mut Option<String>, generate: bool) -> Result<(), VaultToolError> {
    if !generate {
        return Ok(());
    }
    if password.is_some() {
        return Err(VaultToolError::Message(
            "`generate` and a password source are both set; pass one".to_owned(),
        ));
    }
    *password = Some(bitwarden_crypto::generate_random_alphanumeric(24));
    Ok(())
}

/// A credential file is a small regular file. The path is opened once, with
/// `O_NOFOLLOW | O_NONBLOCK`, and the handle is what is checked and read, so
/// a swap between a stat and a reopen cannot turn it into a blocking FIFO or
/// a symlink out of the tree. The read stops one byte past the cap, so an
/// oversized file is refused without being read whole.
///
/// **The answer is a plain `String` on purpose**: it becomes the request's
/// resolved value and must live until the gate builds the body, so wrapping
/// it would push `Zeroizing` through every write path for a copy that never
/// outlives the call. The secret copies that exist only in flight - the
/// attachment decrypt's chunks and its unpadded tail - are `Zeroizing`.
fn read_credential(path: &Path, what: &str) -> Result<String, VaultToolError> {
    use rustix::fs::{Mode, OFlags};
    use std::io::Read;

    let parent = path
        .parent()
        .ok_or_else(|| VaultToolError::Message(format!("the {what} has no parent directory")))?;
    let name = path
        .file_name()
        .ok_or_else(|| VaultToolError::Message(format!("the {what} has no file name")))?;
    let io =
        |error: rustix::io::Errno| VaultToolError::Io(format!("the {what}: {}", errno_io(error)));
    let expected = std::fs::canonicalize(parent)
        .map_err(|error| VaultToolError::Io(format!("the {what}: {error}")))?;
    let dir =
        rustix::fs::open(&expected, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(io)?;
    let dir = std::fs::File::from(dir);
    verify_dir_path(&dir, &expected, DESTINATION_DIR_CHANGED)?;
    let file = rustix::fs::openat(
        &dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io)?;
    let file = std::fs::File::from(file);
    let metadata =
        file.metadata().map_err(|error| VaultToolError::Io(format!("the {what}: {error}")))?;
    // A FIFO opens without a writer because of O_NONBLOCK, so the handle is
    // checked rather than the path: a reader on a FIFO would never return.
    if !metadata.file_type().is_file() {
        return Err(VaultToolError::Message(format!("the {what} is not a regular file")));
    }
    // **The size is not echoed**: a credential's length is a hint about its
    // content, and the cap is the only fact the caller needs.
    if metadata.len() > MAX_CREDENTIAL_BYTES {
        return Err(VaultToolError::Message(format!(
            "the {what} is over the {MAX_CREDENTIAL_BYTES} byte cap"
        )));
    }
    let mut value = String::new();
    let read = (&file)
        .take(MAX_CREDENTIAL_BYTES + 1)
        .read_to_string(&mut value)
        .map_err(|error| VaultToolError::Io(format!("the {what}: {error}")))?;
    // A `usize` wider than a `u64` cannot be under any cap this small.
    if u64::try_from(read).unwrap_or(MAX_CREDENTIAL_BYTES + 1) > MAX_CREDENTIAL_BYTES {
        return Err(VaultToolError::Message(format!(
            "the {what} is over the {MAX_CREDENTIAL_BYTES} byte cap"
        )));
    }
    if let Some(stripped) = value.strip_suffix("\r\n") {
        value.truncate(stripped.len());
    } else if let Some(stripped) = value.strip_suffix('\n') {
        value.truncate(stripped.len());
    }
    Ok(value)
}

fn resolve_source(
    host: &dyn VaultHost,
    caller: &SessionSlot,
    path: &str,
    what: &str,
) -> Result<PathBuf, VaultToolError> {
    let cwd = host.cwd(caller).ok_or_else(|| {
        VaultToolError::Message("the session has no working directory".to_owned())
    })?;
    let cwd = std::fs::canonicalize(cwd)
        .map_err(|error| VaultToolError::Io(format!("the working directory: {error}")))?;
    let target = Path::new(path);
    let absolute = if target.is_absolute() { target.to_path_buf() } else { cwd.join(target) };
    let source = std::fs::canonicalize(&absolute)
        .map_err(|error| VaultToolError::Io(format!("the {what}: {error}")))?;
    if !source.starts_with(&cwd) {
        return Err(VaultToolError::Message(format!(
            "the {what} is outside this session's working directory"
        )));
    }
    Ok(source)
}

/// The server records the ciphertext's size at upload; a missing size fails
/// closed rather than reading as a match.
fn check_stored_size(stored: Option<u64>, blob_len: usize) -> Result<(), VaultToolError> {
    let Some(stored) = stored else {
        return Err(VaultToolError::Message(
            "the server did not report the stored attachment size".to_owned(),
        ));
    };
    if stored != blob_len as u64 {
        return Err(VaultToolError::Message(format!(
            "the server stored {stored} bytes for a {blob_len} byte blob"
        )));
    }
    Ok(())
}

/// Re-resolve the destination immediately before a write: a parent swapped to
/// a symlink while the card waited must not redirect the write.
fn recheck_destination(
    host: &dyn VaultHost,
    caller: &SessionSlot,
    destination: &str,
    expected: &Path,
) -> Result<PathBuf, VaultToolError> {
    let current = resolve_destination(host, caller, destination)?;
    if current != expected {
        return Err(VaultToolError::Message(
            "the destination changed while the call was parked; nothing was written".to_owned(),
        ));
    }
    Ok(current)
}

/// The name a replace card draws for the attachment it would remove: the
/// decrypted file name when the session could read it, else the id.
fn replacement_label(id: Option<&str>, name: Option<String>) -> Option<String> {
    id.map(|id| name.unwrap_or_else(|| id.to_owned()))
}

/// Read an attachment source: the parent is pinned by its opened descriptor
/// and the file opened relative to it with `O_NOFOLLOW | O_NONBLOCK`, so a
/// swapped symlink or a FIFO can never redirect or block the read; the handle
/// is checked for a regular file and its declared size before any byte is
/// read, then the read itself is bounded one byte past the cap so a file that
/// grows between the two is still refused without being read whole.
fn read_attachment(path: &Path, cap: u64) -> Result<Vec<u8>, VaultToolError> {
    use rustix::fs::{Mode, OFlags};
    use std::io::Read;

    let what = "attachment file";
    let expected = path
        .parent()
        .ok_or_else(|| VaultToolError::Message(format!("the {what} has no parent directory")))?
        .to_path_buf();
    let name = path
        .file_name()
        .ok_or_else(|| VaultToolError::Message(format!("the {what} has no file name")))?;
    let io =
        |error: rustix::io::Errno| VaultToolError::Io(format!("the {what}: {}", errno_io(error)));
    let dir =
        rustix::fs::open(&expected, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).map_err(io)?;
    let dir = std::fs::File::from(dir);
    verify_dir_path(
        &dir,
        &expected,
        "the attachment file's directory changed while it was being read; nothing was read",
    )?;
    let file = rustix::fs::openat(
        &dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io)?;
    let file = std::fs::File::from(file);
    let metadata =
        file.metadata().map_err(|error| VaultToolError::Io(format!("the {what}: {error}")))?;
    if !metadata.file_type().is_file() {
        return Err(VaultToolError::Message(format!("the {what} is not a regular file")));
    }
    let declared = metadata.len();
    if declared > cap {
        return Err(VaultToolError::Message(format!(
            "the {what} is {declared} bytes, over the {cap} byte cap"
        )));
    }
    let mut data = Vec::new();
    (&file)
        .take(cap.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|error| VaultToolError::Io(format!("the {what}: {error}")))?;
    if data.len() as u64 > cap {
        return Err(VaultToolError::Message(format!(
            "the {what} is {} bytes, over the {cap} byte cap",
            data.len()
        )));
    }
    Ok(data)
}

/// A streamed decrypt's temp file, with the verified parent's descriptor kept
/// for the commit: **the final rename goes through this fd**, so a parent
/// swapped for a symlink during a long download cannot redirect the
/// plaintext.
struct PrivateTemp {
    /// The temp's full path, for the cleanup guard and the error text.
    path: PathBuf,
    /// The writer's handle.
    file: std::fs::File,
    /// The verified parent directory the temp was created in.
    dir: std::fs::File,
    /// The temp's name within `dir`.
    name: String,
    /// The destination's name within `dir`.
    final_name: String,
}

/// Create a private temp file beside `final_path` for a streamed decrypt.
/// The parent's descriptor is verified the way the final write's is, so a
/// swapped parent cannot redirect it; the name carries a fresh UUID so only
/// this call can own the file.
fn create_private_temp(final_path: &Path) -> Result<PrivateTemp, VaultToolError> {
    use rustix::fs::{Mode, OFlags};

    let parent = final_path
        .parent()
        .ok_or_else(|| VaultToolError::Message("the destination has no parent".to_owned()))?;
    let name = final_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| VaultToolError::Message("the destination has no file name".to_owned()))?;
    let expected = std::fs::canonicalize(parent)?;
    let dir = rustix::fs::open(&expected, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
        .map_err(errno_io)?;
    let dir = std::fs::File::from(dir);
    verify_dir_path(&dir, &expected, DESTINATION_DIR_CHANGED)?;
    let temp_name = format!(".{name}.forge-{}.tmp", uuid::Uuid::new_v4().simple());
    let file = rustix::fs::openat(
        &dir,
        temp_name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(errno_io)?;
    Ok(PrivateTemp {
        path: expected.join(&temp_name),
        file: std::fs::File::from(file),
        dir,
        name: temp_name,
        final_name: name.to_owned(),
    })
}

/// Move the verified temp to its destination **through the directory
/// descriptor it was created on**. A pathname rename would re-resolve the
/// parent, so a parent swapped for a symlink while the download ran could
/// redirect the plaintext; the fd pins the directory the check covered.
fn commit_private_temp(dir: &std::fs::File, from: &str, to: &str) -> Result<(), VaultToolError> {
    rustix::fs::renameat(dir, from, dir, to).map_err(|error| {
        VaultToolError::Io(format!(
            "the attachment rename: {}",
            std::io::Error::from_raw_os_error(error.raw_os_error())
        ))
    })
}

/// Removes an attachment's temp file unless the rename consumed it. **A
/// dropped future unlinks nothing by itself**, and the plaintext in the temp
/// is unauthenticated until the MAC verifies, so the file goes on every path
/// out of the download.
struct TempAttachment {
    path: PathBuf,
    armed: bool,
}

impl TempAttachment {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    /// The rename landed: the temp is the destination now.
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for TempAttachment {
    fn drop(&mut self) {
        if self.armed {
            crate::vault::reveal::discard_plaintext(&self.path);
        }
    }
}

/// Stream one attachment's ciphertext through the decryptor into `file`,
/// answering the plaintext's size and hash. Nothing is committed here: the
/// caller renames on success and deletes the temp on failure.
async fn write_attachment_stream<S>(
    mut stream: S,
    mut file: tokio::fs::File,
    key: &[u8],
) -> Result<(u64, String), VaultToolError>
where
    S: futures::Stream<Item = Result<Vec<u8>, VaultError>> + Unpin,
{
    use crate::vault::crypto::{ATTACHMENT_HEADER, AttachmentDecryptor};
    use futures::StreamExt as _;
    use tokio::io::AsyncWriteExt as _;

    let mut header = Vec::with_capacity(ATTACHMENT_HEADER);
    let mut pending = None;
    while header.len() < ATTACHMENT_HEADER {
        let Some(chunk) = stream.next().await else {
            return Err(VaultToolError::Message(
                "the attachment ended before its header".to_owned(),
            ));
        };
        let chunk = chunk?;
        let take = (ATTACHMENT_HEADER - header.len()).min(chunk.len());
        header.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            pending = Some(chunk[take..].to_vec());
        }
    }
    let mut decryptor = AttachmentDecryptor::new(&header, key)?;
    let mut size = 0u64;
    if let Some(rest) = pending {
        let plain = decryptor.push(&rest);
        size += plain.len() as u64;
        file.write_all(&plain).await?;
    }
    while let Some(chunk) = stream.next().await {
        let plain = decryptor.push(&chunk?);
        size += plain.len() as u64;
        file.write_all(&plain).await?;
    }
    let (tail, sha256) = decryptor.finish()?;
    size += tail.len() as u64;
    file.write_all(&tail).await?;
    file.flush().await?;
    Ok((size, sha256))
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), VaultToolError> {
    use rustix::fs::{Mode, OFlags};
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let parent = path
        .parent()
        .ok_or_else(|| VaultToolError::Message("the destination has no parent".to_owned()))?;
    let name = path
        .file_name()
        .ok_or_else(|| VaultToolError::Message("the destination has no file name".to_owned()))?;
    // The parent is held as a directory handle and the file is opened
    // relative to it, so the path checked for containment is the one written.
    // The handle is then proven to be the directory the containment check
    // looked at by reading the fd's own path back: a parent swapped between
    // the canonicalize and the open makes the two disagree.
    let expected = std::fs::canonicalize(parent)?;
    let dir = rustix::fs::open(&expected, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
        .map_err(errno_io)?;
    let dir = std::fs::File::from(dir);
    verify_dir_path(&dir, &expected, DESTINATION_DIR_CHANGED)?;
    let file = rustix::fs::openat(
        &dir,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(errno_io)?;
    let mut file = std::fs::File::from(file);
    let metadata = file.metadata()?;
    // A FIFO would block the blocking thread; a device or socket is not an
    // attachment destination either.
    if !metadata.file_type().is_file() {
        return Err(VaultToolError::Message(
            "the destination is not a regular file; refusing to write".to_owned(),
        ));
    }
    // A hard link names bytes outside this tree; truncating through one would
    // write another file's contents. The truncate waits until the link count
    // has been checked.
    if metadata.nlink() > 1 {
        return Err(VaultToolError::Message(
            "the destination is a hard link; refusing to write through it".to_owned(),
        ));
    }
    file.set_len(0)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(())
}

fn errno_io(error: rustix::io::Errno) -> std::io::Error {
    std::io::Error::from_raw_os_error(error.raw_os_error())
}

/// The canonical path of an opened directory, read from the descriptor
/// itself. A platform that cannot answer fails closed.
fn dir_path(dir: &std::fs::File) -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "macos")]
    use std::os::unix::ffi::OsStrExt;

    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/self/fd/{}", dir.as_raw_fd()))
    }
    #[cfg(target_os = "macos")]
    {
        let path = rustix::fs::getpath(dir).map_err(errno_io)?;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes())))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = dir;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this platform cannot read a directory handle's path",
        ))
    }
}

/// The write paths' refusal when a verified directory handle's own path is no
/// longer the canonical directory the containment check approved.
const DESTINATION_DIR_CHANGED: &str =
    "the destination directory changed while the call was parked; nothing was written";

/// The opened directory must be the canonical directory the containment check
/// approved, not merely a path that resolved to it a moment later.
fn verify_dir_path(
    dir: &std::fs::File,
    expected: &Path,
    changed: &str,
) -> Result<(), VaultToolError> {
    if dir_path(dir)? != expected {
        return Err(VaultToolError::Message(changed.to_owned()));
    }
    Ok(())
}

/// A mock facade for the tool tests: records each call and returns a fixed
/// JSON acknowledgment. The error path can be armed for one call. The create
/// input and the update file arguments are recorded so a tool test can prove
/// what the tool handed over.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct MockVaultFacade {
    calls: parking_lot::Mutex<Vec<String>>,
    failure: parking_lot::Mutex<Option<String>>,
    creates: parking_lot::Mutex<Vec<CreateInput>>,
    update_files: parking_lot::Mutex<Vec<WriteFiles>>,
    /// Every fill's `(item, field, target)`, so a dropped target fails a test.
    fills: parking_lot::Mutex<Vec<(String, String, Option<String>)>>,
    /// Every batch's parsed actions, so a tool test can prove what the tool
    /// handed over in order.
    batch_actions: parking_lot::Mutex<Vec<Vec<VaultAction>>>,
    /// One batch item to fail: its zero-based index and the error text.
    batch_item_failure: parking_lot::Mutex<Option<(usize, String)>>,
}

#[cfg(any(test, feature = "testing"))]
impl MockVaultFacade {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn into_arc(self) -> Arc<dyn VaultFacade> {
        Arc::new(self)
    }

    pub fn fail_next(&self, message: impl Into<String>) {
        *self.failure.lock() = Some(message.into());
    }

    /// Make the batch's item at zero-based `index` fail with `message`.
    pub fn fail_batch_item(&self, index: usize, message: impl Into<String>) {
        *self.batch_item_failure.lock() = Some((index, message.into()));
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().clone()
    }

    pub fn creates(&self) -> Vec<CreateInput> {
        self.creates.lock().clone()
    }

    pub fn update_files(&self) -> Vec<WriteFiles> {
        self.update_files.lock().clone()
    }

    pub fn fills(&self) -> Vec<(String, String, Option<String>)> {
        self.fills.lock().clone()
    }

    /// The last batch's actions, cloned for the test's inspection.
    pub fn batch_actions(&self) -> Vec<VaultAction> {
        self.batch_actions.lock().last().cloned().unwrap_or_default()
    }

    fn record(&self, tool: VaultTool) -> Result<Value, VaultToolError> {
        self.calls.lock().push(tool.as_str().to_owned());
        if let Some(message) = self.failure.lock().take() {
            return Err(VaultToolError::Message(message));
        }
        Ok(json!({ "tool": tool.as_str() }))
    }
}

#[cfg(any(test, feature = "testing"))]
#[async_trait]
impl VaultFacade for MockVaultFacade {
    async fn search(
        &self,
        _caller: &SessionSlot,
        _query: &str,
        _limit: Option<usize>,
    ) -> Result<Value, VaultToolError> {
        self.record(VaultTool::Search)
    }
    async fn get(
        &self,
        _caller: &SessionSlot,
        _id: &str,
        _fields: &[String],
    ) -> Result<Value, VaultToolError> {
        self.record(VaultTool::Get)
    }
    async fn create(
        &self,
        _caller: &SessionSlot,
        _input: &CreateInput,
    ) -> Result<Value, VaultToolError> {
        self.creates.lock().push(_input.clone());
        self.record(VaultTool::Create)
    }
    async fn update(
        &self,
        _caller: &SessionSlot,
        _id: &str,
        _patch: &PatchInput,
        files: &WriteFiles,
    ) -> Result<Value, VaultToolError> {
        self.update_files.lock().push(files.clone());
        self.record(VaultTool::Update)
    }
    async fn trash(&self, _caller: &SessionSlot, _id: &str) -> Result<Value, VaultToolError> {
        self.record(VaultTool::Trash)
    }
    async fn restore(&self, _caller: &SessionSlot, _id: &str) -> Result<Value, VaultToolError> {
        self.record(VaultTool::Restore)
    }
    async fn fill(
        &self,
        _caller: &SessionSlot,
        item_id: &str,
        field: &str,
        target: Option<&str>,
    ) -> Result<Value, VaultToolError> {
        self.fills.lock().push((item_id.to_owned(), field.to_owned(), target.map(str::to_owned)));
        self.record(VaultTool::Fill)
    }
    async fn attachment_get(
        &self,
        _caller: &SessionSlot,
        _item_id: &str,
        _attachment_id: &str,
        _destination: &str,
    ) -> Result<Value, VaultToolError> {
        self.record(VaultTool::AttachmentGet)
    }
    async fn attachment_put(
        &self,
        _caller: &SessionSlot,
        _item_id: &str,
        _path: &str,
        _name: Option<&str>,
        _replace_attachment_id: Option<&str>,
    ) -> Result<Value, VaultToolError> {
        self.record(VaultTool::AttachmentPut)
    }
    async fn folder_list(&self, _caller: &SessionSlot) -> Result<Value, VaultToolError> {
        self.record(VaultTool::FolderList)
    }
    async fn folder_create(
        &self,
        _caller: &SessionSlot,
        _name: &str,
    ) -> Result<Value, VaultToolError> {
        self.record(VaultTool::FolderCreate)
    }
    async fn folder_update(
        &self,
        _caller: &SessionSlot,
        _id: &str,
        _name: &str,
    ) -> Result<Value, VaultToolError> {
        self.record(VaultTool::FolderUpdate)
    }
    async fn folder_delete(
        &self,
        _caller: &SessionSlot,
        _id: &str,
    ) -> Result<Value, VaultToolError> {
        self.record(VaultTool::FolderDelete)
    }
    async fn batch(
        &self,
        _caller: &SessionSlot,
        actions: Vec<VaultAction>,
    ) -> Result<VaultBatchOutcome, VaultToolError> {
        let tools: Vec<VaultTool> = actions.iter().map(VaultAction::tool).collect();
        self.batch_actions.lock().push(actions);
        for tool in &tools {
            self.calls.lock().push(tool.as_str().to_owned());
        }
        if let Some(message) = self.failure.lock().take() {
            return Err(VaultToolError::Message(message));
        }
        let item_failure = self.batch_item_failure.lock().take();
        let results = tools
            .into_iter()
            .enumerate()
            .map(|(index, tool)| {
                let result = match &item_failure {
                    Some((failed, message)) if *failed == index => Err(message.clone()),
                    _ => Ok(json!({ "tool": tool.as_str() })),
                };
                BatchItemOutcome { tool, summary: tool.as_str().to_owned(), result }
            })
            .collect();
        Ok(VaultBatchOutcome { results })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::session::{test_install_unlocked, test_session};
    use crate::vault::{VaultConfig, VaultEmit, VaultUpdate};
    use forge_primitives::vault::{VaultAskAnswer, VaultAskDecision, VaultReleased};
    use parking_lot::RwLock;

    /// One fill a test's tab recorded: the selector, the value typed, and the
    /// origin the card approved.
    type RecordedFill = (Option<String>, String, String);

    /// A tracing writer a test can read back, matching ask.rs's own.
    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log capture").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// The host a facade test runs against: the live session handle, the
    /// registry its calls park in, one working directory for every seat, the
    /// tab the fill bridge drives, and the updates the family emitted.
    struct TestHost {
        vault: Arc<RwLock<Option<Arc<VaultSession>>>>,
        asks: Arc<VaultAsks>,
        cwd: PathBuf,
        /// The origin the tab reports, and the fills that reached it.
        origin: Arc<parking_lot::Mutex<String>>,
        fills: Arc<parking_lot::Mutex<Vec<RecordedFill>>>,
        /// Whether the host reports seats live; true unless a test sets it.
        seat_live: std::sync::atomic::AtomicBool,
    }

    impl TestHost {
        fn set_seat_live(&self, live: bool) {
            self.seat_live.store(live, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl VaultHost for TestHost {
        fn session(&self) -> Option<Arc<VaultSession>> {
            self.vault.read().clone()
        }

        fn cwd(&self, _seat: &SessionSlot) -> Option<PathBuf> {
            Some(self.cwd.clone())
        }

        fn seat_live(&self, _seat: &SessionSlot) -> bool {
            self.seat_live.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn browser_origin(&self, _seat: &SessionSlot) -> Result<String, String> {
            Ok(self.origin.lock().clone())
        }

        async fn browser_fill(
            &self,
            _seat: &SessionSlot,
            target: Option<&str>,
            value: &str,
            expected_origin: &str,
        ) -> Result<(), String> {
            self.fills.lock().push((
                target.map(str::to_owned),
                value.to_owned(),
                expected_origin.to_owned(),
            ));
            Ok(())
        }
    }

    /// Sends every update down the channel a test reads, and reports whether
    /// the receiver is still there - the answering-subscriber contract.
    struct ChannelEmit(tokio::sync::mpsc::UnboundedSender<VaultUpdate>);

    impl VaultEmit for ChannelEmit {
        fn emit(&self, update: VaultUpdate) -> bool {
            self.0.send(update).is_ok()
        }
    }

    /// The host's numbering side, which these tests do not examine; the
    /// registry's own tests do.
    struct SilentSink;

    impl forge_primitives::AskSink for SilentSink {
        fn note(&self, _seat: &SessionSlot, _kind: forge_primitives::PendingInteractionKind) {}
        fn resolve(&self, _seat: &SessionSlot, _id: uuid::Uuid) {}
    }

    fn test_host(dir: &Path) -> (Arc<TestHost>, tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>) {
        let vault: Arc<RwLock<Option<Arc<VaultSession>>>> = Arc::new(RwLock::new(None));
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let asks = Arc::new(VaultAsks::new(
            Arc::clone(&vault),
            Arc::new(ChannelEmit(tx)),
            Arc::new(SilentSink),
        ));
        (
            Arc::new(TestHost {
                vault,
                asks,
                cwd: dir.to_path_buf(),
                origin: Arc::new(parking_lot::Mutex::new("https://bank.example".to_owned())),
                fills: Arc::new(parking_lot::Mutex::new(Vec::new())),
                seat_live: std::sync::atomic::AtomicBool::new(true),
            }),
            rx,
        )
    }

    fn facade_for(host: &Arc<TestHost>) -> Arc<ProdVaultFacade> {
        let as_host: Arc<dyn VaultHost> = host.clone();
        Arc::new(ProdVaultFacade::new(Arc::downgrade(&as_host), Arc::clone(&host.asks)))
    }

    fn audit_text(dir: &tempfile::TempDir) -> String {
        std::fs::read_to_string(dir.path().join("vault").join("audit-store.jsonl"))
            .unwrap_or_default()
    }

    fn tool_audit_lines(dir: &tempfile::TempDir) -> Vec<serde_json::Value> {
        audit_text(dir)
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect()
    }

    async fn read_test_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = socket.read(&mut chunk).await.unwrap_or(0);
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(end) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse().ok())
                    .unwrap_or(0);
                if buf.len() >= end + 4 + length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// One cipher read that pauses after the request arrives, so a test can
    /// swap the session while the pre-gate read is held.
    async fn serve_paused_cipher(
        name: String,
    ) -> (std::net::SocketAddr, tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>)
    {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let request = read_test_request(&mut socket).await;
            assert!(
                request.split_whitespace().nth(1) == Some("/api/ciphers/item-1"),
                "unexpected request: {}",
                request.lines().next().unwrap_or_default(),
            );
            let _ = seen_tx.send(());
            let _ = release_rx.await;
            let body = serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": name,
                "login": {},
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        });
        (address, seen_rx, release_tx)
    }

    enum Reply {
        Json(String),
        Bytes(Vec<u8>),
        Status { code: u16, body: String },
    }

    struct Step {
        path: &'static str,
        reply: Reply,
        pause: Option<(tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>)>,
    }

    /// Serve one scripted response per request in order, optionally pausing
    /// after the request arrives so a test can swap state under the call.
    async fn serve_steps(steps: Vec<Step>) -> std::net::SocketAddr {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            for step in steps {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let request = read_test_request(&mut socket).await;
                assert_eq!(
                    request.split_whitespace().nth(1),
                    Some(step.path),
                    "unexpected request: {}",
                    request.lines().next().unwrap_or_default(),
                );
                if let Some((seen, release)) = step.pause {
                    let _ = seen.send(());
                    let _ = release.await;
                }
                let (status, kind, body) = match step.reply {
                    Reply::Json(body) => {
                        ("200 OK".to_owned(), "application/json", body.into_bytes())
                    }
                    Reply::Bytes(body) => ("200 OK".to_owned(), "application/octet-stream", body),
                    Reply::Status { code, body } => {
                        (format!("{code} Error"), "application/json", body.into_bytes())
                    }
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        address
    }

    /// An unlocked thread session with a cwd, pointed at `address`.
    fn unlocked_worker_workspace(
        address: std::net::SocketAddr,
        user_key: crate::vault::crypto::SymmetricCryptoKey,
        user_key_fingerprint: String,
    ) -> (
        Arc<TestHost>,
        Arc<ProdVaultFacade>,
        SessionSlot,
        tempfile::TempDir,
        tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
        Arc<VaultSession>,
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, rx) = test_host(dir.path());
        let caller = SessionSlot::thread("TestOrg", "proj", "vault-test");
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            Arc::new(test_session(&config, Some(dir.path()), "store").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key,
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint,
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&session));
        let facade = facade_for(&workspace);
        (workspace, facade, caller, dir, rx, session)
    }

    fn approve(workspace: &Arc<TestHost>, caller: &SessionSlot, id: uuid::Uuid) {
        assert!(
            workspace.asks.resolve(
                id,
                caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the answer lands on a waiting call",
        );
    }

    /// The failure a write carried, with its "nothing ran" wrapper taken off:
    /// the tests assert the class the operation failed with, while the copy
    /// the tool row carries keeps the prefix.
    fn write_failure(result: Result<Value, VaultToolError>) -> VaultToolError {
        match result.expect_err("the write is refused") {
            VaultToolError::DidNotRun(inner) => *inner,
            other => panic!("a write failure says nothing ran: {other:?}"),
        }
    }

    /// Serve raw HTTP responses in order, for a reply a scripted JSON step
    /// cannot produce - a success status whose body is cut short.
    async fn serve_raw_steps(steps: Vec<(&'static str, Vec<u8>)>) -> std::net::SocketAddr {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            for (path, bytes) in steps {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let request = read_test_request(&mut socket).await;
                assert_eq!(
                    request.split_whitespace().nth(1),
                    Some(path),
                    "unexpected request: {}",
                    request.lines().next().unwrap_or_default(),
                );
                let _ = socket.write_all(&bytes).await;
            }
        });
        address
    }

    /// Serve one response per expected `(path, body)` in order, asserting the
    /// request line names the path the test expected.
    async fn serve_vault(responses: Vec<(&'static str, String)>) -> std::net::SocketAddr {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            for (path, body) in responses {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let request = read_test_request(&mut socket).await;
                assert!(
                    request.split_whitespace().nth(1) == Some(path),
                    "the server expected {path}, got {}",
                    request.lines().next().unwrap_or_default(),
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        address
    }

    fn locked_workspace() -> (
        Arc<TestHost>,
        Arc<ProdVaultFacade>,
        SessionSlot,
        tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
    ) {
        let (workspace, rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("a session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        (workspace, facade, SessionSlot::orchestrator("Default", "forge"), rx)
    }

    async fn parked_draft(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
    ) -> VaultDraft {
        loop {
            // Generous: PBKDF2 unlock runs on the blocking pool, and a loaded
            // machine can keep this off the requester longer than a few seconds.
            let update = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the locked call parks a card")
                .expect("the update stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = update {
                return *draft;
            }
        }
    }

    async fn parked_batch(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
    ) -> VaultBatchDraft {
        loop {
            let update = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the batch parks a card")
                .expect("the update stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = update {
                return *draft;
            }
        }
    }

    /// Await a held call while draining its updates, failing when any card
    /// frame arrives after its answers landed: a new id is a second card,
    /// and an answered id is a spent card re-emitted.
    async fn finish_without_new_cards<T>(
        call: &mut tokio::task::JoinHandle<Result<T, VaultToolError>>,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
        answered: &[uuid::Uuid],
        what: &str,
    ) -> Result<T, VaultToolError> {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut *call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        match frame {
                            Some(VaultUpdate::AskPending { draft, .. }) => {
                                let state = if answered.contains(&draft.id) {
                                    "the spent card was re-emitted"
                                } else {
                                    "a card parked under a new id"
                                };
                                panic!("{state}: {} ({})", draft.id, draft.summary);
                            }
                            Some(VaultUpdate::BatchAskPending { draft, .. }) => {
                                let state = if answered.contains(&draft.id) {
                                    "the spent batch card was re-emitted"
                                } else {
                                    "a batch card parked under a new id"
                                };
                                panic!("{state}: {} ({})", draft.id, draft.summary);
                            }
                            Some(_) => {}
                            None => panic!("the seat stream stays open"),
                        }
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}"))
    }

    /// Assert a batch frame's rows stay key-free: no decrypted item name and
    /// no refilled summary (an item name or URI origins).
    fn assert_batch_rows_key_free(draft: &VaultBatchDraft, what: &str) {
        for row in &draft.actions {
            assert!(row.item_name.is_none(), "{what}: a key-free row names no item: {row:?}");
        }
        let json = serde_json::to_string(draft).expect("serialise the batch draft");
        assert!(!json.contains("bank"), "{what}: the rows carry a decrypted name: {json}");
        assert!(
            !json.contains("the item's URI is"),
            "{what}: the rows carry decrypted URI origins: {json}"
        );
    }

    /// The pieces of a locked session that unlocks with a known master
    /// password, so a locked-batch test can script the unlock and then verify
    /// the writes that follow.
    struct Unlockable {
        user_key: crate::vault::crypto::SymmetricCryptoKey,
        prelogin: String,
        token: String,
        sync: String,
    }

    fn unlockable() -> Unlockable {
        use crate::vault::crypto::derive_master_key;
        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let wrapped = wrapped_user_key.to_string();
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped.clone(),
        })
        .to_string();
        let sync = serde_json::json!({
            "profile": { "key": wrapped, "id": "user-1" },
            "folders": [],
            "ciphers": [],
        })
        .to_string();
        Unlockable { user_key: user_key.0, prelogin, token, sync }
    }

    /// A locked session over `address` with a working directory at `dir`, so
    /// an unlock can be scripted and the writes after it verified.
    fn locked_unlockable_workspace(
        address: std::net::SocketAddr,
        dir: &Path,
    ) -> (
        Arc<TestHost>,
        Arc<ProdVaultFacade>,
        SessionSlot,
        Arc<VaultSession>,
        tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
    ) {
        let (workspace, rx) = test_host(dir);
        let caller = SessionSlot::thread("TestOrg", "proj", "vault-test");
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, Some(dir), "store").expect("a session"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        let facade = facade_for(&workspace);
        (workspace, facade, caller, session, rx)
    }

    fn decline(workspace: &Arc<TestHost>, caller: &SessionSlot, id: uuid::Uuid) {
        assert!(
            workspace.asks.resolve(
                id,
                caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Decline,
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the answer lands on a waiting call",
        );
    }

    fn send_back(workspace: &Arc<TestHost>, caller: &SessionSlot, id: uuid::Uuid, note: &str) {
        assert!(
            workspace.asks.resolve(
                id,
                caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::SendBack { note: note.to_owned() },
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the answer lands on a waiting call",
        );
    }

    fn locked_worker_workspace() -> (
        Arc<TestHost>,
        Arc<ProdVaultFacade>,
        SessionSlot,
        tempfile::TempDir,
        tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, rx) = test_host(dir.path());
        let caller = SessionSlot::thread("TestOrg", "proj", "vault-test");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            Arc::new(test_session(&config, Some(dir.path()), "store").expect("a session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        (workspace, facade, caller, dir, rx)
    }

    async fn held<T, F>(
        workspace: &Arc<TestHost>,
        caller: &SessionSlot,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
        tool: VaultTool,
        call: F,
    ) where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, VaultToolError>> + Send + 'static,
    {
        let task = tokio::spawn(call);
        let draft = parked_draft(rx).await;
        assert_eq!(draft.tool, tool, "the card names the tool that parked");
        decline(workspace, caller, draft.id);
        assert!(
            matches!(task.await.expect("the call finishes"), Err(VaultToolError::Rejected)),
            "{} must not run",
            tool.as_str(),
        );
    }

    /// Every tool parks its own card on a locked session and runs nothing
    /// until the reader answers.
    #[tokio::test]
    async fn every_tool_parks_its_own_card_on_a_locked_session() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("note.txt"), b"hello").expect("the file");

        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::Search, async move {
                f.search(&c, "bank", None).await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::Get, async move {
                f.get(&c, "item-1", &["password".to_owned()]).await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            let input = CreateInput { name: "bank".to_owned(), ..Default::default() };
            held(&workspace, &caller, &mut rx, VaultTool::Create, async move {
                f.create(&c, &input).await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            let patch = PatchInput { password: Some("x".to_owned()), ..Default::default() };
            held(&workspace, &caller, &mut rx, VaultTool::Update, async move {
                f.update(&c, "item-1", &patch, &WriteFiles::default()).await
            })
            .await;
        }
        for (tool, id) in [(VaultTool::Trash, "item-1"), (VaultTool::Restore, "item-1")] {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, tool, async move {
                match tool {
                    VaultTool::Trash => f.trash(&c, id).await,
                    _ => f.restore(&c, id).await,
                }
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::AttachmentGet, async move {
                f.attachment_get(&c, "item-1", "att-1", "out.bin").await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::AttachmentPut, async move {
                f.attachment_put(&c, "item-1", "note.txt", None, None).await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::FolderList, async move {
                f.folder_list(&c).await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::FolderCreate, async move {
                f.folder_create(&c, "folder").await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::FolderUpdate, async move {
                f.folder_update(&c, "folder-id", "renamed").await
            })
            .await;
        }
        {
            let f = Arc::clone(&facade);
            let c = caller.clone();
            held(&workspace, &caller, &mut rx, VaultTool::FolderDelete, async move {
                f.folder_delete(&c, "folder-id").await
            })
            .await;
        }

        let audit = std::fs::read_to_string(dir.path().join("vault").join("audit-store.jsonl"))
            .expect("every decline wrote an audit line");
        assert_eq!(audit.lines().count(), 12, "one line per decision");
        assert!(
            audit.contains("\"field\":\"password\""),
            "the get's reveal field reaches the audit through the gate",
        );
    }

    /// **An audit outcome names the failure's class, never its body.** A
    /// server's words can carry a signed URL or a secret.
    #[test]
    fn an_audit_outcome_names_the_class_not_the_body() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (host, _rx) = test_host(dir.path());
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            Arc::new(test_session(&config, Some(dir.path()), "store").expect("a session"));
        let approved = Approved {
            asks: Arc::clone(&host.asks),
            session,
            keys: Arc::new(Unlocked {
                user_key: crate::vault::crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            }),
            caller: SessionSlot::orchestrator("Default", "forge"),
            tool: VaultTool::Get,
            item_id: None,
            item_name: None,
            field: None,
        };

        let _ = approved.done::<()>(Err(VaultToolError::Vault(VaultError::Api {
            status: 500,
            body: "the body with a signed token".to_owned(),
        })));

        let audit = audit_text(&dir);
        assert!(audit.contains("\"result\":\"failed: api\""), "{audit}");
        assert!(!audit.contains("the body with a signed token"), "{audit}");
    }

    /// The line an approval leaves records the operation's own outcome, not
    /// a claim made before it ran, and the field the gate carried reaches it.
    #[test]
    fn an_approved_call_audits_its_own_outcome() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            Arc::new(test_session(&config, Some(dir.path()), "store").expect("a session"));
        let (host, _rx) = test_host(dir.path());
        let approved = Approved {
            asks: Arc::clone(&host.asks),
            session,
            keys: Arc::new(Unlocked {
                user_key: crate::vault::crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            }),
            caller: SessionSlot::orchestrator("Default", "forge"),
            tool: VaultTool::Get,
            item_id: Some("cipher-id".to_owned()),
            item_name: Some("bank".to_owned()),
            field: Some("password".to_owned()),
        };

        let failed: Result<(), VaultToolError> = Err(VaultToolError::Message("boom".to_owned()));
        let _ = approved.done(failed);
        let _ = approved.done(Ok(()));

        let path = dir.path().join("vault").join("audit-store.jsonl");
        let audit = std::fs::read_to_string(path).expect("the outcome lines");
        let lines: Vec<serde_json::Value> =
            audit.lines().map(|line| serde_json::from_str(line).expect("json")).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["item_id"], "cipher-id");
        assert_eq!(lines[0]["item_name"], "bank");
        assert_eq!(lines[0]["field"], "password");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: boom");
        assert_eq!(lines[1]["result"], "ok", "a success is recorded after the call runs");
    }

    /// A locked session must park the card asking for the password before it
    /// makes any token call. The first call after a forge start is the case:
    /// an error returned before the hold would leave the reader no way to
    /// unlock.
    #[tokio::test]
    async fn a_locked_get_parks_the_unlock_card_before_any_token_call() {
        let (workspace, facade, caller, mut rx) = locked_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.get(&asked, "item-1", &[]).await });

        let draft = parked_draft(&mut rx).await;
        assert!(draft.needs_unlock, "the card asks for the master password");
        assert_eq!(draft.item_id.as_deref(), Some("item-1"));
        assert_eq!(draft.summary, "read metadata for item item-1");

        decline(&workspace, &caller, draft.id);
        assert!(
            matches!(task.await.expect("the call finishes"), Err(VaultToolError::Rejected)),
            "a decline runs nothing"
        );
    }

    /// **A read answers with paths, never values.** One card covers several
    /// fields of one item; every value lands in its own 0600 file inside the
    /// private temp root, the card names that destination, and neither the
    /// result nor the audit carries the secret. The TOTP field is the
    /// computed code, never the seed.
    #[tokio::test]
    async fn a_reveal_answers_paths_and_never_a_value() {
        use std::os::unix::fs::PermissionsExt;

        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": unlocked.encrypt_item_str(&base, "bank").expect("name"),
            "notes": unlocked.encrypt_item_str(&base, "the safe word is swordfish").expect("notes"),
            "login": {
                "password": unlocked.encrypt_item_str(&base, "hunter2").expect("password"),
                "totp": unlocked.encrypt_item_str(&base, "JBSWY3DPEHPK3PXP").expect("seed"),
            },
        });
        // The pre-gate read names the card; the read after the gate is what
        // the values come from.
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, unlocked.user_key.clone(), String::new());

        let asked = caller.clone();
        let task = tokio::spawn(async move {
            facade.get(&asked, "item-1", &["password".to_owned(), "totp".to_owned()]).await
        });
        let draft = parked_draft(&mut rx).await;
        assert_eq!(draft.field.as_deref(), Some("password, totp"), "one card names both fields");
        let destination =
            draft.destination.clone().expect("the card names where the plaintext lands");
        assert!(destination.contains("forge-vault-"), "{destination}");
        approve(&workspace, &caller, draft.id);

        let result = task.await.expect("the call finishes").expect("the reveal");
        let text = result.to_string();
        assert!(!text.contains("hunter2"), "the value never rides the result: {text}");
        assert!(!text.contains("swordfish"), "{text}");
        assert!(!text.contains("JBSWY3DPEHPK3PXP"), "the seed never rides the result: {text}");
        let values = result["values"].as_array().expect("the values are a list");
        assert_eq!(values.len(), 2);

        assert_eq!(values[0]["field"], "password");
        let password_path = values[0]["path"].as_str().expect("a path");
        assert!(password_path.starts_with(&destination), "the file is where the card said");
        assert_eq!(std::fs::read(password_path).expect("the file"), b"hunter2");
        let mode = std::fs::metadata(password_path).expect("mode").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the reveal file is private");

        assert_eq!(values[1]["field"], "totp");
        let code = std::fs::read_to_string(values[1]["path"].as_str().expect("a path"))
            .expect("the code file");
        assert_eq!(code.len(), 6, "the computed code, not the seed: {code}");
        assert!(code.chars().all(|c| c.is_ascii_digit()), "{code}");
        assert_eq!(values[1]["period"], 30);
        assert!(values[1]["remaining"].as_u64().expect("remaining") >= 1);
    }

    /// **A reveal whose directory was cleared while the card waited is
    /// refused.** A lock clears the root, and the plaintext must not land in
    /// a new directory the card never named.
    #[tokio::test]
    async fn a_reveal_whose_directory_was_cleared_is_refused() {
        use crate::vault::crypto::make_symmetric_key;
        use crate::vault::session::test_install_unlocked;

        let user_key = make_symmetric_key();
        let keys = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("the name"),
            "login": { "password": keys.encrypt_item_str(&base, "hunter2").expect("password") },
        });
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key.clone(), String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let draft = parked_draft(&mut rx).await;
        let destination = draft.destination.clone().expect("the card names the destination");
        // **A lock and an unlock while the card waits**: the directory the
        // card named is gone, and the session is open again.
        session.lock();
        test_install_unlocked(
            &session,
            Unlocked {
                user_key,
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        approve(&workspace, &caller, draft.id);

        let error = call.await.expect("the call finishes").expect_err("the directory moved");
        assert!(error.to_string().contains("the vault locked while the card waited"), "{error}");
        assert!(
            !std::path::Path::new(&destination).exists(),
            "nothing was written under the card's directory",
        );
    }

    /// **A custom reveal answers the field it names, not the first one.** The
    /// requested field is the second of two, so a prefix or ordering bug
    /// cannot pass.
    #[tokio::test]
    async fn a_custom_reveal_answers_the_named_field() {
        let user_key = crate::vault::crypto::make_symmetric_key();
        let keys = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("the name"),
            "login": {},
            "fields": [
                {
                    "name": keys.encrypt_item_str(&base, "pin").expect("name"),
                    "value": keys.encrypt_item_str(&base, "1234").expect("value"),
                    "type": 0,
                },
                {
                    "name": keys.encrypt_item_str(&base, "recovery").expect("name"),
                    "value": keys.encrypt_item_str(&base, "recovery-code").expect("value"),
                    "type": 1,
                },
            ],
        });
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.get(&asked, "item-1", &["custom:recovery".to_owned()]).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes").expect("the reveal");

        let values = result["values"].as_array().expect("the values");
        assert_eq!(values.len(), 1);
        assert_eq!(values[0]["field"], "custom:recovery");
        let path = values[0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), b"recovery-code");
    }

    /// A decline's audit line carries the ending and no note.
    #[tokio::test]
    async fn a_decline_audits_its_ending() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.search(&asked, "bank", None).await });
        let draft = parked_draft(&mut rx).await;
        decline(&workspace, &caller, draft.id);
        assert!(matches!(task.await.expect("finishes"), Err(VaultToolError::Rejected)));

        let audit = audit_text(&dir);
        let line: serde_json::Value =
            serde_json::from_str(audit.lines().next().expect("a line")).expect("json");
        assert_eq!(line["decision"], "decline");
        assert_eq!(line["result"], "not run");
        assert_eq!(line["tool"], "vault__search");
    }

    /// A send-back's audit line records the ending and never the note.
    #[tokio::test]
    async fn a_send_back_audits_its_ending() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.search(&asked, "bank", None).await });
        let draft = parked_draft(&mut rx).await;
        assert!(
            workspace.asks.resolve(
                draft.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::SendBack {
                        note: "the safe word is swordfish".to_owned()
                    },
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the answer lands",
        );
        assert!(matches!(task.await.expect("finishes"), Err(VaultToolError::SentBack { .. })));

        let audit = audit_text(&dir);
        let line: serde_json::Value =
            serde_json::from_str(audit.lines().next().expect("a line")).expect("json");
        assert_eq!(line["decision"], "send_back");
        assert_eq!(line["result"], "not run");
        assert!(!audit.contains("swordfish"), "the note never rides the audit: {audit}");
    }

    /// A metadata read asks for no fields and writes nothing: no reveal
    /// directory, no values, the metadata it always answered.
    #[tokio::test]
    async fn a_get_with_no_fields_answers_metadata_only() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": unlocked.encrypt_item_str(&base, "bank").expect("name"),
            "login": {},
        });
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, unlocked.user_key.clone(), String::new());

        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.get(&asked, "item-1", &[]).await });
        let draft = parked_draft(&mut rx).await;
        assert!(draft.destination.is_none(), "a metadata read writes nothing");
        approve(&workspace, &caller, draft.id);

        let result = task.await.expect("the call finishes").expect("metadata");
        assert_eq!(result["name"], "bank");
        assert!(result.get("values").is_none(), "no values were asked for: {result}");
    }

    /// A custom field named by nothing is refused before any card parks: an
    /// empty name could only ever answer the wrong field.
    #[tokio::test]
    async fn a_custom_reveal_with_no_name_is_refused_before_parking() {
        let (_workspace, facade, caller, mut rx) = locked_workspace();

        let error = facade
            .get(&caller, "item-1", &["custom:".to_owned()])
            .await
            .expect_err("an empty custom name is refused");
        assert!(error.to_string().contains("custom field"), "{error}");
        assert!(rx.try_recv().is_err(), "no card parked for a call that cannot run");
    }

    /// **The write lands on the item as it stands after the gate**, not on
    /// the copy read before the card parked: a change made while the card
    /// waited must not be clobbered by a whole-object PUT.
    #[tokio::test]
    async fn an_update_writes_onto_the_item_as_it_stands_after_the_gate() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let stale = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name.clone(),
            "login": {},
        })
        .to_string();
        let fresh = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
            "passwordHistory": [{ "password": "written-while-the-card-waited" }],
        });
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [fresh],
        })
        .to_string();
        let (address, body) = serve_capture(vec![
            ("/api/ciphers/item-1", stale),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let patch = PatchInput { name: Some("renamed".to_owned()), ..Default::default() };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        call.await.expect("the call finishes").expect("the update");

        let body = body.await.expect("the update body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        assert_eq!(
            body["passwordHistory"][0]["password"], "written-while-the-card-waited",
            "the PUT carries the item as it stood after the gate: {body}",
        );
    }

    /// **An update answers the name as it stands after the gate.** A patch
    /// that renames answers the new name; one that does not answers the
    /// item's current name, never the copy read before the card parked.
    #[tokio::test]
    async fn an_update_answers_the_name_as_it_stands_after_the_gate() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let cipher_with = |name: &str| {
            serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": encrypt_str(name, &user_key).expect("the name"),
                "login": {},
            })
        };

        // A rename answers the new name.
        let stale = cipher_with("old");
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [stale.clone()],
        })
        .to_string();
        let (address, _body) = serve_capture(vec![
            ("/api/ciphers/item-1", stale.to_string()),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        let patch = PatchInput { name: Some("renamed".to_owned()), ..Default::default() };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let updated = call.await.expect("the call finishes").expect("the update");
        assert_eq!(updated["name"], "renamed", "the patch's new name is answered");

        // A patch that does not rename answers the item's current name.
        let stale = cipher_with("old");
        let fresh = cipher_with("renamed-elsewhere");
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [fresh],
        })
        .to_string();
        let (address, _body) = serve_capture(vec![
            ("/api/ciphers/item-1", stale.to_string()),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        let patch = PatchInput { folder_id: Some("folder-1".to_owned()), ..Default::default() };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let updated = call.await.expect("the call finishes").expect("the update");
        assert_eq!(
            updated["name"], "renamed-elsewhere",
            "the item's current name is answered, not the pre-gate copy",
        );
    }

    /// **A trash answers the name as it stands after the gate**: an item
    /// renamed while the card waited is answered under its current name.
    #[tokio::test]
    async fn a_trash_answers_the_name_as_it_stands_after_the_gate() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let cipher_with = |name: &str| {
            serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": encrypt_str(name, &user_key).expect("the name"),
                "login": {},
            })
        };
        let address = serve_steps(vec![
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher_with("old").to_string()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher_with("renamed").to_string()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1/delete",
                reply: Reply::Json("{}".to_owned()),
                pause: None,
            },
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.trash(&asked, "item-1").await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let trashed = call.await.expect("the call finishes").expect("the trash");
        assert_eq!(trashed["name"], "renamed", "the current name is answered");
    }

    /// **A restore answers the name as it stands after the gate**, the same
    /// rule the trash carries: an item renamed while the card waited is
    /// answered under its current name.
    #[tokio::test]
    async fn a_restore_answers_the_name_as_it_stands_after_the_gate() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let cipher_with = |name: &str| {
            serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": encrypt_str(name, &user_key).expect("the name"),
                "login": {},
            })
        };
        let address = serve_steps(vec![
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher_with("old").to_string()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher_with("renamed").to_string()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1/restore",
                reply: Reply::Json("{}".to_owned()),
                pause: None,
            },
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.restore(&asked, "item-1").await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let restored = call.await.expect("the call finishes").expect("the restore");
        assert_eq!(restored["name"], "renamed", "the current name is answered");
        assert_eq!(restored["restored"], true);
    }

    /// **An unconfirmed name is not audited as a confirmed one.** A trash
    /// whose post-gate read cannot decrypt the name still runs and answers
    /// the card's label, but the audit records no name rather than one a
    /// rename may have made stale.
    #[tokio::test]
    async fn a_trash_with_an_unreadable_fresh_name_audits_no_name() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let foreign = make_symmetric_key();
        let readable = |name: &str| {
            serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": encrypt_str(name, &user_key).expect("the name"),
                "login": {},
            })
        };
        let unreadable = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("renamed", &foreign).expect("a foreign name"),
            "login": {},
        });
        let address = serve_steps(vec![
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(readable("bank").to_string()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(unreadable.to_string()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1/delete",
                reply: Reply::Json("{}".to_owned()),
                pause: None,
            },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = tokio::spawn(async move { facade.trash(&asked, "item-1").await });
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let trashed = call.await.expect("the call finishes").expect("the trash");
        assert_eq!(trashed["name"], "bank", "the card's label answers");

        let audit = audit_text(&dir);
        let line: serde_json::Value = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .find(|line: &serde_json::Value| line.get("tool").is_some())
            .expect("the call's audit line");
        assert_eq!(
            line["item_name"],
            serde_json::Value::Null,
            "no stale name in the audit: {audit}"
        );
    }

    /// An item deleted while the card waited fails the update rather than
    /// re-creating it from a stale copy.
    #[tokio::test]
    async fn an_update_of_an_item_deleted_while_the_card_waited_fails() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let stale = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
        })
        .to_string();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" }, "ciphers": [] })
                .to_string();
        let address =
            serve_capture(vec![("/api/ciphers/item-1", stale), ("/api/sync", sync)]).await.0;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let patch = PatchInput { name: Some("renamed".to_owned()), ..Default::default() };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the item is gone");

        assert!(error.to_string().contains("no longer exists"), "{error}");
    }

    /// A reveal reads the item as it stands after the gate: a value changed
    /// while the card waited is the value written out.
    #[tokio::test]
    async fn a_get_reveals_from_the_item_as_it_stands_after_the_gate() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let cipher_with = |password: &str| {
            serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": encrypt_str("bank", &user_key).expect("the name"),
                "login": { "password": encrypt_str(password, &user_key).expect("password") },
            })
            .to_string()
        };
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher_with("old")),
            ("/api/ciphers/item-1", cipher_with("new")),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes").expect("the reveal");

        let path = result["values"][0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), b"new");
    }

    /// An attachment put re-reads the item after the gate: the fresh copy is
    /// what the attachment is prepared against, so a key that moved while
    /// the card waited is the one that decides.
    #[tokio::test]
    async fn an_attachment_put_reads_the_item_after_the_gate() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let stale = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name.clone(),
            "login": {},
            "attachments": [],
        })
        .to_string();
        // The fresh copy belongs to an organization whose key this session
        // does not hold, so preparing an attachment against it fails. Using
        // the stale copy would reach the slot request instead.
        let fresh = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "organizationId": "org-1",
            "login": {},
            "attachments": [],
        })
        .to_string();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let address = serve_steps(vec![
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(stale), pause: None },
            Step { path: "/api/sync", reply: Reply::Json(sync), pause: None },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(fresh), pause: None },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("upload.txt"), b"content").expect("the upload file");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_put(&asked, "item-1", "upload.txt", None, None).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = write_failure(call.await.expect("the call finishes"));

        assert!(
            matches!(&error, VaultToolError::Vault(VaultError::MissingKey(org)) if org == "org-1"),
            "the attachment was prepared against the fresh copy: {error:?}",
        );
    }

    /// A send-back is not an approval: the note reaches the agent as the
    /// call's own error and no operation runs in the vault.
    #[tokio::test]
    async fn a_send_back_returns_the_note_and_runs_nothing() {
        let (workspace, facade, caller, mut rx) = locked_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.search(&asked, "bank", None).await });

        let draft = parked_draft(&mut rx).await;
        assert!(
            workspace.asks.resolve(
                draft.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::SendBack { note: "use the bank folder".to_owned() },
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the answer lands on a waiting call",
        );

        match task.await.expect("the call finishes") {
            Err(VaultToolError::SentBack { note }) => assert_eq!(note, "use the bank folder"),
            other => panic!("a send-back must not run the search: {other:?}"),
        }
    }

    /// The attachment writer creates a private file and repairs an existing
    /// file's mode, which `mode(0o600)` alone does not do.
    #[test]
    fn write_private_creates_and_repairs_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("note");
        write_private(&path, b"first").expect("write");
        assert_eq!(
            std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777,
            0o600,
            "a new attachment is private",
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        write_private(&path, b"second").expect("write");
        assert_eq!(
            std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777,
            0o600,
            "an existing attachment is repaired to private",
        );
    }

    /// A final-component symlink is refused rather than followed out of the
    /// session's tree.
    #[test]
    fn write_private_refuses_a_final_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        std::fs::write(&target, b"x").expect("target");
        let link = dir.path().join("link");
        symlink(&target, &link).expect("symlink");

        assert!(write_private(&link, b"y").is_err(), "the symlink is not followed");
        assert_eq!(std::fs::read(&target).expect("target read"), b"x", "the target is untouched");
    }

    /// The upload size check is a comparison only when the server reported a
    /// size; a missing size is an error, not a match.
    #[test]
    fn a_missing_upload_size_fails_closed() {
        assert!(check_stored_size(Some(97), 97).is_ok());
        assert!(check_stored_size(Some(96), 97).is_err());
        assert!(check_stored_size(None, 97).is_err(), "a missing size is not a match");
    }

    /// A name patch leaves the fields this version does not model intact and
    /// encrypts the new name with the cipher's own key.
    #[test]
    fn a_name_patch_keeps_the_unmodelled_fields() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let cipher = serde_json::json!({
            "id": "c",
            "type": 1,
            "name": "old",
            "login": { "totp": "seed", "password": "pw" },
            "fields": [{ "name": "n", "value": "v" }],
            "passwordHistory": [{ "password": "old" }],
            "key": null,
        });
        let patch = PatchInput { name: Some("renamed".to_owned()), ..Default::default() };

        let out = apply_patch(&unlocked, "user-1", cipher.clone(), &patch).expect("the patch");
        assert_eq!(out["encryptedFor"], "user-1", "a PUT deserializes the same CipherData");

        // An organization-owned cipher's body names the org; the update must
        // not contradict the ciphertext by rewriting it to the personal id.
        let org = serde_json::json!({
            "id": "c",
            "type": 1,
            "organizationId": "org-1",
            "encryptedFor": "org-1",
            "name": "old",
            "login": {},
        });
        // A folder move needs no crypto, so the owner guard is what is under
        // test rather than the org key this fixture does not hold.
        let move_patch =
            PatchInput { folder_id: Some("folder-1".to_owned()), ..Default::default() };
        let org_out = apply_patch(&unlocked, "user-1", org, &move_patch).expect("the patch");
        assert_eq!(org_out["encryptedFor"], "org-1", "the fetched owner survives");

        assert_eq!(out["login"]["totp"], cipher["login"]["totp"]);
        assert_eq!(out["login"]["password"], cipher["login"]["password"]);
        assert_eq!(out["fields"], cipher["fields"]);
        assert_eq!(out["passwordHistory"], cipher["passwordHistory"]);
        assert_eq!(out["key"], cipher["key"]);
        let name = out["name"].as_str().expect("the name is an EncString");
        assert_eq!(unlocked.decrypt_item_str(&out, name).expect("decrypt"), "renamed");
    }

    /// An approved call over one item, for the metadata tests.
    fn metadata_approved(
        dir: &Path,
        keys: Arc<Unlocked>,
        cipher: &Value,
    ) -> (Arc<ProdVaultFacade>, Approved) {
        let (host, _rx) = test_host(dir);
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("a session"));
        *host.vault.write() = Some(Arc::clone(&session));
        let facade = facade_for(&host);
        let approved = Approved {
            asks: Arc::clone(&host.asks),
            session,
            keys,
            caller: SessionSlot::orchestrator("Default", "forge"),
            tool: VaultTool::Get,
            item_id: cipher.get("id").and_then(Value::as_str).map(str::to_owned),
            item_name: Some("bank".to_owned()),
            field: None,
        };
        (facade, approved)
    }

    /// **The metadata carries a non-secret TOTP block**: the issuer, account,
    /// digits, period and algorithm an otpauth URI states, and never the
    /// seed.
    #[test]
    fn the_metadata_carries_a_non_secret_totp_block() {
        let keys = Arc::new(Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let base = serde_json::json!({});
        let seed = "otpauth://totp/Bank:me@example.com?secret=JBSWY3DPEHPK3PXP&issuer=Bank&digits=8&period=60&algorithm=SHA256";
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("name"),
            "login": { "totp": keys.encrypt_item_str(&base, seed).expect("seed") },
        });
        let (facade, approved) = metadata_approved(dir.path(), Arc::clone(&keys), &cipher);

        let metadata = facade.item_metadata(&approved, &keys, &cipher).expect("metadata");

        assert_eq!(metadata["totp"]["present"], true);
        assert_eq!(metadata["totp"]["issuer"], "Bank");
        assert_eq!(metadata["totp"]["account"], "me@example.com");
        assert_eq!(metadata["totp"]["digits"], 8);
        assert_eq!(metadata["totp"]["period"], 60);
        assert_eq!(metadata["totp"]["algorithm"], "SHA256");
        assert!(!metadata.to_string().contains("JBSWY3DPEHPK3PXP"), "the seed never rides it");
    }

    /// A bare base32 seed reports presence only: it declares no issuer,
    /// account or parameters.
    #[test]
    fn a_bare_seed_reports_only_presence() {
        let keys = Arc::new(Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("name"),
            "login": { "totp": keys.encrypt_item_str(&base, "JBSWY3DPEHPK3PXP").expect("seed") },
        });
        let (facade, approved) = metadata_approved(dir.path(), Arc::clone(&keys), &cipher);

        let metadata = facade.item_metadata(&approved, &keys, &cipher).expect("metadata");

        assert_eq!(metadata["totp"], serde_json::json!({ "present": true }));
    }

    /// An item with no seed says so, so a caller never guesses from absence.
    #[test]
    fn an_item_without_a_seed_reports_totp_absent() {
        let keys = Arc::new(Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("name"),
            "login": {},
        });
        let (facade, approved) = metadata_approved(dir.path(), Arc::clone(&keys), &cipher);

        let metadata = facade.item_metadata(&approved, &keys, &cipher).expect("metadata");

        assert_eq!(metadata["totp"], serde_json::json!({ "present": false }));
    }

    /// **A custom field named `2fa` names the site's real second factor**,
    /// by the documented convention; a value outside the set is ignored.
    #[test]
    fn the_factor_custom_field_names_the_sites_real_factor() {
        let keys = Arc::new(Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let base = serde_json::json!({});
        let cipher_with = |value: &str| {
            serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": keys.encrypt_item_str(&base, "bank").expect("name"),
                "login": {},
                "fields": [{
                    "name": keys.encrypt_item_str(&base, "2fa").expect("name"),
                    "value": keys.encrypt_item_str(&base, value).expect("value"),
                    "type": 0,
                }],
            })
        };

        let cipher = cipher_with("SMS");
        let (facade, approved) = metadata_approved(dir.path(), Arc::clone(&keys), &cipher);
        let metadata = facade.item_metadata(&approved, &keys, &cipher).expect("metadata");
        assert_eq!(metadata["factor"], "sms", "the value is normalised");

        let cipher = cipher_with("carrier pigeon");
        let (facade, approved) = metadata_approved(dir.path(), Arc::clone(&keys), &cipher);
        let metadata = facade.item_metadata(&approved, &keys, &cipher).expect("metadata");
        assert!(metadata.get("factor").is_none(), "an unknown factor is not reported");
    }

    /// **A TOTP seed this session cannot read reports unreadable**, never a
    /// false "no second factor".
    #[test]
    fn an_unreadable_totp_seed_reports_unreadable() {
        let keys = Arc::new(Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let base = serde_json::json!({});
        // The name reads with the session's key; the seed is sealed with a
        // key the item does not hold, so the field alone is unreadable.
        let foreign = crate::vault::crypto::make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("name"),
            "login": {
                "totp": crate::vault::crypto::encrypt_str("JBSWY3DPEHPK3PXP", &foreign)
                    .expect("seed"),
            },
        });
        let (facade, approved) = metadata_approved(dir.path(), Arc::clone(&keys), &cipher);

        let metadata = facade.item_metadata(&approved, &keys, &cipher).expect("metadata");

        assert_eq!(metadata["totp"], json!({ "present": true, "unreadable": true }));
    }

    /// **The metadata lists the custom-field names and never their values**:
    /// a caller can see what an item carries without a reveal.
    #[test]
    fn the_metadata_lists_custom_field_names_without_values() {
        let keys = Arc::new(Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("name"),
            "login": {},
            "fields": [
                {
                    "name": keys.encrypt_item_str(&base, "recovery").expect("name"),
                    "value": keys.encrypt_item_str(&base, "secret-a").expect("value"),
                    "type": 1,
                },
                {
                    "name": keys.encrypt_item_str(&base, "pin").expect("name"),
                    "value": keys.encrypt_item_str(&base, "1234").expect("value"),
                    "type": 0,
                },
            ],
        });
        let (facade, approved) = metadata_approved(dir.path(), Arc::clone(&keys), &cipher);

        let metadata = facade.item_metadata(&approved, &keys, &cipher).expect("metadata");

        assert_eq!(metadata["custom_fields"], json!(["recovery", "pin"]));
        assert!(!metadata.to_string().contains("secret-a"), "a value never rides the metadata");
    }

    /// **A custom-field patch merges by the field's decrypted name**: the
    /// named field takes the new value in place, every field the patch does
    /// not name survives, and a new name is appended.
    #[test]
    fn a_custom_field_patch_merges_by_name() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "c",
            "type": 1,
            "name": unlocked.encrypt_item_str(&base, "bank").expect("name"),
            "login": {},
            "fields": [
                {
                    "name": unlocked.encrypt_item_str(&base, "recovery").expect("name"),
                    "value": unlocked.encrypt_item_str(&base, "old-code").expect("value"),
                    "type": 1,
                },
                {
                    "name": unlocked.encrypt_item_str(&base, "pin").expect("name"),
                    "value": unlocked.encrypt_item_str(&base, "1234").expect("value"),
                    "type": 0,
                },
            ],
        });
        let patch = PatchInput {
            custom_fields: Some(vec![
                CustomFieldInput {
                    name: "recovery".to_owned(),
                    value: "new-code".to_owned(),
                    kind: None,
                },
                CustomFieldInput { name: "backup".to_owned(), value: "b".to_owned(), kind: None },
            ]),
            ..Default::default()
        };

        let out = apply_patch(&unlocked, "user-1", cipher, &patch).expect("the patch");

        let fields = out["fields"].as_array().expect("fields");
        assert_eq!(fields.len(), 3, "the unnamed field survives and the new one is appended");
        let read = |row: &Value, key: &str| {
            let enc = row[key].as_str().expect("an EncString");
            unlocked.decrypt_item_str(&out, enc).expect("decrypt")
        };
        assert_eq!(read(&fields[0], "name"), "recovery");
        assert_eq!(read(&fields[0], "value"), "new-code");
        assert_eq!(fields[0]["type"], 1, "a patch that names no type keeps the field's");
        assert_eq!(read(&fields[1], "name"), "pin");
        assert_eq!(read(&fields[1], "value"), "1234");
        assert_eq!(read(&fields[2], "name"), "backup");
        assert_eq!(read(&fields[2], "value"), "b");
    }

    /// **A URI patch keeps the item's other URIs**: the entry holding the
    /// previous primary is replaced, and every other entry survives.
    #[test]
    fn a_uri_patch_keeps_the_other_uris() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let encrypt = |value: &str| unlocked.encrypt_item_str(&base, value).expect("encrypt");
        let cipher = serde_json::json!({
            "id": "c",
            "type": 1,
            "name": encrypt("bank"),
            "login": {
                "uri": encrypt("https://old.example"),
                "uris": [
                    { "uri": encrypt("https://old.example"), "match": null },
                    { "uri": encrypt("https://other.example"), "match": 1 },
                ],
            },
        });
        let patch =
            PatchInput { uri: Some("https://new.example".to_owned()), ..Default::default() };

        let out = apply_patch(&unlocked, "user-1", cipher, &patch).expect("the patch");

        let uris = out.pointer("/login/uris").and_then(Value::as_array).expect("uris");
        assert_eq!(uris.len(), 2, "the other uri survives");
        let read = |enc: &Value| {
            unlocked.decrypt_item_str(&out, enc.as_str().expect("an EncString")).expect("decrypt")
        };
        assert_eq!(read(&uris[0]["uri"]), "https://new.example", "the primary entry moved");
        assert_eq!(read(&uris[1]["uri"]), "https://other.example");
        assert_eq!(read(&out["login"]["uri"]), "https://new.example");
    }

    /// **A create refuses what the item's type cannot carry**, naming each
    /// mismatch before any card parks: silently dropping the field would
    /// store an item the caller did not describe.
    #[tokio::test]
    async fn a_create_refuses_fields_that_do_not_apply() {
        let (_workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("pw.txt"), b"x").expect("the file");

        let note = CreateInput {
            kind: Some("note".to_owned()),
            name: "memo".to_owned(),
            username: Some("u".to_owned()),
            ..Default::default()
        };
        let bounded =
            tokio::time::timeout(std::time::Duration::from_secs(2), facade.create(&caller, &note))
                .await
                .expect("the refusal answers instead of parking a card");
        let error = bounded.expect_err("a note takes no username");
        assert!(error.to_string().contains("username"), "{error}");
        assert!(error.to_string().contains("note"), "{error}");

        let card = CreateInput {
            kind: Some("card".to_owned()),
            name: "visa".to_owned(),
            password_file: Some("pw.txt".to_owned()),
            ..Default::default()
        };
        let bounded =
            tokio::time::timeout(std::time::Duration::from_secs(2), facade.create(&caller, &card))
                .await
                .expect("the refusal answers instead of parking a card");
        let error = bounded.expect_err("a card takes no password");
        assert!(error.to_string().contains("password"), "{error}");

        let login = CreateInput {
            name: "bank".to_owned(),
            number: Some("4111".to_owned()),
            ..Default::default()
        };
        let bounded =
            tokio::time::timeout(std::time::Duration::from_secs(2), facade.create(&caller, &login))
                .await
                .expect("the refusal answers instead of parking a card");
        let error = bounded.expect_err("a login takes no card fields");
        assert!(error.to_string().contains("number"), "{error}");

        // **A note takes no TOTP seed**: this pins the totp entry in the
        // create-side login-only list by its message, not just its refusal -
        // and the bounded wait makes a deleted entry fail in seconds on the
        // sentence, instead of parking a card and dying on a harness kill.
        let note = CreateInput {
            kind: Some("note".to_owned()),
            name: "memo".to_owned(),
            totp: Some("JBSWY3DPEHPK3PXP".to_owned()),
            ..Default::default()
        };
        let bounded =
            tokio::time::timeout(std::time::Duration::from_secs(2), facade.create(&caller, &note))
                .await
                .expect("the refusal answers instead of parking a card");
        let error = bounded.expect_err("a note takes no totp");
        assert_eq!(error.to_string(), "a note takes no totp; pass the field only where it applies");

        // **A note takes no card number either**: this pins the note arm's
        // card-only chain; without it the builder would drop the field and
        // store an item the caller did not describe.
        let note = CreateInput {
            kind: Some("note".to_owned()),
            name: "memo".to_owned(),
            number: Some("4111".to_owned()),
            ..Default::default()
        };
        let bounded =
            tokio::time::timeout(std::time::Duration::from_secs(2), facade.create(&caller, &note))
                .await
                .expect("the refusal answers instead of parking a card");
        let error = bounded.expect_err("a note takes no number");
        assert_eq!(
            error.to_string(),
            "a note takes no number; pass the field only where it applies"
        );

        assert!(rx.try_recv().is_err(), "no card parked for a create that cannot run");
    }

    /// **The card lists the fields actually set**, never a fixed sentence
    /// about fields the create did not name.
    #[test]
    fn a_create_card_lists_the_fields_actually_set() {
        let login = CreateInput {
            name: "bank".to_owned(),
            username: Some("u".to_owned()),
            password: Some("p".to_owned()),
            totp: Some("JBSWY3DPEHPK3PXP".to_owned()),
            ..Default::default()
        };
        assert_eq!(
            masked_create_diff(&login, "login"),
            "new login: name, username, password, totp",
        );

        let card = CreateInput {
            name: "visa".to_owned(),
            number: Some("4111".to_owned()),
            ..Default::default()
        };
        assert_eq!(masked_create_diff(&card, "card"), "new card: name, card number");

        let note = CreateInput { name: "memo".to_owned(), ..Default::default() };
        assert_eq!(masked_create_diff(&note, "note"), "new note: name");

        let note = CreateInput {
            name: "memo".to_owned(),
            notes: Some("the safe word".to_owned()),
            ..Default::default()
        };
        let diff = masked_create_diff(&note, "note");
        assert_eq!(diff, "new note: name, notes");
        assert!(!diff.contains("safe word"), "the card names fields, never values");

        // A section that will store nothing is not named.
        let empty = CreateInput {
            name: "bank".to_owned(),
            custom_fields: Some(Vec::new()),
            ..Default::default()
        };
        assert_eq!(masked_create_diff(&empty, "login"), "new login: name");
    }

    /// **A URI or field name this session cannot read fails the patch**,
    /// rather than reading as no match, appending a duplicate and answering
    /// `updated: true`.
    #[test]
    fn a_patch_fails_when_an_existing_entry_cannot_be_read() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let foreign = crate::vault::crypto::make_symmetric_key();
        let base = serde_json::json!({});
        let encrypt = |value: &str| unlocked.encrypt_item_str(&base, value).expect("encrypt");
        let cipher = serde_json::json!({
            "id": "c",
            "type": 1,
            "name": encrypt("bank"),
            "login": {
                "uri": encrypt("https://old.example"),
                "uris": [{
                    "uri": crate::vault::crypto::encrypt_str("https://other.example", &foreign)
                        .expect("uri"),
                    "match": null,
                }],
            },
            "fields": [{
                "name": crate::vault::crypto::encrypt_str("recovery", &foreign).expect("name"),
                "value": encrypt("x"),
                "type": 0,
            }],
        });

        let uri_patch =
            PatchInput { uri: Some("https://new.example".to_owned()), ..Default::default() };
        let refused = apply_patch(&unlocked, "user-1", cipher.clone(), &uri_patch)
            .expect_err("an unreadable URI fails the patch");
        // **A plain refusal, not a crypto error**: the crypto class would be
        // read as a stale key and lock the shared session.
        assert!(matches!(refused, VaultToolError::Message(_)), "{refused:?}");
        assert!(refused.to_string().contains("could not be read"), "{refused}");

        let fields_patch = PatchInput {
            custom_fields: Some(vec![CustomFieldInput {
                name: "recovery".to_owned(),
                value: "new".to_owned(),
                kind: None,
            }]),
            ..Default::default()
        };
        let refused = apply_patch(&unlocked, "user-1", cipher, &fields_patch)
            .expect_err("an unreadable field name fails the patch");
        assert!(matches!(refused, VaultToolError::Message(_)), "{refused:?}");
        assert!(refused.to_string().contains("could not be read"), "{refused}");
    }

    /// **An update applies the create's item-type rule.** A login can be
    /// given no card fields and a card no login fields, whether the fields
    /// arrive from a file or inline.
    #[test]
    fn an_update_refuses_fields_the_item_type_does_not_take() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let login = serde_json::json!({ "id": "c", "type": 1, "name": "bank", "login": {} });
        let patch =
            PatchInput { number: Some("4111111111111111".to_owned()), ..Default::default() };
        let refused = apply_patch(&unlocked, "user-1", login, &patch)
            .expect_err("a login takes no card number");
        assert!(refused.to_string().contains("a login takes no number"), "{refused}");

        let card = serde_json::json!({ "id": "c", "type": 3, "name": "travel card", "card": {} });
        let patch = PatchInput { username: Some("someone".to_owned()), ..Default::default() };
        let refused =
            apply_patch(&unlocked, "user-1", card, &patch).expect_err("a card takes no username");
        assert!(refused.to_string().contains("a card takes no username"), "{refused}");

        // **A TOTP seed on a card is refused by the card's own arm**, which
        // pins the totp entry in the login-only list.
        let card = serde_json::json!({ "id": "c", "type": 3, "name": "travel card", "card": {} });
        let patch = PatchInput { totp: Some("JBSWY3DPEHPK3PXP".to_owned()), ..Default::default() };
        let refused =
            apply_patch(&unlocked, "user-1", card, &patch).expect_err("a card takes no totp");
        assert!(refused.to_string().contains("a card takes no totp"), "{refused}");

        // **A TOTP seed is still a login's field on an item whose type this
        // session does not know**: the rule the type check replaced refused
        // it on every non-login item, and the refactor must not widen it.
        let identity = serde_json::json!({ "id": "c", "type": 4, "name": "someone" });
        let patch = PatchInput { totp: Some("JBSWY3DPEHPK3PXP".to_owned()), ..Default::default() };
        let refused = apply_patch(&unlocked, "user-1", identity, &patch)
            .expect_err("a non-login item takes no TOTP seed");
        assert_eq!(refused.to_string(), "a TOTP seed applies to a login item");

        // **A cipher with no type is not a login either**: this pins the
        // arm against a default-the-type mutation.
        let untyped = serde_json::json!({ "id": "c", "name": "someone" });
        let refused = apply_patch(&unlocked, "user-1", untyped, &patch)
            .expect_err("an untyped item takes no TOTP seed");
        assert_eq!(refused.to_string(), "a TOTP seed applies to a login item");
    }

    /// **The builder refuses a TOTP seed on a non-login on its own.** The
    /// create path's field check refuses it before the builder runs, so this
    /// pins the builder's guard directly: a future create path that skipped
    /// the field check must still not store a login's seed on a note.
    #[test]
    fn a_non_login_create_with_a_totp_seed_is_refused_by_the_builder() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let input = CreateInput {
            name: "memo".to_owned(),
            kind: Some("note".to_owned()),
            totp: Some("JBSWY3DPEHPK3PXP".to_owned()),
            ..Default::default()
        };
        let refused = build_new_cipher(&unlocked, "user-1", &input, "note")
            .expect_err("a note takes no seed");
        assert_eq!(refused.to_string(), "a TOTP seed applies to a login item, not a note");
    }

    /// A new login encrypts its fields with the user key and keeps the type
    /// the caller asked for.
    #[test]
    fn a_new_login_encrypts_its_fields() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let input = CreateInput {
            name: "bank".to_owned(),
            username: Some("u".to_owned()),
            password: Some("p".to_owned()),
            ..Default::default()
        };

        let body = build_new_cipher(&unlocked, "user-1", &input, "login").expect("the body");

        assert_eq!(body["type"], 1);
        assert_eq!(body["encryptedFor"], "user-1");
        let name = body["name"].as_str().expect("the name is an EncString");
        assert_eq!(unlocked.decrypt_item_str(&body, name).expect("decrypt"), "bank");
        let username = body.pointer("/login/username").and_then(Value::as_str).expect("username");
        assert_eq!(unlocked.decrypt_item_str(&body, username).expect("decrypt"), "u");
    }

    /// A TOTP seed is storable only once the inputs carry it; it encrypts like
    /// any login field, and a totp-only patch is a change rather than an
    /// empty one.
    #[test]
    fn a_totp_seed_is_stored_and_patched_on_a_login() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let seed = "otpauth://totp/bank?secret=JBSWY3DPEHPK3PXP";
        let input = CreateInput {
            name: "bank".to_owned(),
            totp: Some(seed.to_owned()),
            ..Default::default()
        };

        let body = build_new_cipher(&unlocked, "user-1", &input, "login").expect("the body");
        let stored = body.pointer("/login/totp").and_then(Value::as_str).expect("the seed");
        assert_eq!(unlocked.decrypt_item_str(&body, stored).expect("decrypt"), seed);

        let cipher = serde_json::json!({ "id": "c", "type": 1, "name": "old", "login": {} });
        let patch = PatchInput { totp: Some("JBSWY3DPEHPK3PXP".to_owned()), ..Default::default() };
        assert_eq!(patch_fields(&patch), vec!["totp"], "a totp-only patch changes a field");
        let out = apply_patch(&unlocked, "user-1", cipher, &patch).expect("the patch");
        let stored = out.pointer("/login/totp").and_then(Value::as_str).expect("the seed");
        assert_eq!(unlocked.decrypt_item_str(&out, stored).expect("decrypt"), "JBSWY3DPEHPK3PXP");
    }

    /// A seed that cannot produce a code would store a permanent broken second
    /// factor with the card masking the typo, so it is refused before it is
    /// encrypted. An empty seed decodes as valid base32, so it is named here.
    #[test]
    fn a_totp_seed_that_cannot_produce_a_code_is_refused() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };

        for seed in ["", "not!base32"] {
            let input = CreateInput {
                name: "bank".to_owned(),
                totp: Some(seed.to_owned()),
                ..Default::default()
            };
            let error = build_new_cipher(&unlocked, "user-1", &input, "login")
                .map(|_| ())
                .expect_err(&format!("the create must refuse '{seed}'"));
            assert!(error.to_string().contains("TOTP"), "'{seed}': {error}");

            let cipher = serde_json::json!({ "id": "c", "type": 1, "name": "old", "login": {} });
            let patch = PatchInput { totp: Some(seed.to_owned()), ..Default::default() };
            let error = apply_patch(&unlocked, "user-1", cipher, &patch)
                .map(|_| ())
                .expect_err(&format!("the patch must refuse '{seed}'"));
            assert!(error.to_string().contains("TOTP"), "'{seed}': {error}");
        }
    }

    /// `login.totp` belongs to a login; accepting it on a note or a card
    /// would either vanish or grow a login object on the wrong item.
    #[test]
    fn a_totp_seed_on_a_note_or_card_is_refused() {
        let unlocked = Unlocked {
            user_key: crate::vault::crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let seed = "JBSWY3DPEHPK3PXP";

        for kind in ["note", "card"] {
            let input = CreateInput {
                name: "x".to_owned(),
                totp: Some(seed.to_owned()),
                ..Default::default()
            };
            assert!(
                build_new_cipher(&unlocked, "user-1", &input, kind).is_err(),
                "a {kind} does not take a TOTP seed"
            );
        }
        let card = serde_json::json!({ "id": "c", "type": 3, "name": "old" });
        let patch = PatchInput { totp: Some(seed.to_owned()), ..Default::default() };
        assert!(
            apply_patch(&unlocked, "user-1", card, &patch).is_err(),
            "a card does not take a TOTP seed",
        );
    }

    /// Removing the containment checks would let a prompt-injected call read
    /// `~/.ssh/id_rsa` or write outside the session's tree.
    #[test]
    fn the_attachment_paths_must_stay_inside_the_session_tree() {
        let (workspace, _facade, caller, dir, _rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("ok.txt"), b"x").expect("the file");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret"), b"x").expect("the outside file");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).expect("symlink");

        assert!(resolve_source(workspace.as_ref(), &caller, "ok.txt", "attachment file").is_ok());
        assert!(resolve_destination(workspace.as_ref(), &caller, "out.txt").is_ok());

        for escape in ["../escape.txt", "/etc/hosts", "link/secret"] {
            assert!(
                resolve_source(workspace.as_ref(), &caller, escape, "attachment file").is_err(),
                "the source {escape} escapes the tree",
            );
        }
        for escape in ["../escape.txt", "/tmp/escape.txt", "link/out.txt"] {
            assert!(
                resolve_destination(workspace.as_ref(), &caller, escape).is_err(),
                "the destination {escape} escapes the tree",
            );
        }
        assert!(!outside.path().join("out.txt").exists(), "nothing was written outside");
    }

    /// A replace card names the file it removes when the session could read
    /// it, and falls back to the id only when it could not.
    #[test]
    fn a_replace_card_names_the_file_it_removes() {
        assert_eq!(
            replacement_label(Some("att-1"), Some("old.txt".to_owned())).as_deref(),
            Some("old.txt"),
        );
        assert_eq!(replacement_label(Some("att-1"), None).as_deref(), Some("att-1"));
        assert_eq!(replacement_label(None, Some("old.txt".to_owned())), None);
    }

    /// The source size is checked from metadata before the read, and a file
    /// that grew past the cap between the check and the read is refused too.
    #[test]
    fn an_attachment_source_over_the_cap_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = std::fs::canonicalize(dir.path()).expect("canonical tempdir").join("file");
        std::fs::write(&path, b"five!").expect("the file");

        let error = read_attachment(&path, 4).expect_err("the cap refuses the file");
        assert!(
            error.to_string().contains("the attachment file is 5 bytes, over the 4 byte cap"),
            "{error}"
        );
        assert_eq!(read_attachment(&path, 5).expect("the exact size passes"), b"five!");
    }

    /// A locked attachment-get card cannot name the item, but it must name
    /// where the file would land.
    #[tokio::test]
    async fn a_locked_attachment_get_card_names_its_destination() {
        let (workspace, facade, caller, _dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move {
            facade.attachment_get(&asked, "item-1", "att-1", "out.bin").await
        });

        let draft = parked_draft(&mut rx).await;
        assert!(draft.needs_unlock);
        assert!(draft.item_name.is_none(), "a locked card cannot name the item");
        assert!(
            draft.summary.contains("out.bin"),
            "the card names the destination: {}",
            draft.summary,
        );

        decline(&workspace, &caller, draft.id);
        assert!(matches!(task.await.expect("the call finishes"), Err(VaultToolError::Rejected)));
    }

    /// A `[vault]` reload builds a new session; an approval drawn against the
    /// old account must not run against it.
    #[tokio::test]
    async fn an_approval_does_not_run_after_a_config_reload() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.search(&asked, "bank", None).await });
        let draft = parked_draft(&mut rx).await;

        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        workspace.asks.resolve(
            draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("old password".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let result = task.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        let audit = audit_text(&dir);
        assert!(
            audit.contains("failed: the vault configuration changed"),
            "the mismatch is audited: {audit}",
        );
    }

    /// An approval that carries no password cannot unlock, and the refusal is
    /// audited rather than settling the card silently.
    #[tokio::test]
    async fn a_locked_approval_without_a_password_is_audited() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.search(&asked, "bank", None).await });
        let draft = parked_draft(&mut rx).await;

        workspace.asks.resolve(
            draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            },
        );

        assert!(matches!(task.await.expect("the call finishes"), Err(VaultToolError::Locked)));
        let audit = audit_text(&dir);
        assert!(
            audit.contains("failed: a locked session was approved without the master password"),
            "{audit}",
        );
    }

    /// Approve -> unlock -> rebase, end to end: the first card carries the
    /// password and runs its read in one step, and the second card is
    /// restamped by the unlock and runs without one.
    #[tokio::test]
    async fn an_unlock_rebases_the_other_parked_card_end_to_end() {
        use crate::vault::crypto::{derive_master_key, encrypt_str};

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key.0).expect("encrypting the name"),
            "login": {},
        });
        let prelogin = serde_json::json!({
            "kdf": 0,
            "kdfIterations": 100_000,
        })
        .to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        // Each locked-parked call reads the item twice: the refill after the
        // unlock, then the run's own read.
        let address = serve_vault(vec![
            ("/identity/accounts/prelogin", prelogin),
            ("/identity/connect/token", token),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let first_facade = Arc::clone(&facade);
        let first_caller = caller.clone();
        let first =
            tokio::spawn(async move { first_facade.get(&first_caller, "item-1", &[]).await });
        let first_draft = parked_draft(&mut rx).await;
        assert!(first_draft.needs_unlock, "the first card asks for the password");

        let second_facade = Arc::clone(&facade);
        let second_caller = caller.clone();
        let second =
            tokio::spawn(async move { second_facade.get(&second_caller, "item-1", &[]).await });
        let second_draft = parked_draft(&mut rx).await;
        assert!(second_draft.needs_unlock, "the second card parks while locked too");

        workspace.asks.resolve(
            first_draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        // The unlock runs the first read in one step and restamps the second
        // card as an ordinary approve card; no further card re-parks.
        let restamped = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the unlock pushes the restamped card")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id == second_draft.id
                && !draft.needs_unlock
            {
                break draft;
            }
        };
        assert!(!restamped.needs_unlock, "the unlock restamps the other card");
        let decoded = first.await.expect("the first call finishes").expect("the first read");
        assert_eq!(decoded["name"], "bank");

        workspace.asks.resolve(
            second_draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            },
        );
        let decoded = second.await.expect("the second call finishes").expect("the second read");
        assert_eq!(decoded["name"], "bank");
    }

    /// A start from released material: the card carries the enrolment's
    /// refresh token and the user key instead of the password, and the call
    /// runs exactly as a password unlock leaves it.
    #[tokio::test]
    async fn an_unlock_from_released_material_reaches_the_same_session() {
        use crate::vault::crypto::{derive_master_key, encrypt_str};

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key.0).expect("encrypting the name"),
            "login": {},
        });
        // The redemption answers a rotated refresh token, which the session
        // keeps for its own refreshes.
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "rotated",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let address = serve_vault(vec![
            ("/identity/connect/token", token),
            ("/api/sync", sync),
            // The refill after the unlock, and the run's own read.
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let reader = Arc::clone(&facade);
        let reader_caller = caller.clone();
        let call = tokio::spawn(async move { reader.get(&reader_caller, "item-1", &[]).await });
        let draft = parked_draft(&mut rx).await;
        assert!(draft.needs_unlock, "the locked session asks for an unlock");

        workspace.asks.resolve(
            draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: Some(VaultReleased {
                    refresh_token: "refresh".to_owned(),
                    user_key: user_key.0.to_base64().to_string(),
                }),
            },
        );

        // The gesture unlocks and runs the read in one step: no second card.
        let decoded = call.await.expect("the call finishes").expect("the item is read");
        assert_eq!(decoded["name"], "bank");
        assert!(!session.is_locked(), "the session unlocked from the released material");
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft: reparked, .. } = frame {
                assert_eq!(reparked.id, draft.id, "no second card parks");
            }
        }
    }

    /// **The released door approves too.** A gesture's material unlocks and
    /// runs the call in one step: no second card parks under a fresh id.
    #[tokio::test]
    async fn a_released_approval_unlocks_and_runs_in_one_step() {
        use crate::vault::crypto::{derive_master_key, encrypt_str};

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key.0).expect("the name"),
            "login": { "password": encrypt_str("hunter2", &user_key.0).expect("the password") },
        });
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "released",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let address = serve_vault(vec![
            ("/identity/connect/token", token),
            ("/api/sync", sync),
            // The refill after the unlock, and the run's own read.
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let reader = Arc::clone(&facade);
        let reader_caller = caller.clone();
        let mut call = tokio::spawn(async move {
            reader.get(&reader_caller, "item-1", &["password".to_owned()]).await
        });
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked session asks for the unlock");
        assert!(first.item_name.is_none(), "a locked card cannot name the item");
        assert_eq!(first.summary, "read password for item item-1");

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: Some(VaultReleased {
                    refresh_token: "released".to_owned(),
                    user_key: user_key.0.to_base64().to_string(),
                }),
            },
        );

        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the one-step call completes",
        )
        .await
        .expect("the read runs");
        let path = result["values"][0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), b"hunter2");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card frame is emitted after the approval completes: {frame:?}",
            );
        }
    }

    /// **The first read after an idle expiry succeeds.** The idle lock is
    /// settled before the destination is named: left to the gate, it fired
    /// after the prepare, cleared the very directory the card named, and the
    /// write then failed blaming the card wait.
    #[tokio::test]
    async fn a_read_after_an_idle_expiry_unlocks_then_writes() {
        use crate::vault::crypto::{Unlocked, derive_master_key, encrypt_str};
        use crate::vault::session::{test_install_unlocked, test_set_last_used};

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key.0).expect("the name"),
            "login": { "password": encrypt_str("hunter2", &user_key.0).expect("the password") },
        });
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let address = serve_vault(vec![
            ("/identity/connect/token", token),
            ("/api/sync", sync),
            // The refill after the unlock, and the run's own read.
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(1),
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: user_key.0.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        // Keys present, idle clock past the bound: the state the bug was in.
        test_set_last_used(
            &session,
            std::time::SystemTime::now() - std::time::Duration::from_secs(120),
        );
        *workspace.vault.write() = Some(Arc::clone(&session));
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let reader = Arc::clone(&facade);
        let reader_caller = caller.clone();
        let mut call = tokio::spawn(async move {
            reader.get(&reader_caller, "item-1", &["password".to_owned()]).await
        });
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the idle lock is settled before the card parks");
        assert!(
            first.destination.is_some(),
            "the card names a destination that is still live after the lock",
        );
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: Some(VaultReleased {
                    refresh_token: "refresh".to_owned(),
                    user_key: user_key.0.to_base64().to_string(),
                }),
            },
        );

        // The unlock is the approval: the refill read and the write follow with
        // no second card.
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the one-step call completes",
        )
        .await
        .expect("the read runs");
        let path = result["values"][0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), b"hunter2");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card frame is emitted after the approval completes: {frame:?}",
            );
        }
    }

    /// **Decline and send-back run nothing, even after another call's unlock
    /// rebased the card.** A sibling's unlock restamps the parked card as an
    /// ordinary approve card; declining or sending it back audits `not run`
    /// and runs no operation.
    #[tokio::test]
    async fn a_rebased_card_decline_and_send_back_run_nothing() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());

        let declined_facade = Arc::clone(&facade);
        let declined_caller = caller.clone();
        let declined =
            tokio::spawn(async move { declined_facade.get(&declined_caller, "item-1", &[]).await });
        let declined_draft = parked_draft(&mut rx).await;
        assert!(declined_draft.needs_unlock);

        let sent_facade = Arc::clone(&facade);
        let sent_caller = caller.clone();
        let sent_back =
            tokio::spawn(async move { sent_facade.get(&sent_caller, "item-1", &[]).await });
        let sent_draft = parked_draft(&mut rx).await;
        assert!(sent_draft.needs_unlock);

        let search_facade = Arc::clone(&facade);
        let search_caller = caller.clone();
        let search =
            tokio::spawn(async move { search_facade.search(&search_caller, "bank", None).await });
        let search_draft = parked_draft(&mut rx).await;
        assert!(search_draft.needs_unlock);
        workspace.asks.resolve(
            search_draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        // The sibling's unlock restamps both parked cards without a new id.
        let mut restamped = 0;
        while restamped < 2 {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the unlock restamps the sibling cards")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && (draft.id == declined_draft.id || draft.id == sent_draft.id)
                && !draft.needs_unlock
            {
                restamped += 1;
            }
        }
        let search_result = search.await.expect("the search finishes").expect("the search runs");
        assert_eq!(search_result["items"], serde_json::json!([]));

        decline(&workspace, &caller, declined_draft.id);
        let refused = declined.await.expect("the decline finishes");
        assert!(matches!(refused, Err(VaultToolError::Rejected)), "{refused:?}");
        send_back(&workspace, &caller, sent_draft.id, "not this one");
        let refused = sent_back.await.expect("the send-back finishes");
        assert!(
            matches!(&refused, Err(VaultToolError::SentBack { note }) if note == "not this one"),
            "{refused:?}",
        );

        let lines = tool_audit_lines(&dir);
        let declined_line =
            lines.iter().find(|line| line["decision"] == "decline").expect("a decline line");
        assert_eq!(declined_line["tool"], "vault__get");
        assert_eq!(declined_line["result"], "not run");
        let sent_line =
            lines.iter().find(|line| line["decision"] == "send_back").expect("a send-back line");
        assert_eq!(sent_line["tool"], "vault__get");
        assert_eq!(sent_line["result"], "not run");
        assert_eq!(lines.iter().filter(|line| line["result"] == "not run").count(), 2);
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        assert!(!session.is_locked(), "the unlock the sibling gave stands");
    }

    /// A login cipher for the fill tests: its URI and password encrypted
    /// with `keys`, and no other field.
    fn fill_cipher(keys: &Unlocked, uri: &str, password: &str) -> Value {
        let base = serde_json::json!({});
        let encrypted = keys.encrypt_item_str(&base, uri).expect("the uri");
        serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("the name"),
            "login": {
                "uri": encrypted,
                "uris": [{ "uri": encrypted, "match": null }],
                "password": keys.encrypt_item_str(&base, password).expect("the password"),
            },
        })
    }

    /// **The fill bridge types the value into the tab and answers no value.**
    /// The card names the item, the field and both origins; the value never
    /// crosses a result.
    #[tokio::test]
    async fn a_fill_types_the_value_into_the_tab_and_answers_no_value() {
        let user_key = crate::vault::crypto::make_symmetric_key();
        let keys = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let cipher = fill_cipher(&keys, "https://bank.example/login", "hunter2");
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.fill(&asked, "item-1", "password", Some("#password")).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        assert_eq!(draft.field.as_deref(), Some("password"));
        assert!(draft.summary.contains("https://bank.example"), "{}", draft.summary);
        approve(&workspace, &caller, draft.id);

        let result = call.await.expect("the call finishes").expect("the fill");
        assert_eq!(result["filled"], true);
        assert_eq!(result["field"], "password");
        assert!(!result.to_string().contains("hunter2"), "the value never rides the result");
        assert_eq!(
            workspace.fills.lock().as_slice(),
            [(
                Some("#password".to_owned()),
                "hunter2".to_owned(),
                "https://bank.example".to_owned(),
            )],
            "the typing call carries the origin the card approved",
        );
    }

    /// **The tab's origin must match the item's URI.** A mismatch is refused
    /// before the card parks, naming both origins.
    #[tokio::test]
    async fn a_fill_refuses_a_tab_whose_origin_differs() {
        let user_key = crate::vault::crypto::make_symmetric_key();
        let keys = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let cipher = fill_cipher(&keys, "https://bank.example/login", "hunter2");
        let address = serve_vault(vec![("/api/ciphers/item-1", cipher.to_string())]).await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        *workspace.origin.lock() = "https://evil.example".to_owned();

        let error = facade
            .fill(&caller, "item-1", "password", None)
            .await
            .expect_err("the tab is not the item's origin");
        let text = error.to_string();
        assert!(text.contains("https://evil.example"), "the tab's origin is named: {text}");
        assert!(text.contains("https://bank.example"), "the item's origin is named: {text}");
        assert!(workspace.fills.lock().is_empty(), "nothing was typed");
        assert!(rx.try_recv().is_err(), "no card parked for a fill that cannot run");
    }

    /// An item with no URI has nothing to check the tab against, so a fill is
    /// refused rather than typing blind.
    #[tokio::test]
    async fn a_fill_of_an_item_without_a_uri_is_refused() {
        let user_key = crate::vault::crypto::make_symmetric_key();
        let keys = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("the name"),
            "login": { "password": keys.encrypt_item_str(&base, "hunter2").expect("password") },
        });
        let address = serve_vault(vec![("/api/ciphers/item-1", cipher.to_string())]).await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let error =
            facade.fill(&caller, "item-1", "password", None).await.expect_err("no URI, no fill");
        assert!(error.to_string().contains("URI"), "{error}");
        assert!(workspace.fills.lock().is_empty());
        assert!(rx.try_recv().is_err());
    }

    /// A card's expiry is two values and is refused as a fill field before
    /// any card parks.
    #[tokio::test]
    async fn a_fill_refuses_a_card_expiry() {
        let (_workspace, facade, caller, mut rx) = locked_workspace();

        let error = facade
            .fill(&caller, "item-1", "card.expiry", None)
            .await
            .expect_err("a card's expiry is not a fill field");

        assert!(error.to_string().contains("expiry"), "{error}");
        assert!(rx.try_recv().is_err(), "no card parked for a field that cannot be typed");
    }

    /// **The origin is re-checked immediately before the typing**: a tab that
    /// navigated while the card waited is refused, naming both origins.
    #[tokio::test]
    async fn a_fill_rechecks_the_origin_before_typing() {
        let user_key = crate::vault::crypto::make_symmetric_key();
        let keys = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let cipher = fill_cipher(&keys, "https://bank.example/login", "hunter2");
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.fill(&asked, "item-1", "password", None).await })
        };
        let draft = parked_draft(&mut rx).await;
        *workspace.origin.lock() = "https://evil.example".to_owned();
        approve(&workspace, &caller, draft.id);

        let error = call.await.expect("the call finishes").expect_err("the tab moved");
        let text = error.to_string();
        assert!(text.contains("https://evil.example"), "{text}");
        assert!(text.contains("https://bank.example"), "{text}");
        assert!(workspace.fills.lock().is_empty(), "nothing was typed");
    }

    /// **A fill that starts on a locked session unlocks, checks the origin and
    /// types in one step.** The locked card names the id and the tab only; one
    /// approval with the master password unlocks and types the value, with no
    /// second card.
    #[tokio::test]
    async fn a_locked_fill_unlocks_then_checks_origin_and_types() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "uri": encrypt_str("https://bank.example/login", &unlock.user_key).expect("the uri"),
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The refill after the unlock, then the fill's own re-read.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());

        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.fill(&asked, "item-1", "password", Some("#password")).await
            })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked card asks for the unlock");
        assert!(first.item_name.is_none(), "a locked card cannot name the item");
        assert_eq!(first.summary, "type password for item item-1 into https://bank.example");
        assert_eq!(first.item_id.as_deref(), Some("item-1"));
        assert_eq!(first.field.as_deref(), Some("password"));

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != first.id
                        {
                            panic!("a second card parked under a new id: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the one-step fill completes")
        .expect("the fill runs");
        assert_eq!(result["filled"], true);
        assert_eq!(
            workspace.fills.lock().as_slice(),
            [(
                Some("#password".to_owned()),
                "hunter2".to_owned(),
                "https://bank.example".to_owned(),
            )],
        );
    }

    /// **A locked fill whose origin check fails after the unlock refuses with
    /// no card.** The unlock leaves the session unlocked, nothing is typed,
    /// and the call names both origins.
    #[tokio::test]
    async fn a_locked_fill_origin_mismatch_after_unlock_refuses_without_a_card() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "uri": encrypt_str("https://bank.example/login", &unlock.user_key).expect("the uri"),
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The refill after the unlock, then the fill's own re-read.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        *workspace.origin.lock() = "https://shop.example".to_owned();

        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.fill(&asked, "item-1", "password", None).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        assert_eq!(first.summary, "type password for item item-1 into https://shop.example");

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != first.id
                        {
                            panic!("a card parked after the mismatch: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the one-step fill completes");
        let error = result.expect_err("the tab moved");
        let text = error.to_string();
        assert!(
            text.contains(
                "the tab is on https://shop.example but the item's URI is \
                 https://bank.example; nothing was typed"
            ),
            "{text}"
        );
        assert!(workspace.fills.lock().is_empty(), "nothing was typed");
        assert!(!session.is_locked(), "the unlock stands");
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame {
                assert_eq!(draft.id, first.id, "no card parks after the spent one");
            }
        }
    }

    /// **Every URI the item carries is a valid origin**: a login with a
    /// second URI on the tab's origin fills rather than refusing.
    #[tokio::test]
    async fn a_fill_accepts_any_of_the_items_uri_origins() {
        let user_key = crate::vault::crypto::make_symmetric_key();
        let keys = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({});
        let old = keys.encrypt_item_str(&base, "https://old.example/login").expect("the uri");
        let bank = keys.encrypt_item_str(&base, "https://bank.example/login").expect("the uri");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": keys.encrypt_item_str(&base, "bank").expect("the name"),
            "login": {
                "uri": old.clone(),
                "uris": [
                    { "uri": old, "match": null },
                    { "uri": bank, "match": null },
                ],
                "password": keys.encrypt_item_str(&base, "hunter2").expect("the password"),
            },
        });
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.fill(&asked, "item-1", "password", None).await })
        };
        let draft = parked_draft(&mut rx).await;
        assert!(draft.summary.contains("https://old.example"), "{}", draft.summary);
        assert!(draft.summary.contains("https://bank.example"), "{}", draft.summary);
        approve(&workspace, &caller, draft.id);

        let result = call.await.expect("the call finishes").expect("the fill");
        assert_eq!(result["filled"], true);
        assert_eq!(
            workspace.fills.lock().as_slice(),
            [(None, "hunter2".to_owned(), "https://bank.example".to_owned())],
        );
    }

    /// **A locked folder delete unlocks and names the folder after the run.**
    /// The locked card names only the id; the approval unlocks, the refill
    /// names the folder, and the result and audit line carry the name - with
    /// no second card.
    #[tokio::test]
    async fn a_locked_folder_delete_unlocks_and_names_the_folder_after_the_run() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let folders = serde_json::json!({
            "data": [{
                "id": "folder-1",
                "name": encrypt_str("bank", &unlock.user_key).expect("the folder name"),
            }],
            "object": "list",
            "continuationToken": null,
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The refill's name read, then the delete the approval runs.
            step("/api/folders", Reply::Json(folders)),
            step("/api/folders/folder-1", Reply::Json("{}".to_owned())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());

        let caller_for_call = caller.clone();
        let deleter = Arc::clone(&facade);
        let mut call =
            tokio::spawn(async move { deleter.folder_delete(&caller_for_call, "folder-1").await });
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked card asks for the unlock");
        assert!(first.item_name.is_none(), "a locked card cannot name the folder");
        assert_eq!(first.summary, "delete folder folder-1 (its items move to No Folder)");

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != first.id
                        {
                            panic!("a second card parked under a new id: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the one-step delete completes")
        .expect("the delete runs");
        assert_eq!(result["deleted"], true);
        assert_eq!(result["name"], "bank", "the result names the refilled folder: {result}");
        let lines = tool_audit_lines(&dir);
        let line = lines
            .iter()
            .find(|line| line["tool"] == "vault__folder_delete")
            .expect("a folder delete audit line");
        assert_eq!(line["item_name"], "bank");
        assert_eq!(line["result"], "ok");
    }

    /// **A failed second folder lookup keeps the name a first refill already
    /// decrypted.** The locked folder delete unlocks, the refill names the
    /// folder, the session locks and the retry card runs; the retry's refill
    /// fails its lookup, and the result and audit line still carry the name
    /// the first refill read.
    #[tokio::test]
    async fn a_relocked_folder_delete_keeps_the_refilled_name_when_the_retry_lookup_fails() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let folders = serde_json::json!({
            "data": [{
                "id": "folder-1",
                "name": encrypt_str("bank", &unlock.user_key).expect("the folder name"),
            }],
            "object": "list",
            "continuationToken": null,
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/folders",
                reply: Reply::Json(folders),
                pause: Some((seen, release_rx)),
            },
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Status { code: 500, body: "{}".to_owned() }),
            step("/api/folders/folder-1", Reply::Json("{}".to_owned())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_delete(&asked, "folder-1").await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        assert!(first.item_name.is_none(), "a locked card cannot name the folder");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        session.lock();
        release.send(()).expect("the server answers");
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock);
        assert!(retry.item_name.is_none(), "the retry card is the as-parked draft");
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, retry.id],
            "the delete completes",
        )
        .await
        .expect("the delete runs");
        assert_eq!(result["deleted"], true);
        assert_eq!(
            result["name"], "bank",
            "the refilled name survives the failed second lookup: {result}",
        );
        let lines = tool_audit_lines(&dir);
        assert!(
            lines.iter().any(|line| {
                line["tool"] == "vault__folder_delete"
                    && line["result"]
                        == "failed: the session locked after the operation was approved; the door was lost"
            }),
            "the relock is audited: {}",
            audit_text(&dir),
        );
        let line = lines
            .iter()
            .rev()
            .find(|line| line["tool"] == "vault__folder_delete")
            .expect("a folder delete audit line");
        assert_eq!(line["item_name"], "bank");
        assert_eq!(line["result"], "ok");
    }

    /// **A release whose token reply cannot be read stays spent.** The reply
    /// is malformed rather than refused, which a retype cannot fix: the
    /// session stays locked, the card is spent, and no failure card follows.
    #[tokio::test]
    async fn a_refused_release_leaves_the_session_locked() {
        use forge_primitives::AskSource;

        // A token answer with no access token is unreadable, not refused:
        // the reply cannot even be parsed into a token.
        let address = serve_vault(vec![("/identity/connect/token", "{}".to_owned())]).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, mut rx) = test_host(dir.path());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, Some(dir.path()), "store").expect("session"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let reader = Arc::clone(&facade);
        let reader_caller = caller.clone();
        let call = tokio::spawn(async move { reader.get(&reader_caller, "item-1", &[]).await });
        let draft = parked_draft(&mut rx).await;

        workspace.asks.resolve(
            draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: Some(VaultReleased {
                    refresh_token: "spent".to_owned(),
                    user_key: "not-a-key".to_owned(),
                }),
            },
        );

        assert!(call.await.expect("the call finishes").is_err(), "the call is refused");
        assert!(session.is_locked(), "a refused release leaves the session locked");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "a malformed reply is not a refusal a retype fixes, so no card follows",
        );
        // **The refused release is audited with its class**, not just an
        // "error": the line says what kind of failure the account answered.
        let audit = audit_text(&dir);
        assert!(audit.contains("\"result\":\"failed: invalid_response\""), "{audit}");
    }

    /// **A card drawn unlocked that locks while it waits and is answered
    /// without material re-parks the lock retry card, and its retry unlock
    /// runs the already-approved call.** The operation's approval stands, so
    /// the failure card only re-opens the door.
    #[tokio::test]
    async fn an_operation_card_answered_after_the_vault_locked_reparks_the_failure_card() {
        use crate::vault::crypto::{Unlocked, derive_master_key, encrypt_str, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key.0).expect("the name"),
            "login": {},
        })
        .to_string();
        // The unlocked-at-park prepare read, the retry's unlock, and the
        // operation's own read after the retry opens the door.
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/identity/accounts/prelogin", Reply::Json(prelogin)),
            step("/identity/connect/token", Reply::Json(token)),
            step("/api/sync", Reply::Json(sync)),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, mut rx) = test_host(dir.path());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, Some(dir.path()), "store").expect("session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: user_key.0.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped_user_key.to_string().as_bytes()),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&session));
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let reader = Arc::clone(&facade);
        let reader_caller = caller.clone();
        let mut call = tokio::spawn(async move { reader.get(&reader_caller, "item-1", &[]).await });
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");
        assert_eq!(first.item_name.as_deref(), Some("bank"));

        // The vault locks while the card waits, and the answer carries no
        // unlock material.
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            failure.summary, "the vault locked while the card waited; unlock it again to retry",
            "the card names the lock that broke it",
        );
        assert!(failure.needs_unlock, "the retry asks for the unlock again");
        assert!(!call.is_finished(), "the call waits behind its failure card");

        // The retry opens the door, and the operation the person already
        // approved runs with no further card.
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != failure.id
                        {
                            panic!("another card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the call completes")
        .expect("the read runs");
        assert_eq!(result["name"], "bank", "the operation the card approved ran: {result}");
        let audit = audit_text(&dir);
        assert!(
            audit.contains(
                "failed: the session locked after the operation was approved; the door was lost"
            ),
            "{audit}"
        );
        assert!(audit.contains("\"result\":\"ok\""), "{audit}");
        assert!(audit.contains("\"event\":\"unlock\""), "the unlock lifecycle line: {audit}");
    }

    /// **A refused master password re-parks exactly one failure card naming
    /// the refusal, and the retry runs the call.** The old shape settled the
    /// card Approved and returned the refusal as a tool error with nothing on
    /// screen behind it; here the spent card leaves, exactly one failure card
    /// asks for the password again, and the blocked call is still parked to
    /// run.
    #[tokio::test]
    async fn a_refused_master_password_reparks_one_failure_card_and_runs_after_the_retry() {
        use crate::vault::crypto::derive_master_key;
        use forge_primitives::AskSource;

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        // The first attempt is refused at the token door; the retry unlocks,
        // and the search's own sync follows the retry's unlock.
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(prelogin.clone()),
                pause: None,
            },
            Step {
                path: "/identity/connect/token",
                reply: Reply::Status { code: 400, body: refused },
                pause: None,
            },
            Step { path: "/identity/accounts/prelogin", reply: Reply::Json(prelogin), pause: None },
            Step { path: "/identity/connect/token", reply: Reply::Json(token), pause: None },
            Step { path: "/api/sync", reply: Reply::Json(sync.clone()), pause: None },
            Step { path: "/api/sync", reply: Reply::Json(sync), pause: None },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, mut rx) = test_host(dir.path());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, Some(dir.path()), "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.search(&asked, "bank", None).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked card asks for the unlock");
        assert_eq!(first.summary, "search for 'bank'", "the call's own card names the call");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            failure.summary, "the master password was refused; type it again to retry",
            "the failure card names the refusal",
        );
        assert!(failure.needs_unlock, "the retry asks for the master password again");
        assert!(failure.item_name.is_none(), "the as-parked draft carried no item name");
        assert!(failure.attachment.is_none(), "the as-parked draft carried no attachment");
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the spent id is gone");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 1)],
            "exactly one failure card is parked - never a settled card with nothing behind it",
        );
        assert!(!call.is_finished(), "the blocked call is still parked behind the retry");

        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        // The retry's unlock runs the approved search directly: no further
        // approval card parks.
        let mut call = call;
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != failure.id
                        {
                            panic!("another card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the call completes")
        .expect("the search runs");
        assert_eq!(result["items"], serde_json::json!([]), "the approved search ran: {result}");
    }

    /// **A failure a retype cannot fix is not a password question.** A 500
    /// at the token step is not a refusal of the password, so the card is
    /// spent, no failure card is drawn, and the tool row carries the real
    /// error - the raw class, never a "nothing ran" claim about an unlock.
    #[tokio::test]
    async fn an_unlock_failure_a_retype_cannot_fix_draws_no_card() {
        use forge_primitives::AskSource;

        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let address = serve_steps(vec![
            Step { path: "/identity/accounts/prelogin", reply: Reply::Json(prelogin), pause: None },
            Step {
                path: "/identity/connect/token",
                reply: Reply::Status { code: 500, body: "{}".to_owned() },
                pause: None,
            },
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.search(&asked, "bank", None).await })
        };
        let first = parked_draft(&mut rx).await;
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let error = call.await.expect("the call finishes").expect_err("the unlock failed");
        let copy = error.to_string();
        assert!(copy.contains("API error 500"), "{copy}");
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the card is spent");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "a failure a retype cannot fix draws no card",
        );
    }

    /// **The retry card's own failure returns when a retype cannot fix it.**
    /// The loop inside `unlock_again` must not re-park for a 500 any more
    /// than the first card did: the card is spent and the raw error stands.
    #[tokio::test]
    async fn an_unlock_failure_a_retype_cannot_fix_on_the_retry_returns_its_error() {
        use forge_primitives::AskSource;

        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(prelogin.clone()),
                pause: None,
            },
            Step {
                path: "/identity/connect/token",
                reply: Reply::Status { code: 400, body: refused },
                pause: None,
            },
            Step { path: "/identity/accounts/prelogin", reply: Reply::Json(prelogin), pause: None },
            Step {
                path: "/identity/connect/token",
                reply: Reply::Status { code: 500, body: "{}".to_owned() },
                pause: None,
            },
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.search(&asked, "bank", None).await })
        };
        let first = parked_draft(&mut rx).await;
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let error = call.await.expect("the call finishes").expect_err("the retry failed");
        let copy = error.to_string();
        assert!(copy.contains("API error 500"), "{copy}");
        assert!(!workspace.asks.is_waiting(failure.id, &caller), "the retry card is spent");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "the retry's own unfixable failure draws no further card",
        );
    }

    /// **A created item whose answer carries no id says it was created.** A
    /// 2xx without an id means the item exists; the tool row must not claim
    /// nothing ran, or the agent's retry creates a duplicate.
    #[tokio::test]
    async fn a_create_whose_answer_carries_no_id_says_the_item_was_created() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let address = serve_steps(synced_steps(vec![Step {
            path: "/api/ciphers",
            reply: Reply::Json("{}".to_owned()),
            pause: None,
        }]))
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, make_symmetric_key(), sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .create(&asked, &CreateInput { name: "bank".to_owned(), ..Default::default() })
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("no id came back");
        let copy = error.to_string();
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert!(copy.contains("the vault created the item but returned no id"), "{copy}");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "no card follows",
        );
    }

    /// **A failed upload says the slot was created.** The server holds the
    /// slot once it answered with the attachment id, so the copy must not
    /// claim nothing ran; a retry would create a second slot.
    #[tokio::test]
    async fn an_upload_failing_after_its_slot_says_the_slot_was_created() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
            "attachments": [],
        })
        .to_string();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let address = serve_steps(vec![
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher.clone()), pause: None },
            Step { path: "/api/sync", reply: Reply::Json(sync), pause: None },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher), pause: None },
            Step {
                path: "/api/ciphers/item-1/attachment/v2",
                reply: Reply::Json(r#"{"attachmentId":"att-1"}"#.to_owned()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1/attachment/att-1",
                reply: Reply::Status {
                    code: 500,
                    body: r#"{"message":"the upload broke"}"#.to_owned(),
                },
                pause: None,
            },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("upload.txt"), b"content").expect("the upload file");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_put(&asked, "item-1", "upload.txt", None, None).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the upload failed");
        let copy = error.to_string();
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert!(copy.contains("the slot was created but the upload did not complete"), "{copy}");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "no card follows a failed write",
        );
    }

    /// **A refused device release comes back as a failure card, not a spent
    /// card.** A spent enrolment token is what the master password fixes, so
    /// the card names the device unlock that failed and asks for the password
    /// on the same dock; the retry then runs the call.
    #[tokio::test]
    async fn a_refused_device_release_reparks_the_password_door() {
        use crate::vault::crypto::derive_master_key;

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (_user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let refused = r#"{"error":"invalid_grant","error_description":"refresh token is invalid"}"#
            .to_owned();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        // The release's refresh is refused; the password retry unlocks, and
        // the search's own sync follows the retry's unlock.
        let address = serve_steps(vec![
            Step {
                path: "/identity/connect/token",
                reply: Reply::Status { code: 400, body: refused },
                pause: None,
            },
            Step { path: "/identity/accounts/prelogin", reply: Reply::Json(prelogin), pause: None },
            Step { path: "/identity/connect/token", reply: Reply::Json(token), pause: None },
            Step { path: "/api/sync", reply: Reply::Json(sync.clone()), pause: None },
            Step { path: "/api/sync", reply: Reply::Json(sync), pause: None },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, mut rx) = test_host(dir.path());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, Some(dir.path()), "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.search(&asked, "bank", None).await })
        };
        let first = parked_draft(&mut rx).await;
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: Some(VaultReleased {
                    refresh_token: "spent".to_owned(),
                    user_key: "not-a-key".to_owned(),
                }),
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            failure.summary, "the device unlock was refused; enter the master password to retry",
            "the card names the device door, never the password",
        );
        assert!(failure.needs_unlock, "the password door is back");
        assert!(failure.item_name.is_none(), "the as-parked draft carried no item name");
        assert!(failure.attachment.is_none(), "the as-parked draft carried no attachment");

        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        // The retry's unlock runs the approved search directly: no further
        // approval card parks.
        let mut call = call;
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != failure.id
                            && draft.id != first.id
                        {
                            panic!("another card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the call completes")
        .expect("the search runs");
        assert_eq!(result["items"], serde_json::json!([]));
        let audit = audit_text(&dir);
        assert!(
            audit.contains("\"reason\":\"release_refused\""),
            "the refused release is audited with its own class: {audit}"
        );
    }

    /// **A sync refusal is not a password question.** The login succeeded and
    /// the sync answered 401: no retype fixes that, so the card is spent, no
    /// failure card is drawn, and the raw Unauthorized stands.
    #[tokio::test]
    async fn a_sync_refusal_after_the_login_draws_no_card() {
        use forge_primitives::AskSource;

        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = r#"{"access_token":"access","refresh_token":"refresh"}"#.to_owned();
        let address = serve_steps(vec![
            Step { path: "/identity/accounts/prelogin", reply: Reply::Json(prelogin), pause: None },
            Step { path: "/identity/connect/token", reply: Reply::Json(token), pause: None },
            Step {
                path: "/api/sync",
                reply: Reply::Status { code: 401, body: String::new() },
                pause: None,
            },
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.search(&asked, "bank", None).await })
        };
        let first = parked_draft(&mut rx).await;
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let error = call.await.expect("the call finishes").expect_err("the sync was refused");
        let copy = error.to_string();
        assert!(copy.contains("unauthorized"), "{copy}");
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the card is spent");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "a sync refusal draws no card",
        );
    }

    /// **A success status whose reply cannot be read is not "nothing ran".**
    /// The server may have created the item, so the copy says to check before
    /// retrying and the agent does not duplicate it.
    #[tokio::test]
    async fn an_unreadable_success_reply_says_to_check_before_retrying() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let address = serve_steps(synced_steps(vec![Step {
            path: "/api/ciphers",
            reply: Reply::Json("this is not json".to_owned()),
            pause: None,
        }]))
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, make_symmetric_key(), sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .create(&asked, &CreateInput { name: "bank".to_owned(), ..Default::default() })
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the reply is unreadable");
        let copy = error.to_string();
        assert!(
            copy.starts_with(
                "the server answered but the reply could not be read; check before retrying: "
            ),
            "{copy}"
        );
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "no card follows",
        );
    }

    /// **A real unreadable reply renders its class phrase once.** The
    /// may-have-landed wrapper owns the sentence; the inner reason is the
    /// only thing that follows it, and the raw `Vault` prefix is gone.
    #[tokio::test]
    async fn an_unreadable_reply_row_carries_its_reason_once() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let sync_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sync}",
            sync.len()
        )
        .into_bytes();
        // A 2xx whose declared length outruns its body: the read fails after
        // the status said success.
        let truncated = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"id\":".to_vec();
        let address =
            serve_raw_steps(vec![("/api/sync", sync_response), ("/api/ciphers", truncated)]).await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, make_symmetric_key(), sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .create(&asked, &CreateInput { name: "bank".to_owned(), ..Default::default() })
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the reply is unreadable");
        let copy = error.to_string();
        assert!(
            copy.starts_with(
                "the server answered but the reply could not be read; check before retrying: "
            ),
            "{copy}"
        );
        assert_eq!(
            copy.matches("the server answered but the reply could not be read").count(),
            1,
            "the class phrase renders once: {copy}"
        );
        assert!(!copy.contains("vault request failed"), "{copy}");
    }

    /// The attachment put's happy path: the slot, the upload and the size
    /// check all land, and the answer names the stored attachment.
    #[tokio::test]
    async fn an_attachment_put_stores_and_verifies_the_blob() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
            "attachments": [],
        })
        .to_string();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        // The stored size the server will report: the encrypted blob's own
        // length, which does not depend on the random key.
        let blob_len =
            crate::vault::crypto::encrypt_attachment_blob(b"content", &make_symmetric_key())
                .expect("the blob")
                .len();
        let meta =
            serde_json::json!({ "id": "att-1", "fileName": "blob", "size": blob_len }).to_string();
        let address = serve_steps(vec![
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher.clone()), pause: None },
            Step { path: "/api/sync", reply: Reply::Json(sync), pause: None },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher), pause: None },
            Step {
                path: "/api/ciphers/item-1/attachment/v2",
                reply: Reply::Json(r#"{"attachmentId":"att-1"}"#.to_owned()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1/attachment/att-1",
                reply: Reply::Json("{}".to_owned()),
                pause: None,
            },
            Step {
                path: "/api/ciphers/item-1/attachment/att-1",
                reply: Reply::Json(meta),
                pause: None,
            },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("upload.txt"), b"content").expect("the upload file");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_put(&asked, "item-1", "upload.txt", None, None).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes").expect("the upload lands");
        assert_eq!(result["id"], "att-1");
        assert_eq!(result["size"], blob_len);
        assert_eq!(result["name"], "upload.txt");
    }

    /// **A failed write draws no card, and its tool row says nothing ran.**
    /// The dock holds no live call once the answer settles, so a retry card
    /// could only re-ask for the password; the refusal belongs to the
    /// conversation's tool row, and the agent owns the retry.
    #[tokio::test]
    async fn a_refused_write_draws_no_card_and_says_the_operation_did_not_run() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
        });
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let address =
            serve_vault(vec![("/api/ciphers/item-1", cipher.to_string()), ("/api/sync", sync)])
                .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        // A card field on a login: the item's type check refuses it after the
        // card was approved, and no PUT is ever sent.
        let patch =
            PatchInput { number: Some("4111111111111111".to_owned()), ..Default::default() };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the write is refused");
        let copy = error.to_string();
        assert!(copy.starts_with("the operation did not run: "), "{copy}");
        assert!(copy.contains("a login takes no number"), "{copy}");
        assert!(!workspace.asks.is_waiting(draft.id, &caller), "the card is spent, not re-parked");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "no card follows a failed write",
        );
    }

    /// **A write the vault itself refuses says nothing ran too.** A server
    /// refusal, not only an item-type check, reaches the tool row with the
    /// words that say the write did not happen.
    #[tokio::test]
    async fn a_failed_put_says_the_operation_did_not_run_and_draws_no_card() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
        });
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let address = serve_steps(vec![
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher.to_string()),
                pause: None,
            },
            Step { path: "/api/sync", reply: Reply::Json(sync), pause: None },
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Status {
                    code: 500,
                    body: r#"{"message":"the vault is having a bad day"}"#.to_owned(),
                },
                pause: None,
            },
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let patch = PatchInput { name: Some("renamed".to_owned()), ..Default::default() };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the PUT failed");
        let copy = error.to_string();
        assert!(copy.starts_with("the operation did not run: "), "{copy}");
        assert!(copy.contains("API error 500"), "{copy}");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "no card follows a failed write",
        );
    }

    /// The command inputs carry secret values, so their Debug lines must not.
    #[test]
    fn the_vault_inputs_redact_their_secret_values() {
        let field = CustomFieldInput {
            name: "pin".to_owned(),
            value: "1234-secret".to_owned(),
            kind: None,
        };
        let create = CreateInput {
            name: "bank".to_owned(),
            password: Some("password-secret".to_owned()),
            number: Some("4111111111111111".to_owned()),
            code: Some("999".to_owned()),
            totp: Some("totp-create-seed".to_owned()),
            custom_fields: Some(vec![field.clone()]),
            ..Default::default()
        };
        let patch = PatchInput {
            password: Some("patch-secret".to_owned()),
            totp: Some("totp-patch-seed".to_owned()),
            ..Default::default()
        };

        for text in [format!("{field:?}"), format!("{create:?}"), format!("{patch:?}")] {
            for secret in [
                "1234-secret",
                "password-secret",
                "4111111111111111",
                "patch-secret",
                "totp-create-seed",
                "totp-patch-seed",
            ] {
                assert!(!text.contains(secret), "a secret reached Debug: {text}");
            }
        }
    }

    /// A file whose organization key did not unlock draws `(unreadable)` on
    /// the card; it is not a stale-key failure.
    #[test]
    fn an_attachment_name_without_its_org_key_is_unreadable() {
        use crate::vault::crypto::make_symmetric_key;

        let unlocked = Unlocked {
            user_key: make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: vec!["org-1".to_owned()],
            user_key_fingerprint: String::new(),
        };
        let cipher = serde_json::json!({
            "organizationId": "org-1",
            "attachments": [{ "id": "att-1", "fileName": "2.x|y|z", "size": 7 }],
        });

        let (name, size) = attachment_named(&unlocked, &cipher, "att-1").expect("the fallback");

        assert_eq!(name, "(unreadable)");
        assert_eq!(size, 7);
    }

    /// A FIFO destination is refused by the regular-file guard, not merely by
    /// the non-blocking open: a reader is held so the writer's open succeeds.
    #[test]
    fn write_private_refuses_a_fifo() {
        use std::os::unix::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("fifo");
        let created = std::process::Command::new("mkfifo")
            .arg(fifo.as_os_str())
            .status()
            .expect("mkfifo runs");
        assert!(created.success(), "mkfifo failed");
        let _reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .expect("the FIFO reader");

        let error = write_private(&fifo, b"x").expect_err("the FIFO is refused");

        assert!(error.to_string().contains("not a regular file"), "{error}");
    }

    /// The directory handle must be the directory the containment check
    /// approved: a handle whose own path is another directory is refused.
    #[test]
    fn write_private_refuses_a_directory_whose_fd_path_differs() {
        let first = tempfile::tempdir().expect("first");
        let second = tempfile::tempdir().expect("second");
        let expected = std::fs::canonicalize(first.path()).expect("canonical first");
        let dir = std::fs::File::open(first.path()).expect("the directory handle");

        verify_dir_path(&dir, &expected, DESTINATION_DIR_CHANGED)
            .expect("the same directory passes");

        let other = std::fs::canonicalize(second.path()).expect("canonical second");
        let error = verify_dir_path(&dir, &other, DESTINATION_DIR_CHANGED)
            .expect_err("a different directory is refused");
        assert!(error.to_string().contains("changed"), "{error}");
    }

    /// A hard link names bytes outside this tree; writing through one would
    /// truncate another file.
    #[test]
    fn write_private_refuses_a_hard_link() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        std::fs::write(&target, b"keep").expect("target");
        let link = dir.path().join("link");
        std::fs::hard_link(&target, &link).expect("hard link");

        assert!(write_private(&link, b"overwrite").is_err(), "the hard link is refused");
        assert_eq!(std::fs::read(&target).expect("target read"), b"keep");
    }

    /// A destination whose parent is swapped while the card waits is refused
    /// before the write.
    #[test]
    fn a_swapped_destination_parent_is_refused_at_write_time() {
        let (workspace, _facade, caller, dir, _rx) = locked_worker_workspace();
        std::fs::create_dir(dir.path().join("sub")).expect("sub");
        let expected =
            resolve_destination(workspace.as_ref(), &caller, "sub/out.txt").expect("the path");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::remove_dir(dir.path().join("sub")).expect("remove sub");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("sub")).expect("symlink");

        let error = recheck_destination(workspace.as_ref(), &caller, "sub/out.txt", &expected)
            .expect_err("the swapped parent is refused");

        assert!(error.to_string().contains("outside"), "{error}");
        assert!(!outside.path().join("out.txt").exists());
    }

    /// **A FIFO source is refused as not a regular file without blocking**,
    /// even with no writer, and a regular file over a small cap is refused
    /// naming the cap.
    #[test]
    fn an_attachment_that_is_not_regular_or_over_the_cap_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
        let fifo = base.join("fifo");
        let created = std::process::Command::new("mkfifo")
            .arg(fifo.as_os_str())
            .status()
            .expect("mkfifo runs");
        assert!(created.success(), "mkfifo failed");

        let error = read_attachment(&fifo, 4).expect_err("the FIFO is refused without a writer");
        assert!(error.to_string().contains("not a regular file"), "{error}");

        let file = base.join("file");
        std::fs::write(&file, b"12345678").expect("the file");
        let error = read_attachment(&file, 4).expect_err("the cap refuses the file");
        assert!(
            error.to_string().contains("the attachment file is 8 bytes, over the 4 byte cap"),
            "{error}"
        );
    }

    /// **A source parent swapped for a symlink while it was resolved is
    /// refused without reading the other directory's file.** The canonical
    /// path pins the expected parent, so re-opening the swapped path lands on
    /// a directory whose own path no longer matches it.
    #[test]
    fn an_attachment_read_refuses_a_parent_swapped_for_a_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).expect("sub");
        std::fs::write(sub.join("file.txt"), b"one").expect("the source");
        let path = std::fs::canonicalize(&sub).expect("canonical sub").join("file.txt");
        assert_eq!(
            read_attachment(&path, 16).expect("the canonical source reads"),
            b"one",
            "the control: the pinned source reads",
        );

        let other = tempfile::tempdir().expect("other");
        std::fs::write(other.path().join("file.txt"), b"two").expect("the other source");
        std::fs::remove_dir_all(&sub).expect("remove sub");
        std::os::unix::fs::symlink(other.path(), &sub).expect("symlink");
        let error = read_attachment(&path, 16).expect_err("the swapped parent is refused");
        assert!(error.to_string().contains("directory changed"), "{error}");
    }

    /// A `[vault]` reload while the pre-gate read is in flight makes the
    /// approved call fail rather than run against the new account.
    #[tokio::test]
    async fn a_reload_during_the_pre_gate_read_fails_the_call() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("encrypt the name");
        let (address, seen, release) = serve_paused_cipher(name).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let old =
            Arc::new(test_session(&config, Some(dir.path()), "store").expect("the old session"));
        test_install_unlocked(
            &old,
            Unlocked {
                user_key,
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        *workspace.vault.write() = Some(Arc::clone(&old));
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.get(&asked, "item-1", &[]).await })
        };
        seen.await.expect("the pre-gate read reached the server");

        let next =
            Arc::new(test_session(&config, Some(dir.path()), "store").expect("the new session"));
        test_install_unlocked(
            &next,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&next));
        release.send(()).expect("the server responds");

        let draft = parked_draft(&mut rx).await;
        workspace.asks.resolve(
            draft.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            },
        );

        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        assert!(audit_text(&dir).contains("failed: the vault configuration changed"));
    }

    /// A reload during the pre-gate sync makes the approved search settle as
    /// changed instead of running old-account items against the new account.
    #[tokio::test]
    async fn a_reload_during_the_pre_gate_sync_fails_the_search() {
        use crate::vault::crypto::make_symmetric_key;

        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let address = serve_steps(vec![Step {
            path: "/api/sync",
            reply: Reply::Json(r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned()),
            pause: Some((seen, release_rx)),
        }])
        .await;
        let (workspace, facade, caller, dir, mut rx, old) =
            unlocked_worker_workspace(address, make_symmetric_key(), String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.search(&asked, "bank", None).await })
        };
        seen_rx.await.expect("the pre-gate sync reached the server");
        let user_key = old.keys().expect("keys").user_key.clone();
        let next = Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                Some(dir.path()),
                "store",
            )
            .expect("the new session"),
        );
        test_install_unlocked(
            &next,
            Unlocked {
                user_key,
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&next));
        release.send(()).expect("the server responds");

        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
    }

    /// A reload during the pre-gate cipher read fails an attachment get.
    #[tokio::test]
    async fn a_reload_during_the_pre_gate_cipher_read_fails_attachment_get() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let file = encrypt_str("file", &user_key).expect("the file name");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
            "attachments": [{ "id": "att-1", "fileName": file, "size": 4 }],
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let address = serve_steps(vec![Step {
            path: "/api/ciphers/item-1",
            reply: Reply::Json(cipher),
            pause: Some((seen, release_rx)),
        }])
        .await;
        let (workspace, facade, caller, dir, mut rx, old) =
            unlocked_worker_workspace(address, user_key.clone(), String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_get(&asked, "item-1", "att-1", "out.bin").await
            })
        };
        seen_rx.await.expect("the pre-gate read reached the server");
        let next = Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                Some(dir.path()),
                "store",
            )
            .expect("the new session"),
        );
        test_install_unlocked(
            &next,
            Unlocked {
                user_key: old.keys().expect("keys").user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&next));
        release.send(()).expect("the server responds");

        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
    }

    /// A reload during the pre-gate replace-name read fails an attachment put.
    #[tokio::test]
    async fn a_reload_during_the_pre_gate_replace_read_fails_attachment_put() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let file = encrypt_str("old", &user_key).expect("the file name");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
            "attachments": [{ "id": "att-1", "fileName": file, "size": 4 }],
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let address = serve_steps(vec![
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher.clone()),
                pause: Some((seen, release_rx)),
            },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher), pause: None },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, old) =
            unlocked_worker_workspace(address, user_key.clone(), String::new());
        std::fs::write(dir.path().join("upload.txt"), b"content").expect("the upload file");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_put(&asked, "item-1", "upload.txt", None, Some("att-1")).await
            })
        };
        seen_rx.await.expect("the pre-gate read reached the server");
        let next = Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                Some(dir.path()),
                "store",
            )
            .expect("the new session"),
        );
        test_install_unlocked(
            &next,
            Unlocked {
                user_key: old.keys().expect("keys").user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&next));
        release.send(()).expect("the server responds");

        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
    }

    /// A reload during the pre-gate folder read fails a folder delete.
    #[tokio::test]
    async fn a_reload_during_the_pre_gate_folder_read_fails_folder_delete() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the folder name");
        let folders = serde_json::json!({
            "data": [{ "id": "folder-1", "name": name }],
            "object": "list",
            "continuationToken": null,
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let address = serve_steps(vec![Step {
            path: "/api/folders",
            reply: Reply::Json(folders),
            pause: Some((seen, release_rx)),
        }])
        .await;
        let (workspace, facade, caller, dir, mut rx, old) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_delete(&asked, "folder-1").await })
        };
        seen_rx.await.expect("the pre-gate read reached the server");
        let next = Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                Some(dir.path()),
                "store",
            )
            .expect("the new session"),
        );
        test_install_unlocked(
            &next,
            Unlocked {
                user_key: old.keys().expect("keys").user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *workspace.vault.write() = Some(Arc::clone(&next));
        release.send(()).expect("the server responds");

        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
    }

    /// The write re-checks containment inside the blocking closure: a parent
    /// swapped during the download is refused and nothing lands outside.
    #[tokio::test]
    async fn a_swap_during_the_download_is_refused_at_the_write() {
        use crate::vault::crypto::{SymmetricCryptoKey, encrypt_str, make_symmetric_key};

        let user_key: SymmetricCryptoKey = make_symmetric_key();
        let preparer = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let base = serde_json::json!({ "id": "item-1", "type": 1, "login": {} });
        let (wrapped, encrypted_name, blob) =
            preparer.prepare_attachment(&base, "file", b"contents").expect("the attachment");
        let name = encrypt_str("bank", &user_key).expect("the name");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
            "attachments": [{
                "id": "att-1",
                "fileName": encrypted_name.clone(),
                "size": blob.len(),
            }],
        })
        .to_string();
        let meta = serde_json::json!({
            "id": "att-1",
            "fileName": encrypted_name,
            "size": blob.len(),
            "url": "/dl",
            "key": wrapped,
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let address = serve_steps(vec![
            // The pre-gate read names the card; the read after the gate is
            // what the download is built from.
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher.clone()), pause: None },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher), pause: None },
            Step {
                path: "/api/ciphers/item-1/attachment/att-1",
                reply: Reply::Json(meta),
                pause: Some((seen, release_rx)),
            },
            Step { path: "/dl", reply: Reply::Bytes(blob), pause: None },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        std::fs::create_dir(dir.path().join("sub")).expect("sub");
        let outside = tempfile::tempdir().expect("outside");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_get(&asked, "item-1", "att-1", "sub/out.bin").await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        seen_rx.await.expect("the metadata read reached the server");
        std::fs::remove_dir(dir.path().join("sub")).expect("remove sub");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("sub")).expect("symlink");
        release.send(()).expect("the server responds");

        let result = call.await.expect("the call finishes");
        assert!(result.is_err(), "the swapped destination is refused: {result:?}");
        assert!(!outside.path().join("out.bin").exists(), "nothing was written outside");
    }

    /// **The attachment streams through the decryptor into a private temp
    /// file and is renamed into place**: the answer names the path, the
    /// plaintext's size and hash, and no temp survives the call.
    #[tokio::test]
    async fn an_attachment_streams_to_a_private_file() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use std::os::unix::fs::PermissionsExt;

        let user_key = make_symmetric_key();
        let preparer = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let plain = b"streamed attachment contents, longer than one chunk".to_vec();
        let base = serde_json::json!({ "id": "item-1", "type": 1, "login": {} });
        let (wrapped, encrypted_name, blob) =
            preparer.prepare_attachment(&base, "notes.txt", &plain).expect("the attachment");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
            "attachments": [{
                "id": "att-1",
                "fileName": encrypted_name.clone(),
                "size": blob.len(),
            }],
        })
        .to_string();
        let meta = serde_json::json!({
            "id": "att-1",
            "fileName": encrypted_name,
            "size": blob.len(),
            "url": "/dl",
            "key": wrapped,
        })
        .to_string();
        let address = serve_steps(vec![
            // The pre-gate read names the card; the read after the gate is
            // what the download is built from.
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher.clone()), pause: None },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher), pause: None },
            Step {
                path: "/api/ciphers/item-1/attachment/att-1",
                reply: Reply::Json(meta),
                pause: None,
            },
            Step { path: "/dl", reply: Reply::Bytes(blob), pause: None },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_get(&asked, "item-1", "att-1", "out.bin").await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes").expect("the download");

        assert_eq!(result["size"], plain.len() as u64);
        assert_eq!(result["sha256"], sha256_hex(&plain));
        let path = result["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), plain);
        let mode = std::fs::metadata(path).expect("mode").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the attachment is private");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .expect("the cwd")
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no temp file survives: {leftovers:?}");
    }

    /// **A tampered attachment leaves neither a temp nor a destination.** The
    /// MAC is checked before the rename, and the temp goes with the refusal.
    #[tokio::test]
    async fn a_tampered_attachment_leaves_no_file() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let preparer = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let plain = b"tamper me".to_vec();
        let base = serde_json::json!({ "id": "item-1", "type": 1, "login": {} });
        let (wrapped, encrypted_name, mut blob) =
            preparer.prepare_attachment(&base, "notes.txt", &plain).expect("the attachment");
        let last = blob.len() - 1;
        blob[last] ^= 0x01;
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
            "attachments": [{
                "id": "att-1",
                "fileName": encrypted_name.clone(),
                "size": blob.len(),
            }],
        })
        .to_string();
        let meta = serde_json::json!({
            "id": "att-1",
            "fileName": encrypted_name,
            "size": blob.len(),
            "url": "/dl",
            "key": wrapped,
        })
        .to_string();
        let address = serve_steps(vec![
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher.clone()), pause: None },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(cipher), pause: None },
            Step {
                path: "/api/ciphers/item-1/attachment/att-1",
                reply: Reply::Json(meta),
                pause: None,
            },
            Step { path: "/dl", reply: Reply::Bytes(blob), pause: None },
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_get(&asked, "item-1", "att-1", "out.bin").await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the MAC refuses it");

        assert!(error.to_string().contains("MAC"), "{error}");
        assert!(!dir.path().join("out.bin").exists(), "nothing was committed");
        let temps: Vec<String> = std::fs::read_dir(dir.path())
            .expect("the cwd")
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(temps.is_empty(), "the temp went with the refusal: {temps:?}");
    }

    /// **The commit is a renameat through the held directory fd.** A parent
    /// swapped for a symlink while the download ran cannot redirect the
    /// plaintext: the temp lands in the directory the containment check
    /// covered, and nothing lands through the symlink.
    #[test]
    fn the_attachment_temp_commits_through_its_directory_fd() {
        let outer = tempfile::tempdir().expect("outer");
        let dir = outer.path().join("work");
        std::fs::create_dir(&dir).expect("the work dir");
        let elsewhere = outer.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("the elsewhere dir");
        let temp = create_private_temp(&dir.join("dl.txt")).expect("the temp");
        std::fs::write(&temp.path, b"plaintext").expect("the bytes");

        // The parent is swapped for a symlink after the temp exists.
        let moved = outer.path().join("moved");
        std::fs::rename(&dir, &moved).expect("the swap");
        std::os::unix::fs::symlink(&elsewhere, &dir).expect("the symlink");

        commit_private_temp(&temp.dir, &temp.name, &temp.final_name).expect("the commit");

        assert_eq!(
            std::fs::read(moved.join("dl.txt")).expect("the plaintext"),
            b"plaintext",
            "the temp landed in the directory the check covered",
        );
        assert!(
            std::fs::read_dir(&elsewhere).expect("elsewhere").next().is_none(),
            "nothing landed through the symlink",
        );
    }

    /// **A cancelled download leaves no plaintext.** The temp is removed when
    /// the future is dropped, not only when an error is returned.
    #[tokio::test]
    async fn a_cancelled_download_leaves_no_plaintext() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let user_key = make_symmetric_key();
        let preparer = Unlocked {
            user_key: user_key.clone(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        };
        let plain = b"paused download".to_vec();
        let base = serde_json::json!({ "id": "item-1", "type": 1, "login": {} });
        let (wrapped, encrypted_name, blob) =
            preparer.prepare_attachment(&base, "notes.txt", &plain).expect("the attachment");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
            "attachments": [{
                "id": "att-1",
                "fileName": encrypted_name.clone(),
                "size": blob.len(),
            }],
        })
        .to_string();
        let meta = serde_json::json!({
            "id": "att-1",
            "fileName": encrypted_name,
            "size": blob.len(),
            "url": "/dl",
            "key": wrapped,
        })
        .to_string();
        // **The pause is inside the body**, after the response head: the
        // facade creates the temp only once the headers arrive, so a pause
        // before the reply would leave nothing to cancel.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let download = blob.clone();
        tokio::spawn(async move {
            for reply in [cipher.clone(), cipher, meta] {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let mut buf = vec![0u8; 8192];
                let _ = socket.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 8192];
            let _ = socket.read(&mut buf).await;
            let half = download.len() / 2;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
                download.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(&download[..half]).await;
            let _ = seen.send(());
            let _ = release_rx.await;
            let _ = socket.write_all(&download[half..]).await;
        });
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let temps = || {
            std::fs::read_dir(dir.path())
                .expect("the cwd")
                .filter_map(std::result::Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains(".tmp"))
                .count()
        };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_get(&asked, "item-1", "att-1", "out.bin").await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        seen_rx.await.expect("the download reached the server");
        // The temp is made after the request is sent, so wait for it.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while temps() == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(temps(), 1, "the temp exists while the download is paused");

        call.abort();
        let _ = call.await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }

        assert_eq!(temps(), 0, "a cancelled download leaves no plaintext");
        assert!(!dir.path().join("out.bin").exists(), "nothing was committed");
        let _ = release.send(());
    }

    /// **An attachment get reads the item after the gate.** An item moved to
    /// an organization this session has no key for while the card waited must
    /// not be downloaded against the pre-gate copy.
    #[tokio::test]
    async fn an_attachment_get_reads_the_item_after_the_gate() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let file_name = encrypt_str("notes.txt", &user_key).expect("the file name");
        let stale = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name.clone(),
            "login": {},
            "attachments": [{ "id": "att-1", "fileName": file_name, "size": 4 }],
        })
        .to_string();
        let fresh = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "organizationId": "org-1",
            "login": {},
            "attachments": [],
        })
        .to_string();
        // The metadata read happens before the key is unwrapped, so it is
        // served; the unwrap is what fails on the fresh copy's organization.
        let meta = serde_json::json!({
            "id": "att-1",
            "fileName": "unused",
            "size": 4,
            "url": "/dl",
            "key": "unused",
        })
        .to_string();
        let address = serve_steps(vec![
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(stale), pause: None },
            Step { path: "/api/ciphers/item-1", reply: Reply::Json(fresh), pause: None },
            Step {
                path: "/api/ciphers/item-1/attachment/att-1",
                reply: Reply::Json(meta),
                pause: None,
            },
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_get(&asked, "item-1", "att-1", "out.bin").await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the fresh key is missing");

        assert!(
            matches!(&error, VaultToolError::Vault(VaultError::MissingKey(org)) if org == "org-1"),
            "the download was built against the fresh copy: {error:?}",
        );
    }

    /// The key comparison locks the session when the account's wrapped user
    /// key changed under the unlock.
    #[tokio::test]
    async fn a_rotated_user_key_locks_the_session_on_a_write() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        let sync = serde_json::json!({ "profile": { "key": "wrapped-key-two" } }).to_string();
        let address =
            serve_steps(vec![Step { path: "/api/sync", reply: Reply::Json(sync), pause: None }])
                .await;
        let (_workspace, _facade, caller, _dir, _rx, session) = unlocked_worker_workspace(
            address,
            make_symmetric_key(),
            sha256_hex(b"wrapped-key-one"),
        );

        let error = session.ensure_keys_current(&caller, None).await.expect_err("rotation");

        assert!(matches!(error, VaultError::KeyRotated), "{error}");
        assert!(session.is_locked(), "the rotated keys are dropped");
    }

    /// The same wrapped key leaves the session unlocked.
    #[tokio::test]
    async fn an_unchanged_user_key_passes_the_write_check() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        let sync = serde_json::json!({ "profile": { "key": "wrapped-key-one" } }).to_string();
        let address =
            serve_steps(vec![Step { path: "/api/sync", reply: Reply::Json(sync), pause: None }])
                .await;
        let (_workspace, _facade, caller, _dir, _rx, session) = unlocked_worker_workspace(
            address,
            make_symmetric_key(),
            sha256_hex(b"wrapped-key-one"),
        );

        session.ensure_keys_current(&caller, None).await.expect("the key is unchanged");

        assert!(!session.is_locked());
    }

    /// A session whose fingerprint is not the synced key, for write tests.
    fn rotated_worker_workspace(
        address: std::net::SocketAddr,
        user_key: crate::vault::crypto::SymmetricCryptoKey,
    ) -> (
        Arc<TestHost>,
        Arc<ProdVaultFacade>,
        SessionSlot,
        tempfile::TempDir,
        tokio::sync::mpsc::UnboundedReceiver<VaultUpdate>,
        Arc<VaultSession>,
    ) {
        use crate::vault::crypto::sha256_hex;
        unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"))
    }

    /// A sync carrying the wrapped key the session unlocked with.
    fn synced_steps(extra: Vec<Step>) -> Vec<Step> {
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let mut steps = vec![Step { path: "/api/sync", reply: Reply::Json(sync), pause: None }];
        steps.extend(extra);
        steps
    }

    /// A sync carrying a different wrapped key.
    fn rotated_steps(extra: Vec<Step>) -> Vec<Step> {
        let sync = serde_json::json!({ "profile": { "key": "sync-key" } }).to_string();
        let mut steps = vec![Step { path: "/api/sync", reply: Reply::Json(sync), pause: None }];
        steps.extend(extra);
        steps
    }

    /// Requests that happen before the gate, then the rotated-key sync.
    fn rotated_steps_after(first: Vec<Step>) -> Vec<Step> {
        let mut steps = first;
        steps.extend(rotated_steps(Vec::new()));
        steps
    }

    /// Serve the write-path sync and one write, handing the write's own body
    /// back to the test.
    async fn serve_write_capture(
        sync: String,
        path: &'static str,
    ) -> (std::net::SocketAddr, tokio::sync::oneshot::Receiver<String>) {
        serve_capture(vec![("/api/sync", sync), (path, r#"{"id":"new-item"}"#.to_owned())]).await
    }

    /// Serve the given `(path, reply)` steps in order, handing the LAST
    /// step's request body back to the test.
    async fn serve_capture(
        steps: Vec<(&'static str, String)>,
    ) -> (std::net::SocketAddr, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (body_tx, body_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut body_tx = Some(body_tx);
            let last = steps.len().saturating_sub(1);
            for (index, (expected, reply)) in steps.into_iter().enumerate() {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let request = read_test_request(&mut socket).await;
                assert_eq!(
                    request.split_whitespace().nth(1),
                    Some(expected),
                    "unexpected request: {}",
                    request.lines().next().unwrap_or_default(),
                );
                if index == last {
                    let body = request.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
                    if let Some(body_tx) = body_tx.take() {
                        let _ = body_tx.send(body);
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (address, body_rx)
    }

    /// A sync with no wrapped key at all.
    #[tokio::test]
    async fn a_sync_without_the_user_key_locks_the_session() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        let sync = serde_json::json!({ "profile": {} }).to_string();
        let address =
            serve_steps(vec![Step { path: "/api/sync", reply: Reply::Json(sync), pause: None }])
                .await;
        let (_workspace, _facade, caller, _dir, _rx, session) =
            unlocked_worker_workspace(address, make_symmetric_key(), sha256_hex(b"unlocked-key"));

        let error = session.ensure_keys_current(&caller, None).await.expect_err("no key");

        assert!(matches!(error, VaultError::KeyUnverifiable), "{error}");
        assert!(session.is_locked(), "an unverifiable key locks the session");
    }

    /// A transient error from the key check must not restamp parked cards as
    /// needing a password the gate would then ignore.
    #[tokio::test]
    async fn a_transient_sync_error_does_not_restamp_parked_cards() {
        use crate::vault::crypto::make_symmetric_key;

        let address = serve_steps(vec![Step {
            path: "/api/sync",
            reply: Reply::Status { code: 500, body: "{}".to_owned() },
            pause: None,
        }])
        .await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            unlocked_worker_workspace(address, make_symmetric_key(), String::new());
        let (other, _held) = workspace.asks.register(
            &caller,
            VaultDraft::new(VaultTool::Search, "another call"),
            false,
        );
        while rx.try_recv().is_ok() {}

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .create(&asked, &CreateInput { name: "bank".to_owned(), ..Default::default() })
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = write_failure(call.await.expect("the call finishes"));

        assert!(
            matches!(error, VaultToolError::Vault(VaultError::Api { status: 500, .. })),
            "{error:?}",
        );
        assert!(!session.is_locked(), "a transient error does not lock");
        let mut restamped = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame {
                restamped.push(draft);
            }
        }
        assert!(
            !restamped.iter().any(|draft| draft.id == other),
            "the other card is not restamped: {restamped:?}",
        );
    }

    /// Each write path refuses after the account key rotated during the park.
    #[tokio::test]
    async fn a_rotated_key_refuses_create() {
        use crate::vault::crypto::make_symmetric_key;

        let address = serve_steps(rotated_steps(Vec::new())).await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            rotated_worker_workspace(address, make_symmetric_key());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .create(&asked, &CreateInput { name: "bank".to_owned(), ..Default::default() })
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = write_failure(call.await.expect("the call finishes"));
        assert!(matches!(error, VaultToolError::Vault(VaultError::KeyRotated)), "{error}");
        assert!(session.is_locked());
    }

    #[tokio::test]
    async fn a_rotated_key_refuses_folder_list() {
        use crate::vault::crypto::make_symmetric_key;

        let address = serve_steps(rotated_steps(Vec::new())).await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            rotated_worker_workspace(address, make_symmetric_key());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Vault(VaultError::KeyRotated))), "{result:?}");
        assert!(session.is_locked());
    }

    #[tokio::test]
    async fn a_rotated_key_refuses_folder_create() {
        use crate::vault::crypto::make_symmetric_key;

        let address = serve_steps(rotated_steps(Vec::new())).await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            rotated_worker_workspace(address, make_symmetric_key());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_create(&asked, "bank").await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = write_failure(call.await.expect("the call finishes"));
        assert!(matches!(error, VaultToolError::Vault(VaultError::KeyRotated)), "{error}");
        assert!(session.is_locked());
    }

    #[tokio::test]
    async fn a_rotated_key_refuses_folder_update() {
        use crate::vault::crypto::make_symmetric_key;

        let address = serve_steps(rotated_steps(Vec::new())).await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            rotated_worker_workspace(address, make_symmetric_key());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_update(&asked, "folder-1", "renamed").await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = write_failure(call.await.expect("the call finishes"));
        assert!(matches!(error, VaultToolError::Vault(VaultError::KeyRotated)), "{error}");
        assert!(session.is_locked());
    }

    #[tokio::test]
    async fn a_rotated_key_refuses_update() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
        })
        .to_string();
        let address = serve_steps(rotated_steps_after(vec![Step {
            path: "/api/ciphers/item-1",
            reply: Reply::Json(cipher),
            pause: None,
        }]))
        .await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            rotated_worker_workspace(address, user_key);
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                let patch = PatchInput { password: Some("new".to_owned()), ..Default::default() };
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = write_failure(call.await.expect("the call finishes"));
        assert!(matches!(error, VaultToolError::Vault(VaultError::KeyRotated)), "{error}");
        assert!(session.is_locked());
    }

    #[tokio::test]
    async fn a_rotated_key_refuses_attachment_put() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
            "attachments": [],
        })
        .to_string();
        let address = serve_steps(rotated_steps_after(vec![Step {
            path: "/api/ciphers/item-1",
            reply: Reply::Json(cipher),
            pause: None,
        }]))
        .await;
        let (workspace, facade, caller, dir, mut rx, session) =
            rotated_worker_workspace(address, user_key);
        std::fs::write(dir.path().join("upload.txt"), b"content").expect("the upload file");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.attachment_put(&asked, "item-1", "upload.txt", None, None).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = write_failure(call.await.expect("the call finishes"));
        assert!(matches!(error, VaultToolError::Vault(VaultError::KeyRotated)), "{error}");
        assert!(session.is_locked());
    }

    /// `create` returns a Crypto failure through `done` and audits the id the
    /// item landed under, rather than swallowing it.
    #[tokio::test]
    async fn create_propagates_a_name_decrypt_failure_and_names_the_id() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        let created = serde_json::json!({
            "id": "new-item",
            "name": "2.bad|bad|bad",
        })
        .to_string();
        let address = serve_steps(synced_steps(vec![Step {
            path: "/api/ciphers",
            reply: Reply::Json(created),
            pause: None,
        }]))
        .await;
        let (workspace, facade, caller, dir, mut rx, session) =
            unlocked_worker_workspace(address, make_symmetric_key(), sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .create(&asked, &CreateInput { name: "bank".to_owned(), ..Default::default() })
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        // **The item exists, so the copy says so.** The 2xx landed before the
        // name could not be read; the error is not the nothing-ran class.
        let error = call.await.expect("the call finishes").expect_err("the name is unreadable");
        let copy = error.to_string();
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert!(
            copy.contains("the item 'new-item' was created but its name could not be read"),
            "{copy}"
        );
        assert!(matches!(error, VaultToolError::Vault(VaultError::Crypto(_))), "{error:?}");
        assert!(session.is_locked(), "the crypto failure drops the keys");
        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> =
            audit.lines().map(|line| serde_json::from_str(line).expect("json")).collect();
        let calls: Vec<&serde_json::Value> =
            lines.iter().filter(|line| line.get("tool").is_some()).collect();
        assert_eq!(calls.len(), 1, "one call line, not two: {audit}");
        assert_eq!(calls[0]["item_id"], "new-item", "the line names the id that landed");
        assert!(
            lines.iter().any(|line| line["event"] == "lock"),
            "the crypto failure locked the session and recorded it: {audit}",
        );
    }

    /// Vaultwarden 1.37 refuses a `CipherData` without `encryptedFor`; the
    /// create must stamp the account id the write-path sync carries.
    #[tokio::test]
    async fn a_create_sends_the_synced_user_id_in_encrypted_for() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let (address, body) = serve_write_capture(sync, "/api/ciphers").await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, make_symmetric_key(), sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .create(&asked, &CreateInput { name: "bank".to_owned(), ..Default::default() })
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let created = call.await.expect("the call finishes").expect("the create");

        assert_eq!(created["id"], "new-item");
        let body = body.await.expect("the create body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        assert_eq!(body["encryptedFor"], "user-1", "{body}");
    }

    /// **The whole point of the file inputs: the value comes from the file
    /// itself.** The tool layer proves the arguments carry only a path; here
    /// the vault reads that path and stores the value.
    #[tokio::test]
    async fn a_password_file_reaches_the_vault_from_the_file() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        const SECRET: &str = "correct horse battery staple";
        let user_key = make_symmetric_key();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let (address, body) = serve_write_capture(sync, "/api/ciphers").await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("pinterest.txt"), format!("{SECRET}\n"))
            .expect("the password file");

        let input = CreateInput {
            name: "pinterest".to_owned(),
            password_file: Some("pinterest.txt".to_owned()),
            ..Default::default()
        };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.create(&asked, &input).await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let created = call.await.expect("the call finishes").expect("the create");

        assert_eq!(created["id"], "new-item");
        let body = body.await.expect("the create body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let stored = body["login"]["password"].as_str().expect("a password landed");
        assert_eq!(
            decrypt_str(stored, &user_key).expect("the password decrypts"),
            SECRET,
            "the file's value, with its trailing newline stripped",
        );
    }

    /// **The TOTP seed is a file too.** The stored seed decrypts to the
    /// file's content, and the card names the field without ever drawing it.
    #[tokio::test]
    async fn a_totp_file_reaches_the_vault_from_the_file() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        const SEED: &str = "JBSWY3DPEHPK3PXP";
        let user_key = make_symmetric_key();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let (address, body) = serve_write_capture(sync, "/api/ciphers").await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("totp.txt"), format!("{SEED}\n")).expect("the seed file");

        let input = CreateInput {
            name: "bank".to_owned(),
            totp_file: Some("totp.txt".to_owned()),
            ..Default::default()
        };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.create(&asked, &input).await })
        };
        let draft = parked_draft(&mut rx).await;
        assert_eq!(draft.masked_diff.as_deref(), Some("new login: name, totp"));
        approve(&workspace, &caller, draft.id);
        call.await.expect("the call finishes").expect("the create");

        let body = body.await.expect("the create body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let stored = body.pointer("/login/totp").and_then(Value::as_str).expect("a seed landed");
        assert_eq!(decrypt_str(stored, &user_key).expect("the seed decrypts"), SEED);
    }

    /// **The card's number and CVV are files too.** Both stored values
    /// decrypt to their file contents, so no secret crosses the call.
    #[tokio::test]
    async fn card_number_and_cvv_reach_the_vault_from_their_files() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        const NUMBER: &str = "4111111111111111";
        const CVV: &str = "123";
        let user_key = make_symmetric_key();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let (address, body) = serve_write_capture(sync, "/api/ciphers").await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("number.txt"), format!("{NUMBER}\n"))
            .expect("the number file");
        std::fs::write(dir.path().join("cvv.txt"), format!("{CVV}\n")).expect("the CVV file");

        let input = CreateInput {
            name: "travel card".to_owned(),
            kind: Some("card".to_owned()),
            number_file: Some("number.txt".to_owned()),
            code_file: Some("cvv.txt".to_owned()),
            ..Default::default()
        };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.create(&asked, &input).await })
        };
        let draft = parked_draft(&mut rx).await;
        assert_eq!(draft.masked_diff.as_deref(), Some("new card: name, card number, CVV"));
        approve(&workspace, &caller, draft.id);
        let created = call.await.expect("the call finishes").expect("the create");

        assert_eq!(created["id"], "new-item");
        let body = body.await.expect("the create body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let number = body.pointer("/card/number").and_then(Value::as_str).expect("a number landed");
        let code = body.pointer("/card/code").and_then(Value::as_str).expect("a CVV landed");
        assert_eq!(decrypt_str(number, &user_key).expect("the number decrypts"), NUMBER);
        assert_eq!(decrypt_str(code, &user_key).expect("the CVV decrypts"), CVV);
    }

    /// A custom field's value arrives from its own file, with the field's
    /// type kept, and the card lists custom fields without drawing values.
    #[tokio::test]
    async fn custom_field_files_reach_the_vault_with_their_type() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let (address, body) = serve_write_capture(sync, "/api/ciphers").await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("recovery.txt"), b"recovery-code\n").expect("the file");

        let input = CreateInput {
            name: "bank".to_owned(),
            custom_fields_files: Some(vec![CustomFieldFileInput {
                name: "recovery".to_owned(),
                path: "recovery.txt".to_owned(),
                kind: Some("hidden".to_owned()),
            }]),
            ..Default::default()
        };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.create(&asked, &input).await })
        };
        let draft = parked_draft(&mut rx).await;
        assert_eq!(draft.masked_diff.as_deref(), Some("new login: name, custom fields"));
        approve(&workspace, &caller, draft.id);
        call.await.expect("the call finishes").expect("the create");

        let body = body.await.expect("the create body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let field = &body["fields"][0];
        assert_eq!(field["type"], 1, "a hidden field keeps its kind");
        let name = field["name"].as_str().expect("a name landed");
        assert_eq!(decrypt_str(name, &user_key).expect("the name decrypts"), "recovery");
        let value = field["value"].as_str().expect("a value landed");
        assert_eq!(
            decrypt_str(value, &user_key).expect("the value decrypts"),
            "recovery-code",
            "the file's value, with its trailing newline stripped",
        );
    }

    /// **A generated password never exists in anyone's context.** It is
    /// minted in process, stored, and the result does not carry it.
    #[tokio::test]
    async fn generate_mints_a_password_without_answering_it() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let (address, body) = serve_write_capture(sync, "/api/ciphers").await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));

        let input = CreateInput { name: "bank".to_owned(), generate: true, ..Default::default() };

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.create(&asked, &input).await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let created = call.await.expect("the call finishes").expect("the create");

        let body = body.await.expect("the create body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let stored = body["login"]["password"].as_str().expect("a password landed");
        let minted = decrypt_str(stored, &user_key).expect("the password decrypts");
        assert!(minted.len() >= 16, "a generated password is long enough: {minted:?}");
        assert!(!created.to_string().contains(&minted), "the result never answers the password");
    }

    /// A generated password and a password file are two answers to one
    /// question, refused together before any card parks.
    #[tokio::test]
    async fn generate_and_a_password_file_are_refused_together() {
        let (_workspace, facade, caller, dir, _rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("pw.txt"), b"x").expect("the file");
        let input = CreateInput {
            name: "bank".to_owned(),
            password_file: Some("pw.txt".to_owned()),
            generate: true,
            ..Default::default()
        };

        let error = facade
            .create(&caller, &input)
            .await
            .expect_err("generate and a file are refused together");
        assert!(error.to_string().contains("generate"), "{error}");
    }

    /// An update's TOTP seed is a file too: the stored seed decrypts to the
    /// file's content.
    #[tokio::test]
    async fn an_update_reads_a_totp_file() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        const SEED: &str = "JBSWY3DPEHPK3PXP";
        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": crate::vault::crypto::encrypt_str("bank", &user_key).expect("name"),
            "login": {},
        });
        // The sync after the gate carries the item as it stands; the PUT is
        // built from that copy.
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let (address, body) = serve_capture(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("totp.txt"), format!("{SEED}\n")).expect("the seed file");

        let files = WriteFiles { totp_file: Some("totp.txt".to_owned()), ..Default::default() };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &PatchInput::default(), &files).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        assert_eq!(draft.masked_diff.as_deref(), Some("totp"));
        approve(&workspace, &caller, draft.id);
        call.await.expect("the call finishes").expect("the update");

        let body = body.await.expect("the update body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let stored = body.pointer("/login/totp").and_then(Value::as_str).expect("a seed landed");
        assert_eq!(decrypt_str(stored, &user_key).expect("the seed decrypts"), SEED);
    }

    /// **A fail-closed patch refusal is not a stale-key signal.** An existing
    /// entry the session cannot read fails the change with a plain sentence
    /// and leaves the session unlocked; propagating the crypto error would
    /// drop every key the other parked cards are waiting on.
    #[tokio::test]
    async fn an_unreadable_entry_refuses_the_patch_without_locking() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use crate::vault::session::test_keys_present;

        let user_key = make_symmetric_key();
        let other_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("name"),
            "login": { "uri": encrypt_str("https://old.example", &other_key).expect("the uri") },
        });
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let (address, _body) =
            serve_capture(vec![("/api/ciphers/item-1", cipher.to_string()), ("/api/sync", sync)])
                .await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let patch =
            PatchInput { uri: Some("https://new.example".to_owned()), ..Default::default() };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let error = call.await.expect("the call finishes").expect_err("the patch is refused");
        let text = error.to_string();
        assert!(text.contains("could not be read"), "a plain refusal: {text}");
        assert!(
            test_keys_present(&session),
            "a refused patch does not drop the shared session's keys",
        );
    }

    /// **An update's card number and CVV are files too.**
    #[tokio::test]
    async fn an_update_reads_card_number_and_cvv_files() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        const NUMBER: &str = "4111111111111111";
        const CVV: &str = "456";
        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 3,
            "name": crate::vault::crypto::encrypt_str("travel card", &user_key).expect("name"),
            "card": {},
        });
        // The sync after the gate carries the item as it stands; the PUT is
        // built from that copy.
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let (address, body) = serve_capture(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("number.txt"), format!("{NUMBER}\n"))
            .expect("the number file");
        std::fs::write(dir.path().join("cvv.txt"), format!("{CVV}\n")).expect("the CVV file");

        let files = WriteFiles {
            number_file: Some("number.txt".to_owned()),
            code_file: Some("cvv.txt".to_owned()),
            ..Default::default()
        };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.update(&asked, "item-1", &PatchInput::default(), &files).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        assert_eq!(draft.masked_diff.as_deref(), Some("card details changed"));
        approve(&workspace, &caller, draft.id);
        call.await.expect("the call finishes").expect("the update");

        let body = body.await.expect("the update body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let number = body.pointer("/card/number").and_then(Value::as_str).expect("a number landed");
        let code = body.pointer("/card/code").and_then(Value::as_str).expect("a CVV landed");
        assert_eq!(decrypt_str(number, &user_key).expect("the number decrypts"), NUMBER);
        assert_eq!(decrypt_str(code, &user_key).expect("the CVV decrypts"), CVV);
    }

    /// The newline rule over every branch that matters: a CRLF is one
    /// newline, a value without one is unchanged, and only one is dropped.
    #[tokio::test]
    async fn a_credential_file_strips_exactly_one_trailing_newline() {
        let (workspace, _facade, caller, dir, _rx) = locked_worker_workspace();
        for (contents, expected) in
            [("x\r\n", "x"), ("x", "x"), ("x\n\n", "x\n"), ("x\ny\n", "x\ny")]
        {
            std::fs::write(dir.path().join("value.txt"), contents).expect("the file");
            let value = resolve_credential_file(
                workspace.as_ref(),
                &caller,
                None,
                Some("value.txt"),
                "password",
            )
            .await
            .expect("the file resolves")
            .expect("a value");
            assert_eq!(value, expected, "contents {contents:?}");
        }
    }

    /// The cap is a bound, not a threshold: exactly the cap is accepted.
    #[tokio::test]
    async fn a_credential_file_at_the_cap_is_accepted() {
        let (workspace, _facade, caller, dir, _rx) = locked_worker_workspace();
        let at_cap = usize::try_from(MAX_CREDENTIAL_BYTES).expect("the cap fits a usize");
        std::fs::write(dir.path().join("full.txt"), vec![b'x'; at_cap]).expect("the file");
        let value = resolve_credential_file(
            workspace.as_ref(),
            &caller,
            None,
            Some("full.txt"),
            "password",
        )
        .await
        .expect("the file resolves")
        .expect("a value");
        assert_eq!(value.len(), at_cap);
    }

    /// A credential file is small and regular: an oversized file is refused
    /// before a byte is read, and a FIFO is refused rather than blocking the
    /// read forever.
    #[tokio::test]
    async fn an_oversized_or_special_credential_file_is_refused() {
        let (workspace, _facade, caller, dir, _rx) = locked_worker_workspace();
        let over = usize::try_from(MAX_CREDENTIAL_BYTES + 1).expect("the cap fits a usize");
        std::fs::write(dir.path().join("big.txt"), vec![b'x'; over]).expect("the file");
        let error =
            resolve_credential_file(workspace.as_ref(), &caller, None, Some("big.txt"), "password")
                .await
                .expect_err("over the cap is refused");
        // **The exact sentence, and the size is not in it**: a credential's
        // length is a hint about its content, so the refusal names the cap
        // and nothing the file itself said.
        assert_eq!(
            error.to_string(),
            format!("the password file is over the {MAX_CREDENTIAL_BYTES} byte cap"),
        );

        let fifo = dir.path().join("pipe");
        let status = std::process::Command::new("mkfifo").arg(&fifo).status().expect("mkfifo runs");
        assert!(status.success(), "mkfifo makes the fifo");

        // The control has to fail rather than hang: if the is_file guard went
        // away, the read would block in the blocking pool forever, and a
        // panic on a tokio timeout would wait on that pool at teardown. A
        // plain thread with a channel timeout reports the wedge as red.
        let (tx, rx) = std::sync::mpsc::channel();
        let host = Arc::clone(&workspace);
        let seat = caller.clone();
        let handle = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let result = runtime.block_on(resolve_credential_file(
                host.as_ref(),
                &seat,
                None,
                Some("pipe"),
                "password",
            ));
            let _ = tx.send(result);
        });
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Err(error)) => {
                assert!(error.to_string().contains("not a regular file"), "{error}");
            }
            Ok(Ok(_)) => panic!("a fifo is not refused"),
            Err(error) => panic!("the fifo read did not return within 5s: {error}"),
        }
        let _ = handle.join();
    }

    /// One trailing newline is the file writer's, not the value's, so it is
    /// dropped; a newline inside the value is kept.
    #[tokio::test]
    async fn a_file_strips_one_trailing_newline_and_keeps_the_rest() {
        use crate::vault::crypto::{decrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let sync =
            serde_json::json!({ "profile": { "key": "unlocked-key", "id": "user-1" } }).to_string();
        let (address, body) = serve_write_capture(sync, "/api/ciphers").await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("pw.txt"), b"first\nsecond\n").expect("the password file");
        std::fs::write(dir.path().join("note.txt"), b"note body\n").expect("the note file");

        let input = CreateInput {
            name: "bank".to_owned(),
            password_file: Some("pw.txt".to_owned()),
            notes_file: Some("note.txt".to_owned()),
            ..Default::default()
        };
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.create(&asked, &input).await })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        call.await.expect("the call finishes").expect("the create");

        let body = body.await.expect("the create body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let password = body["login"]["password"].as_str().expect("a password landed");
        let notes = body["notes"].as_str().expect("the notes landed");
        assert_eq!(decrypt_str(password, &user_key).expect("the password"), "first\nsecond");
        assert_eq!(decrypt_str(notes, &user_key).expect("the notes"), "note body");
    }

    /// Inline and file are mutually exclusive so a caller never has to know
    /// a precedence rule; the refusal names both.
    #[tokio::test]
    async fn inline_and_file_for_one_field_are_refused_naming_both() {
        let (_workspace, facade, caller, dir, _rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("pw.txt"), b"x").expect("the file");

        let input = CreateInput {
            name: "bank".to_owned(),
            password: Some("inline".to_owned()),
            password_file: Some("pw.txt".to_owned()),
            ..Default::default()
        };
        let error = facade.create(&caller, &input).await.expect_err("both is refused");
        let text = error.to_string();
        assert!(
            text.contains("`password`") && text.contains("`password_file`"),
            "the refusal names both: {text}",
        );
        assert!(text.contains("both set"), "the refusal says why: {text}");

        let patch = PatchInput { notes: Some("inline".to_owned()), ..Default::default() };
        let error = facade
            .update(
                &caller,
                "item-1",
                &patch,
                &WriteFiles { notes_file: Some("pw.txt".to_owned()), ..Default::default() },
            )
            .await
            .expect_err("both is refused");
        let text = error.to_string();
        assert!(
            text.contains("`notes`") && text.contains("`notes_file`"),
            "the refusal names both: {text}",
        );
    }

    /// The same containment rule the attachment paths carry: a credential
    /// file must resolve inside the session's working directory.
    #[tokio::test]
    async fn a_credential_file_outside_the_working_directory_is_refused() {
        let (_workspace, facade, caller, _dir, _rx) = locked_worker_workspace();
        let outside = tempfile::tempdir().expect("outside");
        let path = outside.path().join("secret");
        std::fs::write(&path, b"x").expect("the outside file");

        let input = CreateInput {
            name: "bank".to_owned(),
            password_file: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let error = facade.create(&caller, &input).await.expect_err("outside is refused");
        assert!(
            error.to_string().contains("outside this session's working directory"),
            "the attachment wording is reused: {error}",
        );
    }

    /// Making `patch` optional must not turn an empty update into a no-op:
    /// with no field and no file, the facade still refuses.
    #[tokio::test]
    async fn an_update_with_no_field_and_no_file_changes_nothing() {
        let (_workspace, facade, caller, _dir, _rx) = locked_worker_workspace();
        let error = facade
            .update(&caller, "item-1", &PatchInput::default(), &WriteFiles::default())
            .await
            .expect_err("an empty patch is refused");
        assert!(
            error.to_string().contains("the patch changes no fields"),
            "the existing refusal is kept: {error}",
        );
    }

    /// Both file fields reach an update, and a patch that names neither
    /// still behaves as today.
    #[tokio::test]
    async fn an_update_reads_both_file_fields() {
        use crate::vault::crypto::{decrypt_str, encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let cipher = serde_json::json!({ "id": "item-1", "type": 1, "name": name, "login": {} });
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let (address, body) = serve_capture(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key.clone(), sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("pw.txt"), b"pw-value\n").expect("the password file");
        std::fs::write(dir.path().join("note.txt"), b"note-value\n").expect("the note file");

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .update(
                        &asked,
                        "item-1",
                        &PatchInput::default(),
                        &WriteFiles {
                            password_file: Some("pw.txt".to_owned()),
                            notes_file: Some("note.txt".to_owned()),
                            ..Default::default()
                        },
                    )
                    .await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let updated = call.await.expect("the call finishes").expect("the update");
        assert_eq!(updated["updated"], true);

        let body = body.await.expect("the update body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        let password = body["login"]["password"].as_str().expect("a password landed");
        let notes = body["notes"].as_str().expect("the notes landed");
        assert_eq!(decrypt_str(password, &user_key).expect("the password"), "pw-value");
        assert_eq!(decrypt_str(notes, &user_key).expect("the notes"), "note-value");
    }

    /// The PUT deserializes the same `CipherData`; Vaultwarden's cipher
    /// response carries no `encryptedFor`, so the update stamps it too.
    #[tokio::test]
    async fn an_update_sends_the_synced_user_id_in_encrypted_for() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let cipher = serde_json::json!({ "id": "item-1", "type": 1, "name": name, "login": {} });
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let (address, body) = serve_capture(vec![
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/sync", sync),
            ("/api/ciphers/item-1", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                let patch = PatchInput { password: Some("new".to_owned()), ..Default::default() };
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let draft = parked_draft(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let updated = call.await.expect("the call finishes").expect("the update");

        assert_eq!(updated["updated"], true);
        let body = body.await.expect("the update body");
        let body: Value = serde_json::from_str(&body).expect("the body is JSON");
        assert_eq!(body["encryptedFor"], "user-1", "{body}");
    }

    /// A sync that carries no user id cannot stamp the cipher, so the create
    /// fails by name instead of sending a body the server rejects. An empty
    /// id is as unusable as an absent one.
    #[tokio::test]
    async fn a_create_without_a_synced_user_id_is_refused() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        for profile in [
            serde_json::json!({ "key": "unlocked-key" }),
            serde_json::json!({ "key": "unlocked-key", "id": "" }),
        ] {
            let sync = serde_json::json!({ "profile": profile }).to_string();
            let address = serve_steps(vec![Step {
                path: "/api/sync",
                reply: Reply::Json(sync),
                pause: None,
            }])
            .await;
            let (workspace, facade, caller, _dir, mut rx, _session) = unlocked_worker_workspace(
                address,
                make_symmetric_key(),
                sha256_hex(b"unlocked-key"),
            );
            let asked = caller.clone();
            let call = {
                let facade = Arc::clone(&facade);
                tokio::spawn(async move {
                    facade
                        .create(
                            &asked,
                            &CreateInput { name: "bank".to_owned(), ..Default::default() },
                        )
                        .await
                })
            };
            let draft = parked_draft(&mut rx).await;
            approve(&workspace, &caller, draft.id);
            let result = call.await.expect("the call finishes");

            assert!(
                matches!(
                    &result,
                    Err(VaultToolError::DidNotRun(error))
                        if matches!(error.as_ref(), VaultToolError::Message(message) if message.contains("account id"))
                ),
                "{result:?}",
            );
        }
    }

    /// A missing organization key falls back; any other decrypt failure locks
    /// and restamps the cards still parked.
    #[tokio::test]
    async fn missing_key_falls_back_and_a_crypto_failure_locks_and_restamps() {
        use crate::vault::crypto::make_symmetric_key;

        let address = serve_steps(Vec::new()).await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            unlocked_worker_workspace(address, make_symmetric_key(), String::new());
        let (other, _held) = workspace.asks.register(
            &caller,
            VaultDraft::new(VaultTool::Search, "another call"),
            false,
        );
        while rx.try_recv().is_ok() {}

        let missing = facade
            .fallback_or_lock(
                &session,
                &caller,
                Some("item-1"),
                Err(VaultToolError::Vault(VaultError::MissingKey("org-1".to_owned()))),
                "fallback".to_owned(),
            )
            .expect("MissingKey falls back");
        assert_eq!(missing, "fallback");
        assert!(!session.is_locked(), "a missing org key does not lock the account");

        let error = facade
            .fallback_or_lock(
                &session,
                &caller,
                Some("item-1"),
                Err(VaultToolError::Vault(VaultError::Crypto(anyhow::anyhow!("rotated")))),
                "fallback".to_owned(),
            )
            .expect_err("a crypto failure surfaces");
        assert!(matches!(error, VaultToolError::Vault(VaultError::Crypto(_))), "{error}");
        assert!(session.is_locked(), "the stale keys are dropped");

        let mut restamped = None;
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id == other
            {
                restamped = Some(draft);
            }
        }
        assert!(
            restamped.is_some_and(|draft| draft.needs_unlock),
            "the other card asks for the password again",
        );
    }

    /// A decryption failure inside an approved call drops the keys and
    /// restamps every other parked card as needing the password.
    #[tokio::test]
    async fn a_decryption_failure_locks_and_restamps_the_parked_cards() {
        use crate::vault::crypto::make_symmetric_key;

        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            Arc::new(test_session(&config, Some(dir.path()), "store").expect("a session"));
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        *workspace.vault.write() = Some(Arc::clone(&session));
        let caller = SessionSlot::orchestrator("Default", "forge");
        let (other, _held) = workspace.asks.register(
            &caller,
            VaultDraft::new(VaultTool::Search, "another call"),
            false,
        );
        while rx.try_recv().is_ok() {}

        let approved = Approved {
            asks: Arc::clone(&workspace.asks),
            session: Arc::clone(&session),
            keys: session.keys().expect("the installed keys"),
            caller: caller.clone(),
            tool: VaultTool::Get,
            item_id: Some("item-1".to_owned()),
            item_name: Some("bank".to_owned()),
            field: None,
        };
        let error = approved
            .done::<()>(Err(VaultToolError::Vault(VaultError::Crypto(anyhow::anyhow!(
                "keys rotated"
            )))))
            .expect_err("the crypto failure is returned");

        assert!(session.is_locked(), "the stale keys are dropped: {error}");
        let mut restamped = None;
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id == other
            {
                restamped = Some(draft);
            }
        }
        let restamped = restamped.expect("the other card is restamped");
        assert!(restamped.needs_unlock, "the other card asks for the password again");
        assert!(
            audit_text(&dir).contains("\"result\":\"failed: crypto\""),
            "the outcome names the class, never the chain: {}",
            audit_text(&dir),
        );
    }

    /// A locked search parks the query rather than failing on the sync.
    #[tokio::test]
    async fn a_locked_search_parks_the_query() {
        let (workspace, facade, caller, mut rx) = locked_workspace();
        let asked = caller.clone();
        let task = tokio::spawn(async move { facade.search(&asked, "bank", None).await });

        let draft = parked_draft(&mut rx).await;
        assert!(draft.needs_unlock);
        assert!(draft.summary.contains("search for 'bank'"), "{}", draft.summary);

        decline(&workspace, &caller, draft.id);
        assert!(matches!(task.await.expect("the call finishes"), Err(VaultToolError::Rejected)));
    }

    /// **One approval runs every action, in the listed order.** Create,
    /// update and trash against the fake server: the card lists three actions
    /// in order, one approval settles them all, and the server sees the
    /// requests in that same order.
    #[tokio::test]
    async fn one_approval_runs_every_action_in_order() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {},
        });
        let sync = serde_json::json!({
            "profile": { "key": "unlocked-key", "id": "user-1" },
            "ciphers": [cipher.clone()],
        })
        .to_string();
        let cipher = cipher.to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/sync", Reply::Json(sync.clone())),
            step("/api/ciphers", Reply::Json(r#"{"id":"new-1"}"#.to_owned())),
            step("/api/sync", Reply::Json(sync)),
            step("/api/ciphers/item-1", Reply::Json("{}".to_owned())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
            step("/api/ciphers/item-1/delete", Reply::Json("{}".to_owned())),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Create(CreateInput {
                                name: "new-item".to_owned(),
                                ..Default::default()
                            }),
                            VaultAction::Update {
                                id: "item-1".to_owned(),
                                patch: PatchInput {
                                    name: Some("renamed".to_owned()),
                                    ..Default::default()
                                },
                                files: WriteFiles::default(),
                            },
                            VaultAction::Trash { id: "item-1".to_owned() },
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert_eq!(draft.summary, "3 vault actions, applied in order");
        assert!(!draft.needs_unlock);
        assert_eq!(draft.actions.len(), 3);
        assert_eq!(draft.actions[0].tool, VaultTool::Create);
        assert_eq!(draft.actions[1].tool, VaultTool::Update);
        assert_eq!(draft.actions[2].tool, VaultTool::Trash);
        assert_eq!(draft.actions[0].summary, "create a login 'new-item'");
        assert_eq!(draft.actions[1].summary, "change name on 'bank'");
        assert_eq!(draft.actions[2].summary, "move 'bank' to the trash");
        assert!(!call.is_finished(), "nothing runs before the approval");

        approve(&workspace, &caller, draft.id);
        let outcome = call.await.expect("the call finishes").expect("the batch runs");
        assert_eq!(outcome.results.len(), 3);
        assert_eq!(outcome.results[0].tool, VaultTool::Create);
        let created = outcome.results[0].result.as_ref().expect("the create applied");
        assert_eq!(created["id"], "new-1");
        assert_eq!(created["name"], "new-item");
        assert_eq!(created["type"], "login");
        assert_eq!(outcome.results[1].tool, VaultTool::Update);
        let updated = outcome.results[1].result.as_ref().expect("the update applied");
        assert_eq!(updated["id"], "item-1");
        assert_eq!(updated["name"], "renamed");
        assert_eq!(updated["updated"], true);
        assert_eq!(outcome.results[2].tool, VaultTool::Trash);
        let trashed = outcome.results[2].result.as_ref().expect("the trash applied");
        assert_eq!(trashed["id"], "item-1");
        assert_eq!(trashed["name"], "bank");
        assert_eq!(trashed["trashed"], true);
    }

    /// **One decline runs nothing and audits every action `not run`**, and no
    /// vault request is sent.
    #[tokio::test]
    async fn a_declined_batch_runs_nothing_and_audits_every_action_not_run() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Search { query: "bank".to_owned(), limit: None },
                            VaultAction::Create(CreateInput {
                                name: "new-item".to_owned(),
                                ..Default::default()
                            }),
                            VaultAction::FolderList,
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(draft.needs_unlock);
        assert_eq!(draft.actions.len(), 3);
        decline(&workspace, &caller, draft.id);
        assert!(
            matches!(call.await.expect("the call finishes"), Err(VaultToolError::Rejected)),
            "a declined batch runs nothing"
        );

        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 3, "one audit line per action: {audit}");
        let tools: Vec<&str> = lines.iter().filter_map(|line| line["tool"].as_str()).collect();
        assert_eq!(tools, ["vault__search", "vault__create", "vault__folder_list"]);
        for line in &lines {
            assert_eq!(line["decision"], "decline");
            assert_eq!(line["result"], "not run");
        }
    }

    /// One send-back carries one note for the whole batch, runs none and
    /// audits every action `not run`.
    #[tokio::test]
    async fn a_sent_back_batch_runs_nothing_and_carries_one_note() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Search { query: "bank".to_owned(), limit: None },
                            VaultAction::FolderList,
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(
            workspace.asks.resolve(
                draft.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::SendBack {
                        note: "split it into two calls".to_owned()
                    },
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the answer lands on the parked batch",
        );
        match call.await.expect("the call finishes") {
            Err(VaultToolError::SentBack { note }) => assert_eq!(note, "split it into two calls"),
            Err(other) => panic!("a send-back must not run the batch: {other:?}"),
            Ok(_) => panic!("a send-back must not run the batch"),
        }
        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 2, "one audit line per action: {audit}");
        for line in &lines {
            assert_eq!(line["decision"], "send_back");
            assert_eq!(line["result"], "not run");
        }
        assert!(!audit.contains("split it"), "the note never rides the audit: {audit}");
    }

    /// **A failed action does not stop the rest**, and the failed entry is
    /// reported by name with its error text. The fake server answers item 2's
    /// delete with a 404, so item 2 fails at run rather than at prepare.
    #[tokio::test]
    async fn a_failed_action_does_not_stop_the_rest_and_is_reported_by_name() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let cipher_with = |id: &str, name: &str| {
            serde_json::json!({
                "id": id,
                "type": 1,
                "name": encrypt_str(name, &user_key).expect("the name"),
                "login": {},
            })
            .to_string()
        };
        let first = cipher_with("item-1", "bank-1");
        let second = cipher_with("item-2", "bank-2");
        let third = cipher_with("item-3", "bank-3");
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/api/ciphers/item-1", Reply::Json(first.clone())),
            step("/api/ciphers/item-2", Reply::Json(second.clone())),
            step("/api/ciphers/item-3", Reply::Json(third.clone())),
            step("/api/ciphers/item-1", Reply::Json(first)),
            step("/api/ciphers/item-1/delete", Reply::Json("{}".to_owned())),
            step("/api/ciphers/item-2", Reply::Json(second)),
            step(
                "/api/ciphers/item-2/delete",
                Reply::Status { code: 404, body: r#"{"message":"gone"}"#.to_owned() },
            ),
            step("/api/ciphers/item-3", Reply::Json(third)),
            step("/api/ciphers/item-3/delete", Reply::Json("{}".to_owned())),
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Trash { id: "item-1".to_owned() },
                            VaultAction::Trash { id: "item-2".to_owned() },
                            VaultAction::Trash { id: "item-3".to_owned() },
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert_eq!(draft.actions.len(), 3);
        approve(&workspace, &caller, draft.id);
        let outcome =
            call.await.expect("the call finishes").expect("the batch returns per-item outcomes");
        assert_eq!(outcome.results.len(), 3);
        assert!(outcome.results[0].result.is_ok(), "{:?}", outcome.results[0].result);
        let failed = outcome.results[1].result.as_ref().expect_err("item 2 failed");
        assert!(failed.contains("not found"), "{failed}");
        assert!(failed.contains("the operation did not run"), "{failed}");
        assert!(
            outcome.results[1].summary.contains("bank-2"),
            "the failed entry names its action: {}",
            outcome.results[1].summary
        );
        assert!(outcome.results[2].result.is_ok(), "{:?}", outcome.results[2].result);
        // The failed item's own audit line carries its failure class, once.
        let audit = audit_text(&dir);
        let failed_lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line["item_id"] == "item-2")
            .collect();
        assert_eq!(failed_lines.len(), 1, "one audit line for the failed item: {audit}");
        assert_eq!(failed_lines[0]["decision"], "approve");
        assert_eq!(failed_lines[0]["result"], "failed: not_found");
    }

    /// A write whose reply cannot be read keeps its `MayHaveLanded` outcome
    /// class on its own entry.
    #[tokio::test]
    async fn a_write_failure_in_a_batch_keeps_its_outcome_class() {
        use crate::vault::crypto::{make_symmetric_key, sha256_hex};

        let address = serve_steps(synced_steps(vec![Step {
            path: "/api/ciphers",
            reply: Reply::Json("this is not json".to_owned()),
            pause: None,
        }]))
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, make_symmetric_key(), sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Create(CreateInput {
                            name: "bank".to_owned(),
                            ..Default::default()
                        })],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let outcome =
            call.await.expect("the call finishes").expect("the batch returns per-item outcomes");
        assert_eq!(outcome.results.len(), 1);
        let error = outcome.results[0].result.as_ref().expect_err("the create failed");
        assert!(
            error.starts_with(
                "the server answered but the reply could not be read; check before retrying: "
            ),
            "{error}"
        );
        assert!(!error.starts_with("the operation did not run"), "{error}");
    }

    /// Every action in an approved batch writes its own audit line with its
    /// tool, item and field.
    #[tokio::test]
    async fn every_action_in_a_batch_writes_its_own_audit_line() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1/delete", "{}".to_owned()),
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            },
                            VaultAction::Trash { id: "item-1".to_owned() },
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        let outcome = call.await.expect("the call finishes").expect("the batch runs");
        assert!(outcome.results.iter().all(|item| item.result.is_ok()), "both actions applied");
        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 2, "one line per action: {audit}");
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["item_id"], "item-1");
        assert_eq!(lines[0]["item_name"], "bank");
        assert_eq!(lines[0]["field"], "password");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "ok");
        assert_eq!(lines[1]["tool"], "vault__trash");
        assert_eq!(lines[1]["item_id"], "item-1");
        assert_eq!(lines[1]["item_name"], "bank");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "ok");
    }

    /// **Whole-batch validation runs before any card parks.** An unlocked
    /// fill origin mismatch refuses the batch at prepare: the registry stays
    /// empty and no card is announced.
    #[tokio::test]
    async fn an_unlocked_fill_origin_mismatch_is_refused_before_the_card_parks() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};
        use forge_primitives::AskSource;

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "uri": encrypt_str("https://other.example/login", &user_key).expect("the uri"),
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![("/api/ciphers/item-1", cipher)]).await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let result = facade
            .batch(
                &caller,
                vec![VaultAction::Fill {
                    item_id: "item-1".to_owned(),
                    field: "password".to_owned(),
                    target: None,
                }],
            )
            .await;
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("the origin mismatch refuses the batch"),
        };
        assert!(message.contains("action 1 (vault__fill)"), "{message}");
        assert!(message.contains("nothing was typed"), "{message}");
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing parked in the registry");
        assert!(rx.try_recv().is_err(), "no card was announced");
        let audit = audit_text(&dir);
        assert!(
            !audit.lines().any(|line| line.contains("\"tool\"")),
            "a prepare refusal writes no audit line: {audit}"
        );
    }

    /// Multiple `get` actions with fields in one batch do not overwrite each
    /// other: each lands in its own private subdirectory.
    #[tokio::test]
    async fn two_reveals_in_one_batch_land_in_separate_directories() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            },
                            VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            },
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        let first_destination =
            draft.actions[0].destination.clone().expect("the first action names its directory");
        let second_destination =
            draft.actions[1].destination.clone().expect("the second action names its directory");
        assert_ne!(first_destination, second_destination, "each reveal has its own destination");
        approve(&workspace, &caller, draft.id);
        let outcome = call.await.expect("the call finishes").expect("the batch runs");
        let first = outcome.results[0].result.as_ref().expect("the first reveal");
        let second = outcome.results[1].result.as_ref().expect("the second reveal");
        let first_path = first["values"][0]["path"].as_str().expect("a path");
        let second_path = second["values"][0]["path"].as_str().expect("a path");
        assert_ne!(first_path, second_path, "the two files do not overwrite each other");
        assert_eq!(std::fs::read(first_path).expect("the first file"), b"hunter2");
        assert_eq!(std::fs::read(second_path).expect("the second file"), b"hunter2");
        assert!(
            first_path.starts_with(&first_destination),
            "{first_path} under {first_destination}"
        );
        assert!(
            second_path.starts_with(&second_destination),
            "{second_path} under {second_destination}"
        );
    }

    /// A batch reveal answers paths and never a value: neither the card nor
    /// the result carries the plaintext.
    #[tokio::test]
    async fn a_batch_reveal_answers_paths_and_never_a_value() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, String::new());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(
            !serde_json::to_string(&draft).expect("the draft serialises").contains("hunter2"),
            "the card never carries the value",
        );
        approve(&workspace, &caller, draft.id);
        let outcome = call.await.expect("the call finishes").expect("the batch runs");
        let value = outcome.results[0].result.as_ref().expect("the reveal");
        assert!(
            !value.to_string().contains("hunter2"),
            "the result never carries the value: {value}"
        );
        let path = value["values"][0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), b"hunter2");
    }

    /// The prepared attachment-byte total refuses when it crosses the cap,
    /// naming the action that crossed it.
    #[test]
    fn add_attachment_bytes_refuses_the_action_that_crosses_the_cap() {
        let total =
            add_attachment_bytes(1, VaultTool::AttachmentPut, 0, 6, 10).expect("under the cap");
        assert_eq!(total, 6);
        let refused =
            add_attachment_bytes(2, VaultTool::AttachmentPut, total, 6, 10).expect_err("over cap");
        let message = refused.to_string();
        assert!(message.contains("action 2"), "{message}");
        assert!(message.contains("vault__attachment_put"), "{message}");
        assert!(message.contains("10 byte cap"), "{message}");
        assert_eq!(
            add_attachment_bytes(2, VaultTool::AttachmentPut, 5, 5, 10).expect("at the cap"),
            10,
        );
    }

    /// A locked batch card is refilled after the unlock: the result rows and
    /// audit lines carry the decrypted names and fill origins the unlock made
    /// readable, with no second batch card.
    #[tokio::test]
    async fn a_locked_batch_refills_item_names_and_fill_origins() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "uri": encrypt_str("https://bank.example/login", &unlock.user_key)
                    .expect("the uri"),
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The refill after the unlock: the get, then the fill.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            // The run: the get, then the fill's own re-read.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get { id: "item-1".to_owned(), fields: Vec::new() },
                            VaultAction::Fill {
                                item_id: "item-1".to_owned(),
                                field: "password".to_owned(),
                                target: None,
                            },
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        assert_eq!(first.actions[0].summary, "read metadata for item item-1");
        assert!(first.actions[0].item_name.is_none(), "a locked row cannot name the item");
        assert_eq!(
            first.actions[1].summary,
            "type password for item item-1 into https://bank.example",
        );
        assert!(first.actions[1].item_name.is_none(), "a locked row cannot name the item");

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame {
                            if draft.id == first.id {
                                assert_batch_rows_key_free(
                                    &draft,
                                    "a re-emitted spent batch card",
                                );
                            } else {
                                panic!("a second batch card parked under a new id: {}", draft.id);
                            }
                        }
                    }
                }
            }
        })
        .await
        .expect("the one-step batch completes")
        .expect("the batch runs");
        assert_eq!(outcome.results[0].summary, "read metadata for 'bank'");
        assert_eq!(
            outcome.results[1].summary,
            "type password for 'bank' into https://bank.example (the item's URI is https://bank.example)"
        );
        assert_eq!(outcome.results[0].result.as_ref().expect("metadata")["name"], "bank");
        assert_eq!(outcome.results[1].result.as_ref().expect("fill")["filled"], true);
        assert_eq!(
            workspace.fills.lock().as_slice(),
            [(None, "hunter2".to_owned(), "https://bank.example".to_owned())],
        );
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one audit line per action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["item_name"], "bank");
        assert_eq!(lines[0]["result"], "ok");
        assert_eq!(lines[1]["tool"], "vault__fill");
        assert_eq!(lines[1]["item_name"], "bank");
        assert_eq!(lines[1]["result"], "ok");
    }

    /// A refused batch unlock re-parks a failure card naming the refusal whose
    /// rows are the as-parked key-free rows; its retry unlock runs the batch
    /// directly with no further approval card.
    #[tokio::test]
    async fn a_refused_batch_unlock_reparks_a_failure_card() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The folder_list run: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
            // The search run's sync.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::FolderList,
                            VaultAction::Search { query: "bank".to_owned(), limit: None },
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            failure.summary, "the master password was refused; type it again to retry",
            "the failure card names the refusal",
        );
        assert!(failure.needs_unlock, "the retry asks for the master password again");
        assert_eq!(
            failure.actions, first.actions,
            "the retry card re-parks the as-parked key-free rows",
        );
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the spent id is gone");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 1)],
            "exactly one failure card is parked",
        );
        assert!(!call.is_finished(), "the blocked batch stays parked behind the retry");

        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        // The retry's unlock runs the approved batch directly: no further
        // approval card parks.
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame {
                            if draft.id == first.id || draft.id == failure.id {
                                assert_batch_rows_key_free(
                                    &draft,
                                    "a re-emitted spent batch card",
                                );
                            } else {
                                panic!("another batch card parked: {}", draft.id);
                            }
                        }
                    }
                }
            }
        })
        .await
        .expect("the call completes")
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        assert!(outcome.results[0].result.is_ok(), "{:?}", outcome.results[0].result);
        assert_eq!(
            outcome.results[1].result.as_ref().expect("search")["items"],
            serde_json::json!([])
        );
    }

    /// A batch card that parks unlocked and locks while it waits re-parks the
    /// lock retry card on a no-material approval, and its retry unlock runs
    /// the already-approved batch with no further approval card.
    #[tokio::test]
    async fn a_batch_that_relocks_under_its_approved_card_reparks_unlock_then_runs() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The folder_list run: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
            // The folder_create run: ensure_keys_current's sync, then the create.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(r#"{"id":"f-1"}"#.to_owned())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::FolderList,
                            VaultAction::FolderCreate { name: "f".to_owned() },
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        // The vault locks while the batch card waits, and the approval
        // carries no unlock material.
        session.lock();
        approve(&workspace, &caller, first.id);
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            failure.summary, "the vault locked while the card waited; unlock it again to retry",
            "the card names the lock that broke it",
        );
        assert!(failure.needs_unlock, "the retry asks for the unlock again");
        assert!(!call.is_finished(), "the batch waits behind its failure card");

        // The retry opens the door, and the batch the person already approved
        // runs with no further approval card.
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame
                            && draft.id != first.id
                            && draft.id != failure.id
                        {
                            panic!("another batch card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the batch completes")
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        assert_eq!(
            outcome.results[0].result.as_ref().expect("folders listed")["folders"],
            serde_json::json!([])
        );
        assert_eq!(outcome.results[1].result.as_ref().expect("folder created")["id"], "f-1");
        let audit = audit_text(&dir);
        assert_eq!(
            audit
                .matches(
                    "failed: the session locked after the operation was approved; the door was lost"
                )
                .count(),
            2,
            "one door-lost line per action: {audit}",
        );
    }

    /// A `[vault]` reload between park and approval runs nothing and audits
    /// every action failed; the batch gate checks reload after the answer.
    #[tokio::test]
    async fn a_batch_whose_session_reloaded_runs_nothing_and_audits_every_action() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Search { query: "bank".to_owned(), limit: None },
                            VaultAction::FolderList,
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        approve(&workspace, &caller, draft.id);
        let result = call.await.expect("the call finishes");
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("the reload refuses the batch"),
        };
        assert!(message.contains("configuration changed"), "{message}");

        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 2, "one line per action: {audit}");
        let tools: Vec<&str> = lines.iter().filter_map(|line| line["tool"].as_str()).collect();
        assert_eq!(tools, ["vault__search", "vault__folder_list"]);
        for line in &lines {
            assert_eq!(line["decision"], "approve");
            assert_eq!(line["result"], "failed: the vault configuration changed");
        }
    }

    /// An unlock-deferred check that fails after approval (a fill origin
    /// mismatch found at run) fails only that item, and the rest still run.
    #[tokio::test]
    async fn a_locked_fill_origin_mismatch_after_unlock_fails_only_that_item() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "uri": encrypt_str("https://other.example/login", &unlock.user_key)
                    .expect("the uri"),
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::FolderList,
                            VaultAction::Fill {
                                item_id: "item-1".to_owned(),
                                field: "password".to_owned(),
                                target: None,
                            },
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame {
                            if draft.id == first.id {
                                assert_batch_rows_key_free(
                                    &draft,
                                    "a re-emitted spent batch card",
                                );
                            } else {
                                panic!("a second batch card parked under a new id: {}", draft.id);
                            }
                        }
                    }
                }
            }
        })
        .await
        .expect("the one-step batch completes")
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        assert!(
            outcome.results[0].result.is_ok(),
            "the folder list still runs: {:?}",
            outcome.results[0].result
        );
        let failed = outcome.results[1].result.as_ref().expect_err("the fill fails");
        assert!(
            failed.contains(
                "the tab is on https://bank.example but the item's URI is https://other.example; \
                 nothing was typed"
            ),
            "{failed}"
        );
        assert!(
            outcome.results[1].summary.contains("the item's URI is https://other.example"),
            "{}",
            outcome.results[1].summary
        );
        assert!(workspace.fills.lock().is_empty(), "nothing was typed");
    }

    /// **A batch's actions run one at a time, in the listed order.** While
    /// action 1's run-phase request is paused at the server, no connection for
    /// action 2 arrives; releasing it lets action 2 run.
    #[tokio::test]
    async fn a_batch_runs_its_actions_sequentially() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use tokio::io::AsyncWriteExt;

        async fn reply(socket: &mut tokio::net::TcpStream, body: &str) {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(body.as_bytes()).await;
        }

        let user_key = make_symmetric_key();
        let cipher_with = |id: &str, name: &str| {
            serde_json::json!({
                "id": id,
                "type": 1,
                "name": encrypt_str(name, &user_key).expect("the name"),
                "login": {},
            })
            .to_string()
        };
        let first = cipher_with("item-1", "bank-1");
        let second = cipher_with("item-2", "bank-2");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            // Prepare: each action's pre-gate item read.
            for (path, body) in
                [("/api/ciphers/item-1", first.clone()), ("/api/ciphers/item-2", second.clone())]
            {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let request = read_test_request(&mut socket).await;
                assert_eq!(request.split_whitespace().nth(1), Some(path));
                reply(&mut socket, &body).await;
            }
            // Run phase: action 1's read arrives and is held.
            let (mut first_socket, _) = listener.accept().await.expect("accept");
            let request = read_test_request(&mut first_socket).await;
            assert_eq!(request.split_whitespace().nth(1), Some("/api/ciphers/item-1"));
            seen_tx.send(()).expect("seen");
            // A concurrent runner would connect for action 2 while action 1
            // is still in flight; the listener would accept it here.
            let concurrent =
                tokio::time::timeout(std::time::Duration::from_millis(150), listener.accept())
                    .await;
            assert!(concurrent.is_err(), "action 2 started before action 1 finished");
            release_rx.await.expect("release");
            reply(&mut first_socket, &first).await;
            for (path, body) in [
                ("/api/ciphers/item-1/delete", "{}".to_owned()),
                ("/api/ciphers/item-2", second.clone()),
                ("/api/ciphers/item-2/delete", "{}".to_owned()),
            ] {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let request = read_test_request(&mut socket).await;
                assert_eq!(request.split_whitespace().nth(1), Some(path));
                reply(&mut socket, &body).await;
            }
        });
        let (workspace, facade, caller, _dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Trash { id: "item-1".to_owned() },
                            VaultAction::Trash { id: "item-2".to_owned() },
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        approve(&workspace, &caller, draft.id);
        seen_rx.await.expect("action 1's run request reached the server");
        release_tx.send(()).expect("release action 1");
        let outcome = call.await.expect("the call finishes").expect("the batch runs");
        assert!(outcome.results.iter().all(|entry| entry.result.is_ok()), "{outcome:?}");
        server.await.expect("the server finished");
    }

    /// **The batch's attachment cap refuses before any card parks**, naming
    /// the action that crossed it. A small cap drives the real batch path.
    #[tokio::test]
    async fn a_batch_whose_prepared_attachments_exceed_the_cap_is_refused_naming_the_action() {
        use forge_primitives::AskSource;

        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("one.bin"), b"123456").expect("one");
        std::fs::write(dir.path().join("two.bin"), b"abcdef").expect("two");
        let result = facade
            .batch_with_cap(
                &caller,
                vec![
                    VaultAction::AttachmentPut {
                        item_id: "item-1".to_owned(),
                        path: "one.bin".to_owned(),
                        name: None,
                        replace_attachment_id: None,
                    },
                    VaultAction::AttachmentPut {
                        item_id: "item-1".to_owned(),
                        path: "two.bin".to_owned(),
                        name: None,
                        replace_attachment_id: None,
                    },
                ],
                10,
            )
            .await;
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("the cap refuses the batch"),
        };
        assert!(message.contains("action 2 (vault__attachment_put)"), "{message}");
        assert!(message.contains("10 byte cap"), "{message}");
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing parked");
        assert!(rx.try_recv().is_err(), "no card announced");
        let audit = audit_text(&dir);
        assert!(!audit.lines().any(|line| line.contains("\"tool\"")), "{audit}");
    }

    /// A facade-level prepare refusal names the second action's index and
    /// tool, parks nothing and audits nothing.
    #[tokio::test]
    async fn a_batch_prepare_refusal_names_the_second_action_and_parks_nothing() {
        use forge_primitives::AskSource;

        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let result = facade
            .batch(
                &caller,
                vec![
                    VaultAction::FolderList,
                    VaultAction::Update {
                        id: "item-1".to_owned(),
                        patch: PatchInput::default(),
                        files: WriteFiles::default(),
                    },
                ],
            )
            .await;
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("the empty patch refuses the batch"),
        };
        assert!(message.contains("action 2 (vault__update)"), "{message}");
        assert!(message.contains("the patch changes no fields"), "{message}");
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing parked");
        assert!(rx.try_recv().is_err(), "no card announced");
        let audit = audit_text(&dir);
        assert!(!audit.lines().any(|line| line.contains("\"tool\"")), "{audit}");
    }

    /// A locked batch card draws what can be known without keys: the reveal
    /// destination, the masked diff, and the attachment's local name, size and
    /// replaced id.
    #[tokio::test]
    async fn a_locked_batch_card_draws_what_it_can_without_keys() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("notes.txt"), b"hello").expect("the file");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            },
                            VaultAction::Update {
                                id: "item-1".to_owned(),
                                patch: PatchInput {
                                    password: Some("hunter2".to_owned()),
                                    ..Default::default()
                                },
                                files: WriteFiles::default(),
                            },
                            VaultAction::AttachmentPut {
                                item_id: "item-1".to_owned(),
                                path: "notes.txt".to_owned(),
                                name: None,
                                replace_attachment_id: Some("att-old".to_owned()),
                            },
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(draft.needs_unlock);
        let get = &draft.actions[0];
        assert_eq!(get.tool, VaultTool::Get);
        assert_eq!(get.item_id.as_deref(), Some("item-1"));
        assert_eq!(get.field.as_deref(), Some("password"));
        let destination = get.destination.as_deref().expect("the get names its destination");
        assert!(destination.contains("/forge-vault-"), "{destination}");
        let update = &draft.actions[1];
        assert_eq!(update.masked_diff.as_deref(), Some("password changed"));
        let put = &draft.actions[2];
        let attachment = put.attachment.as_ref().expect("the put names its file");
        assert_eq!(attachment.name, "notes.txt");
        assert_eq!(attachment.size, 5);
        assert_eq!(attachment.replaces.as_deref(), Some("att-old"));
        assert!(!format!("{draft:?}").contains("hunter2"), "no secret on the card");
        decline(&workspace, &caller, draft.id);
        assert!(matches!(call.await.expect("finishes"), Err(VaultToolError::Rejected)));
    }

    /// A batch write with file-only secret routes resolves the file before
    /// the card parks; the draft carries the masked diff and never the value.
    #[tokio::test]
    async fn a_batch_write_with_a_file_only_secret_prepares_it_before_the_card() {
        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        std::fs::write(dir.path().join("pw.txt"), b"hunter2").expect("the secret file");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Create(CreateInput {
                            name: "bank".to_owned(),
                            password_file: Some("pw.txt".to_owned()),
                            ..Default::default()
                        })],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        let diff = draft.actions[0].masked_diff.as_deref().expect("the create masks its diff");
        assert!(diff.contains("password"), "the file's value was resolved into the input: {diff}");
        let json = serde_json::to_string(&draft).expect("serialise");
        assert!(!json.contains("hunter2"), "the value never rides the draft");
        decline(&workspace, &caller, draft.id);
        assert!(matches!(call.await.expect("finishes"), Err(VaultToolError::Rejected)));
    }

    /// A batch attachment replace names the replaced attachment from the item
    /// when unlocked, and keeps its id when locked (the single card's rule).
    #[tokio::test]
    async fn a_batch_attachment_replace_names_the_item_when_unlocked_and_the_id_when_locked() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        {
            let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
            std::fs::write(dir.path().join("upload.txt"), b"content").expect("file");
            let asked = caller.clone();
            let call = {
                let facade = Arc::clone(&facade);
                tokio::spawn(async move {
                    facade
                        .batch(
                            &asked,
                            vec![VaultAction::AttachmentPut {
                                item_id: "item-1".to_owned(),
                                path: "upload.txt".to_owned(),
                                name: None,
                                replace_attachment_id: Some("att-1".to_owned()),
                            }],
                        )
                        .await
                })
            };
            let draft = parked_batch(&mut rx).await;
            let attachment = draft.actions[0].attachment.as_ref().expect("the file is named");
            assert_eq!(attachment.replaces.as_deref(), Some("att-1"), "locked names the id");
            assert_eq!(attachment.size, 7);
            decline(&workspace, &caller, draft.id);
            assert!(matches!(call.await.expect("finishes"), Err(VaultToolError::Rejected)));
        }

        let user_key = make_symmetric_key();
        let name = encrypt_str("bank", &user_key).expect("the name");
        let file = encrypt_str("old.txt", &user_key).expect("the file name");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": name,
            "login": {},
            "attachments": [{ "id": "att-1", "fileName": file, "size": 4 }],
        })
        .to_string();
        let address = serve_vault(vec![
            ("/api/ciphers/item-1", cipher.clone()),
            ("/api/ciphers/item-1", cipher),
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, _session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        std::fs::write(dir.path().join("upload.txt"), b"content").expect("file");
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::AttachmentPut {
                            item_id: "item-1".to_owned(),
                            path: "upload.txt".to_owned(),
                            name: None,
                            replace_attachment_id: Some("att-1".to_owned()),
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        let attachment = draft.actions[0].attachment.as_ref().expect("the file is named");
        assert_eq!(attachment.replaces.as_deref(), Some("old.txt"), "unlocked names the file");
        assert_eq!(draft.actions[0].item_name.as_deref(), Some("bank"));
        decline(&workspace, &caller, draft.id);
        assert!(matches!(call.await.expect("finishes"), Err(VaultToolError::Rejected)));
    }

    /// A batch `attachment_get` resolves its destination before the card
    /// parks, refuses one outside the working directory naming the action,
    /// and a locked card names the destination and no attachment yet.
    #[tokio::test]
    async fn a_batch_attachment_get_prepares_its_destination_and_refuses_an_outside_one() {
        use forge_primitives::AskSource;

        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let result = facade
            .batch(
                &caller,
                vec![VaultAction::AttachmentGet {
                    item_id: "item-1".to_owned(),
                    attachment_id: "att-1".to_owned(),
                    destination: "../outside.txt".to_owned(),
                }],
            )
            .await;
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("a destination outside the working directory is refused"),
        };
        assert!(message.contains("action 1 (vault__attachment_get)"), "{message}");
        assert!(message.contains("outside this session's working directory"), "{message}");
        assert!(workspace.asks.asks(&caller).is_empty());
        assert!(rx.try_recv().is_err());

        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::AttachmentGet {
                            item_id: "item-1".to_owned(),
                            attachment_id: "att-1".to_owned(),
                            destination: "file.bin".to_owned(),
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        let get = &draft.actions[0];
        let cwd = std::fs::canonicalize(dir.path()).expect("cwd");
        let expected = cwd.join("file.bin").display().to_string();
        assert!(
            get.summary.contains(&expected),
            "the locked card names the resolved destination {expected}: {}",
            get.summary,
        );
        assert!(get.attachment.is_none(), "locked: the attachment is not named yet");
        decline(&workspace, &caller, draft.id);
        assert!(matches!(call.await.expect("finishes"), Err(VaultToolError::Rejected)));
    }

    /// A `[vault]` reload during the unlock runs nothing, returns the
    /// configuration-changed error and parks no card.
    #[tokio::test]
    async fn a_batch_reload_during_unlock_runs_nothing() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("the reload refuses the batch"),
        };
        assert!(message.contains("configuration changed"), "{message}");
        assert!(workspace.asks.asks(&caller).is_empty(), "no card is parked");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(frame, VaultUpdate::BatchAskPending { .. }),
                "no further card is parked: {frame:?}",
            );
        }
        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 1, "one line per action: {audit}");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the vault configuration changed");
    }

    /// **A seat torn down during the unlock registers no card for the dead
    /// seat**: the unlock's network work is paused while the sweep runs, and
    /// the batch ends abandoned with an audit line.
    #[tokio::test]
    async fn a_batch_whose_seat_is_torn_down_during_unlock_registers_no_card() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        assert!(workspace.asks.asks(&caller).is_empty(), "no card is registered for the dead seat");
        let audit = audit_text(&dir);
        assert!(
            audit.contains("failed: the session went away before the operation ran"),
            "{audit}"
        );
    }

    /// The argument refusal precedes the session lookup: a bad reveal field
    /// or the card expiry names itself even with no vault configured, as it
    /// did before the prepare/run split.
    #[tokio::test]
    async fn a_revealed_field_is_refused_before_the_session_lookup() {
        let (workspace, _rx) = test_host(Path::new("/tmp"));
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");
        let error = facade
            .get(&caller, "item-1", &["bogus".to_owned()])
            .await
            .expect_err("a bad field is refused");
        let message = error.to_string();
        assert!(message.contains("unknown reveal"), "{message}");
        assert!(!message.contains("not configured"), "{message}");
        let error = facade
            .fill(&caller, "item-1", "card.expiry", None)
            .await
            .expect_err("the expiry is refused");
        let message = error.to_string();
        assert!(message.contains("two values"), "{message}");
    }

    /// The server's attachment ceiling is 525 MiB, mirrored so forge refuses
    /// before a read or write crosses it.
    #[test]
    fn the_attachment_cap_is_525_mib() {
        assert_eq!(MAX_ATTACHMENT_BYTES, 525 * 1024 * 1024);
    }

    /// Compile-time pin: the attachment put's bytes are held in a
    /// `zeroize::Zeroizing<Vec<u8>>`, so a dropped or failed action wipes them.
    #[test]
    fn attachment_put_data_is_zeroizing() {
        fn data_of(state: &PreparedState) -> Option<&zeroize::Zeroizing<Vec<u8>>> {
            match state {
                PreparedState::AttachmentPut { data, .. } => Some(data),
                _ => None,
            }
        }
        let state = PreparedState::AttachmentPut {
            item_id: "item-1".to_owned(),
            data: zeroize::Zeroizing::new(vec![1, 2, 3]),
            file_name: "f.bin".to_owned(),
            replace_attachment_id: None,
            replaced_name: None,
        };
        assert_eq!(data_of(&state).map(|data| data.as_slice()), Some(&[1u8, 2, 3][..]));
    }

    /// Wiping a create input clears every secret field and every custom value.
    #[test]
    fn wipe_create_secrets_clears_every_secret_field() {
        let mut input = CreateInput {
            password: Some("password-secret".to_owned()),
            notes: Some("notes-secret".to_owned()),
            totp: Some("totp-secret".to_owned()),
            number: Some("number-secret".to_owned()),
            code: Some("code-secret".to_owned()),
            custom_fields: Some(vec![
                CustomFieldInput {
                    name: "one".to_owned(),
                    value: "first-secret".to_owned(),
                    kind: None,
                },
                CustomFieldInput {
                    name: "two".to_owned(),
                    value: "second-secret".to_owned(),
                    kind: Some("hidden".to_owned()),
                },
            ]),
            ..Default::default()
        };
        wipe_create_secrets(&mut input);
        for field in [&input.password, &input.notes, &input.totp, &input.number, &input.code] {
            assert_eq!(field.as_deref(), Some(""), "the secret is cleared");
        }
        let fields = input.custom_fields.as_ref().expect("the custom fields stay");
        assert!(
            fields.iter().all(|field| field.value.is_empty()),
            "every custom value is cleared: {fields:?}"
        );
    }

    /// Wiping an update input clears every secret field and every custom
    /// value.
    #[test]
    fn wipe_patch_secrets_clears_every_secret_field() {
        let mut patch = PatchInput {
            password: Some("password-secret".to_owned()),
            notes: Some("notes-secret".to_owned()),
            totp: Some("totp-secret".to_owned()),
            number: Some("number-secret".to_owned()),
            code: Some("code-secret".to_owned()),
            custom_fields: Some(vec![
                CustomFieldInput {
                    name: "one".to_owned(),
                    value: "first-secret".to_owned(),
                    kind: None,
                },
                CustomFieldInput {
                    name: "two".to_owned(),
                    value: "second-secret".to_owned(),
                    kind: Some("text".to_owned()),
                },
            ]),
            ..Default::default()
        };
        wipe_patch_secrets(&mut patch);
        for field in [&patch.password, &patch.notes, &patch.totp, &patch.number, &patch.code] {
            assert_eq!(field.as_deref(), Some(""), "the secret is cleared");
        }
        let fields = patch.custom_fields.as_ref().expect("the custom fields stay");
        assert!(
            fields.iter().all(|field| field.value.is_empty()),
            "every custom value is cleared: {fields:?}"
        );
    }

    /// Wiping an answer clears the master password, the 2FA code and the
    /// released authenticator material.
    #[test]
    fn wipe_answer_clears_every_secret_field() {
        let mut answer = VaultAskAnswer {
            decision: VaultAskDecision::Approve,
            master_password: Some("master-password".to_owned()),
            two_factor: Some("123456".to_owned()),
            released: Some(VaultReleased {
                refresh_token: "refresh-token".to_owned(),
                user_key: "user-key".to_owned(),
            }),
        };
        wipe_answer(&mut answer);
        assert!(answer.master_password.is_none(), "the master password is taken and wiped");
        assert!(answer.two_factor.is_none(), "the 2FA code is taken and wiped");
        assert!(answer.released.is_none(), "the released material is taken and wiped");
    }

    /// A batch `get` slot whose reveal generation is stale is re-prepared
    /// under its group with the draft destination following it, and a
    /// prepared action dropped without running abandons the refreshed slot.
    #[tokio::test]
    async fn refresh_batch_slots_reprepares_a_stale_generation_and_drop_abandons_it() {
        let (_workspace, facade, caller, _dir, _rx) = locked_worker_workspace();
        let session = facade.session().expect("the session");
        let group = uuid::Uuid::new_v4();
        let mut item = facade
            .prepare_action(
                &session,
                &caller,
                VaultAction::Get { id: "item-1".to_owned(), fields: vec!["password".to_owned()] },
                RevealSlot::Batch(group),
                None,
            )
            .await
            .expect("a locked get prepares");
        let first = item.draft.destination.clone().expect("the first destination");
        // A lock clears the reveal root, so the slot was made under a spent
        // generation.
        session.lock();
        ProdVaultFacade::refresh_batch_slots(&session, std::slice::from_mut(&mut item))
            .expect("the refresh re-prepares the stale slot");
        let second = item.draft.destination.clone().expect("the refreshed destination");
        assert_ne!(first, second, "the stale slot is replaced");
        assert!(!std::path::Path::new(&first).exists(), "the stale slot is gone");
        let refreshed = match &item.state {
            PreparedState::Get { prepared: Some(guard), .. } => guard.prepared().clone(),
            _ => panic!("the get keeps its slot"),
        };
        assert_eq!(refreshed.path.display().to_string(), second);
        assert!(session.reveal().is_live(&refreshed), "the refreshed slot is live");

        drop(item);
        assert!(!session.reveal().is_live(&refreshed), "dropping abandons the slot");
        assert!(!refreshed.path.exists(), "the abandoned slot's directory is gone");
    }

    /// **A locked batch's `get` with `fields` gets a fresh live reveal slot
    /// before its run, and a confirmation card names the new destination.**
    /// The reveal root was cleared while the batch waited, so the refresh
    /// prepares a fresh slot the approved card never drew: a confirmation
    /// card parks under a fresh id naming the refreshed destination, and its
    /// approval runs the write into that destination.
    #[tokio::test]
    async fn a_locked_batch_get_reveal_slot_is_refreshed_before_the_operation_card() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        let stale = first.actions[0].destination.clone().expect("the locked get names a slot");
        // The reveal root is cleared while the locked batch waits for its
        // unlock.
        session.lock();

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        // The refresh changed the destination the approved card named, so a
        // confirmation card parks under a fresh id naming the new slot path.
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, first.id, "the confirmation card parks under a fresh id");
        assert!(!confirm.needs_unlock, "the session is open");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        assert_eq!(confirm.actions[0].item_name.as_deref(), Some("bank"));
        assert_eq!(confirm.actions[0].summary, "read password for 'bank'");
        let confirmed =
            confirm.actions[0].destination.clone().expect("the confirmation names a destination");
        assert_ne!(confirmed, stale, "the confirmation card names the refreshed destination");
        approve(&workspace, &caller, confirm.id);
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, confirm.id],
            "the batch completes",
        )
        .await
        .expect("the batch runs");
        let result = outcome.results[0].result.as_ref().expect("the get reveals");
        let path = result["values"][0]["path"].as_str().expect("a reveal path");
        assert_eq!(std::fs::read(path).expect("the reveal file"), b"hunter2");
        let fresh_path = PathBuf::from(path).parent().expect("the slot dir").to_path_buf();
        assert_eq!(
            fresh_path.display().to_string(),
            confirmed,
            "the run writes into the destination the confirmation card named",
        );
        let root = session.reveal().prepare().expect("the reveal root");
        assert!(
            fresh_path.starts_with(&root.path),
            "{} under {}",
            fresh_path.display(),
            root.path.display(),
        );
        let live = Prepared { path: fresh_path, generation: root.generation };
        assert!(session.reveal().is_live(&live), "the refreshed slot is live");
        assert!(!std::path::Path::new(&stale).exists(), "the stale slot is gone");
        let audit = audit_text(&dir);
        let parsed: Vec<serde_json::Value> =
            audit.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let unlocks: Vec<&serde_json::Value> =
            parsed.iter().filter(|line| line["event"] == "unlock").collect();
        assert_eq!(unlocks.len(), 1, "one unlock lifecycle line: {audit}");
        assert_eq!(unlocks[0]["outcome"], "ok");
        let ops: Vec<&serde_json::Value> =
            parsed.iter().filter(|line| line["tool"] == "vault__get").collect();
        assert_eq!(ops.len(), 1, "one per-action line, written once: {audit}");
        assert_eq!(ops[0]["decision"], "approve");
        assert_eq!(ops[0]["result"], "ok");
        assert_eq!(ops[0]["item_name"], "bank");
    }

    /// **A refused batch prepare abandons the `get` slot it had prepared.**
    /// The first action's reveal directory leaves the root when the second
    /// action refuses the batch.
    #[tokio::test]
    async fn a_batch_prepare_refusal_abandons_the_get_slot() {
        use forge_primitives::AskSource;

        let (workspace, facade, caller, _dir, _rx) = locked_worker_workspace();
        let session = facade.session().expect("the session");
        let result = facade
            .batch(
                &caller,
                vec![
                    VaultAction::Get {
                        id: "item-1".to_owned(),
                        fields: vec!["password".to_owned()],
                    },
                    VaultAction::Update {
                        id: "item-1".to_owned(),
                        patch: PatchInput::default(),
                        files: WriteFiles::default(),
                    },
                ],
            )
            .await;
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("the empty patch refuses the batch"),
        };
        assert!(message.contains("action 2 (vault__update)"), "{message}");
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing parked");
        let root = session.reveal().prepare().expect("the reveal root");
        let entries: Vec<_> = std::fs::read_dir(&root.path)
            .expect("the reveal root lists")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert!(entries.is_empty(), "no slot directory survives the refusal: {entries:?}");
    }

    /// **A declined batch abandons its `get` slot.** The parked batch's
    /// reveal directory leaves the root and no `a-*` entry remains.
    #[tokio::test]
    async fn a_declined_batch_abandons_its_get_slot() {
        let (workspace, facade, caller, _dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        let destination = draft.actions[0].destination.clone().expect("the slot");
        assert!(std::path::Path::new(&destination).exists(), "the slot was prepared for the card");
        decline(&workspace, &caller, draft.id);
        assert!(matches!(call.await.expect("finishes"), Err(VaultToolError::Rejected)));
        assert!(!std::path::Path::new(&destination).exists(), "the declined batch's slot is gone");
        let session = facade.session().expect("the session");
        let root = session.reveal().prepare().expect("the reveal root");
        let entries: Vec<_> = std::fs::read_dir(&root.path)
            .expect("the reveal root lists")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert!(entries.is_empty(), "no `a-*` slot survives the decline: {entries:?}");
    }

    /// **The production batch entry refuses an over-cap attachment at
    /// prepare, before reading a byte.** A sparse file a byte over 525 MiB is
    /// refused naming action 1 and the cap, parking nothing and auditing
    /// nothing.
    #[tokio::test]
    async fn an_attachment_put_over_the_cap_is_refused_at_prepare_before_any_read() {
        use forge_primitives::AskSource;

        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        let sparse = dir.path().join("huge.bin");
        let file = std::fs::File::create(&sparse).expect("the sparse file");
        file.set_len(MAX_ATTACHMENT_BYTES + 1).expect("the sparse length");
        drop(file);
        let result = facade
            .batch(
                &caller,
                vec![VaultAction::AttachmentPut {
                    item_id: "item-1".to_owned(),
                    path: "huge.bin".to_owned(),
                    name: None,
                    replace_attachment_id: None,
                }],
            )
            .await;
        let message = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("the cap refuses the batch"),
        };
        assert!(message.contains("action 1 (vault__attachment_put)"), "{message}");
        assert!(
            message.contains(&format!("{MAX_ATTACHMENT_BYTES} byte cap")),
            "the refusal names the 525 MiB cap: {message}"
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing parked");
        assert!(rx.try_recv().is_err(), "no card announced");
        let audit = audit_text(&dir);
        assert!(!audit.lines().any(|line| line.contains("\"tool\"")), "{audit}");
    }

    /// **Declining or sending back a rebased batch card runs nothing**: a
    /// batch card parked locked is restamped unlocked by another call's
    /// unlock, and declining or sending it back audits `not run` per action.
    #[tokio::test]
    async fn a_batch_rebased_card_decline_and_send_back_run_nothing() {
        use forge_primitives::AskSource;

        for send_back_decision in [false, true] {
            let capture = LogCapture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);

            let unlock = unlockable();
            let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
            let address = serve_steps(vec![
                step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
                step("/identity/connect/token", Reply::Json(unlock.token.clone())),
                step("/api/sync", Reply::Json(unlock.sync.clone())),
                step("/api/sync", Reply::Json(unlock.sync.clone())),
            ])
            .await;
            let dir = tempfile::tempdir().expect("tempdir");
            let (workspace, facade, caller, _session, mut rx) =
                locked_unlockable_workspace(address, dir.path());
            let batch_facade = Arc::clone(&facade);
            let batch_caller = caller.clone();
            let call = tokio::spawn(async move {
                batch_facade
                    .batch(
                        &batch_caller,
                        vec![
                            VaultAction::FolderList,
                            VaultAction::FolderCreate { name: "f".to_owned() },
                        ],
                    )
                    .await
            });
            let first = parked_batch(&mut rx).await;
            assert!(first.needs_unlock, "the batch card parks locked");

            let search_facade = Arc::clone(&facade);
            let search_caller = caller.clone();
            let search =
                tokio::spawn(
                    async move { search_facade.search(&search_caller, "bank", None).await },
                );
            let search_draft = parked_draft(&mut rx).await;
            assert!(search_draft.needs_unlock);
            workspace.asks.resolve(
                search_draft.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: Some("open sesame".to_owned()),
                    two_factor: None,
                    released: None,
                },
            );

            // The sibling's unlock restamps the batch card unlocked, same id.
            let restamped = loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                    .await
                    .expect("the unlock restamps the batch card")
                    .expect("the seat stream stays open");
                if let VaultUpdate::BatchAskPending { draft, .. } = frame
                    && draft.id == first.id
                    && !draft.needs_unlock
                {
                    break draft;
                }
            };
            assert_eq!(restamped.actions, first.actions);
            let search_result =
                search.await.expect("the search finishes").expect("the search runs");
            assert_eq!(search_result["items"], serde_json::json!([]));

            if send_back_decision {
                send_back(&workspace, &caller, first.id, "not now");
                let error = call.await.expect("the call finishes").expect_err("sent back");
                assert!(
                    matches!(&error, VaultToolError::SentBack { note } if note == "not now"),
                    "the send-back note returns: {error:?}"
                );
            } else {
                decline(&workspace, &caller, first.id);
                let error = call.await.expect("the call finishes").expect_err("declined");
                assert!(matches!(error, VaultToolError::Rejected), "{error:?}");
            }
            let decision = if send_back_decision { "send_back" } else { "decline" };
            let audit = audit_text(&dir);
            let lines: Vec<serde_json::Value> = audit
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .filter(|line: &serde_json::Value| line.get("tool").is_some())
                .collect();
            let decided: Vec<&serde_json::Value> =
                lines.iter().filter(|line| line["decision"] == decision).collect();
            assert_eq!(decided.len(), 2, "one line per action: {audit}");
            let tools: Vec<&str> =
                decided.iter().filter_map(|line| line["tool"].as_str()).collect();
            assert_eq!(tools, ["vault__folder_list", "vault__folder_create"]);
            for line in &decided {
                assert_eq!(line["result"], "not run");
            }
            assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
            let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
            let ending_label = if send_back_decision { "sent_back" } else { "declined" };
            let ending = format!("ending=\"{ending_label}\"");
            let first_id = first.id.to_string();
            let batch_lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("vault_ask_resolved") && line.contains(&first_id))
                .collect();
            assert_eq!(batch_lines.len(), 1, "the batch card ends exactly once: {log}");
            assert!(
                batch_lines[0].contains(&ending),
                "the batch card logs its {ending_label} ending: {}",
                batch_lines[0],
            );
            let search_id = search_draft.id.to_string();
            let search_lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("vault_ask_resolved") && line.contains(&search_id))
                .collect();
            assert_eq!(search_lines.len(), 1, "the sibling's unlock card ends once: {log}");
            assert!(
                search_lines[0].contains("ending=\"approved\""),
                "the sibling's answer ending: {}",
                search_lines[0],
            );
        }
    }

    /// **Declining or sending back the batch card, or its failure-retry card,
    /// runs nothing**: the call refuses with the decision's error, every
    /// action's decision line says `not run`, and a refused unlock is
    /// audited.
    #[tokio::test]
    async fn a_batch_failure_retry_card_decline_and_send_back_run_nothing() {
        use forge_primitives::AskSource;

        // The locked batch card itself: declining or sending it back runs
        // nothing and audits `not run` per action.
        for send_back_decision in [false, true] {
            let capture = LogCapture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);

            let address: std::net::SocketAddr = "127.0.0.1:1".parse().expect("addr");
            let dir = tempfile::tempdir().expect("tempdir");
            let (workspace, facade, caller, _session, mut rx) =
                locked_unlockable_workspace(address, dir.path());
            let asked = caller.clone();
            let call = {
                let facade = Arc::clone(&facade);
                tokio::spawn(async move {
                    facade
                        .batch(
                            &asked,
                            vec![
                                VaultAction::FolderList,
                                VaultAction::FolderCreate { name: "f".to_owned() },
                            ],
                        )
                        .await
                })
            };
            let first = parked_batch(&mut rx).await;
            assert!(first.needs_unlock);
            if send_back_decision {
                send_back(&workspace, &caller, first.id, "stop");
                let error = call.await.expect("the call finishes").expect_err("sent back");
                assert!(
                    matches!(&error, VaultToolError::SentBack { note } if note == "stop"),
                    "{error:?}"
                );
            } else {
                decline(&workspace, &caller, first.id);
                let error = call.await.expect("the call finishes").expect_err("declined");
                assert!(matches!(error, VaultToolError::Rejected), "{error:?}");
            }
            let decision = if send_back_decision { "send_back" } else { "decline" };
            let audit = audit_text(&dir);
            let lines: Vec<serde_json::Value> = audit
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .filter(|line: &serde_json::Value| line.get("tool").is_some())
                .collect();
            assert_eq!(lines.len(), 2, "one line per action: {audit}");
            let tools: Vec<&str> = lines.iter().filter_map(|line| line["tool"].as_str()).collect();
            assert_eq!(tools, ["vault__folder_list", "vault__folder_create"]);
            for line in &lines {
                assert_eq!(line["decision"], decision);
                assert_eq!(line["result"], "not run");
            }
            assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
            let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
            let ending_label = if send_back_decision { "sent_back" } else { "declined" };
            let ending = format!("ending=\"{ending_label}\"");
            let first_id = first.id.to_string();
            let resolved: Vec<&str> =
                log.lines().filter(|line| line.contains("vault_ask_resolved")).collect();
            assert_eq!(resolved.len(), 1, "one ending for the declined batch card: {log}");
            assert!(resolved[0].contains(&first_id), "the batch card's id: {}", resolved[0]);
            assert!(
                resolved[0].contains(&ending),
                "the batch card logs its {ending_label} ending: {}",
                resolved[0],
            );
        }

        // The failure-retry card: declining or sending it back runs nothing
        // and audits the refused unlock and `not run` per action.
        for send_back_decision in [false, true] {
            let capture = LogCapture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);

            let unlock = unlockable();
            let refused = r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
            let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
            let address = serve_steps(vec![
                step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
                step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            ])
            .await;
            let dir = tempfile::tempdir().expect("tempdir");
            let (workspace, facade, caller, _session, mut rx) =
                locked_unlockable_workspace(address, dir.path());
            let asked = caller.clone();
            let call = {
                let facade = Arc::clone(&facade);
                tokio::spawn(async move {
                    facade
                        .batch(
                            &asked,
                            vec![
                                VaultAction::FolderList,
                                VaultAction::Search { query: "bank".to_owned(), limit: None },
                            ],
                        )
                        .await
                })
            };
            let first = parked_batch(&mut rx).await;
            assert!(first.needs_unlock);
            workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: Some("the wrong password".to_owned()),
                    two_factor: None,
                    released: None,
                },
            );
            let failure = loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                    .await
                    .expect("the failure card re-parks")
                    .expect("the seat stream stays open");
                if let VaultUpdate::BatchAskPending { draft, .. } = frame
                    && draft.id != first.id
                {
                    break draft;
                }
            };
            assert_eq!(failure.summary, "the master password was refused; type it again to retry",);
            assert!(!call.is_finished(), "the retry card is still waiting");
            if send_back_decision {
                send_back(&workspace, &caller, failure.id, "stop");
                let error = call.await.expect("the call finishes").expect_err("sent back");
                assert!(
                    matches!(&error, VaultToolError::SentBack { note } if note == "stop"),
                    "{error:?}"
                );
            } else {
                decline(&workspace, &caller, failure.id);
                let error = call.await.expect("the call finishes").expect_err("declined");
                assert!(matches!(error, VaultToolError::Rejected), "{error:?}");
            }
            let decision = if send_back_decision { "send_back" } else { "decline" };
            let audit = audit_text(&dir);
            let lines: Vec<serde_json::Value> = audit
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .filter(|line: &serde_json::Value| line.get("tool").is_some())
                .collect();
            let decided: Vec<&serde_json::Value> =
                lines.iter().filter(|line| line["decision"] == decision).collect();
            assert_eq!(decided.len(), 2, "one decision line per action: {audit}");
            let tools: Vec<&str> =
                decided.iter().filter_map(|line| line["tool"].as_str()).collect();
            assert_eq!(tools, ["vault__folder_list", "vault__search"]);
            for line in &decided {
                assert_eq!(line["result"], "not run");
            }
            assert!(
                lines.iter().any(|line| line["decision"] == "approve"
                    && line["result"] == "failed: login_refused"),
                "the refused unlock is audited: {audit}"
            );
            assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
            let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
            assert_eq!(
                log.lines().filter(|line| line.contains("vault_ask_resolved")).count(),
                2,
                "one ending per answered batch card: {log}",
            );
            let first_id = first.id.to_string();
            let first_lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("vault_ask_resolved") && line.contains(&first_id))
                .collect();
            assert_eq!(first_lines.len(), 1, "the spent card ends exactly once: {log}");
            assert!(
                first_lines[0].contains("ending=\"approved\""),
                "the spent card's ending is its answer's: {}",
                first_lines[0],
            );
            let failure_id = failure.id.to_string();
            let ending_label = if send_back_decision { "sent_back" } else { "declined" };
            let ending = format!("ending=\"{ending_label}\"");
            let failure_lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("vault_ask_resolved") && line.contains(&failure_id))
                .collect();
            assert_eq!(failure_lines.len(), 1, "the retry card ends exactly once: {log}");
            assert!(
                failure_lines[0].contains(&ending),
                "the retry card logs its {ending_label} ending: {}",
                failure_lines[0],
            );
        }
    }

    /// A guard for a written batch slot that is disarmed leaves the slot live;
    /// an armed guard's drop abandons its slot.
    #[tokio::test]
    async fn a_disarmed_slot_guard_keeps_a_written_slot_and_an_armed_one_abandons() {
        let (_workspace, facade, _caller, _dir, _rx) = locked_worker_workspace();
        let session = facade.session().expect("the session");
        let group = uuid::Uuid::new_v4();
        let slot = session.reveal().prepare_slot(group).expect("a batch slot");
        let mut guard = SlotGuard::new(Arc::clone(&session), slot.clone(), true);
        let written = session
            .reveal()
            .write_at(guard.prepared(), &[("password".to_owned(), b"hunter2".to_vec())])
            .expect("the write lands");
        assert_eq!(std::fs::read(&written[0]).expect("the reveal file"), b"hunter2");
        guard.disarm();
        drop(guard);
        assert!(session.reveal().is_live(&slot), "a disarmed guard keeps the written slot");
        assert!(slot.path.exists(), "the written directory stays on disk");

        let unwritten = session.reveal().prepare_slot(group).expect("another slot");
        let guard = SlotGuard::new(Arc::clone(&session), unwritten.clone(), true);
        drop(guard);
        assert!(!session.reveal().is_live(&unwritten), "an armed guard abandons its slot");
        assert!(!unwritten.path.exists(), "the abandoned directory is gone");
    }

    /// The facade accepts exactly fifty actions and refuses fifty-one before
    /// the session is touched. Fifty FolderList actions prepare with no
    /// network on a locked session, park one batch card carrying all fifty,
    /// and a decline ends the call.
    #[tokio::test]
    async fn a_facade_batch_of_fifty_actions_parks_and_fifty_one_is_refused() {
        use forge_primitives::AskSource;

        let (workspace, facade, caller, _dir, mut rx) = locked_worker_workspace();
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, (0..50).map(|_| VaultAction::FolderList).collect()).await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert_eq!(draft.actions.len(), 50, "the card carries every action");
        assert!(draft.needs_unlock);
        decline(&workspace, &caller, draft.id);
        assert!(matches!(call.await.expect("the call finishes"), Err(VaultToolError::Rejected)));
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        while rx.try_recv().is_ok() {}

        let refused = facade
            .batch(&caller, (0..51).map(|_| VaultAction::FolderList).collect())
            .await
            .expect_err("fifty-one actions is over the limit");
        let message = refused.to_string();
        assert!(
            message.contains("a vault batch takes at most 50 actions; this one has 51"),
            "{message}"
        );
        assert!(rx.try_recv().is_err(), "the refused batch announces nothing");
    }

    /// **A batch unlock failure a retype cannot fix draws no further card.**
    /// A 500 at the token step spends the batch card and returns the raw Vault
    /// error, leaving nothing parked and auditing the batch failure.
    #[tokio::test]
    async fn a_batch_unlock_failure_a_retype_cannot_fix_draws_no_card() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 500, body: "{}".to_owned() }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let error = call.await.expect("the call finishes").expect_err("the unlock failed");
        let copy = error.to_string();
        assert!(copy.contains("API error 500"), "{copy}");
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the card is spent");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "a failure a retype cannot fix draws no card",
        );
        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 1, "one audit line per action: {audit}");
        assert_eq!(lines[0]["tool"], "vault__folder_list");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: api");
    }

    /// **The batch retry card's own unfixable failure returns at once.** A
    /// password refusal re-parks the failure card; a 500 on that retry is not
    /// another password question, so the card is spent and no further card is
    /// parked.
    #[tokio::test]
    async fn a_batch_unlock_failure_a_retype_cannot_fix_on_the_retry_returns_its_error() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 500, body: "{}".to_owned() }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry",);
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let error = call.await.expect("the call finishes").expect_err("the retry failed");
        let copy = error.to_string();
        assert!(copy.contains("API error 500"), "{copy}");
        assert!(!copy.starts_with("the operation did not run"), "{copy}");
        assert!(!workspace.asks.is_waiting(failure.id, &caller), "the retry card is spent");
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 0)],
            "the retry's own unfixable failure draws no further card",
        );
    }

    /// **Unlock material typed on the card opens the session in place.** The
    /// card was drawn unlocked, the session locked while it waited, and the
    /// answer carries the master password: it unlocks and the approved call
    /// runs with no further card and no door-lost audit.
    #[tokio::test]
    async fn an_operation_card_with_material_unlocks_and_runs_without_another_card() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The folder_list run: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");

        // The session locks while the card waits.
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != first.id
                        {
                            panic!("another card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the call completes")
        .expect("the list runs");
        assert_eq!(result["folders"], serde_json::json!([]));
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let audit = audit_text(&dir);
        assert!(!audit.contains("door was lost"), "the typed material unlocked: {audit}");
        assert!(audit.contains("\"result\":\"ok\""), "{audit}");
    }

    /// **A relocked card answered with refused material re-parks the retry
    /// card under a fresh id, and its retry runs the approved call.** The
    /// card parked unlocked, locked while it waited, and its wrong password
    /// was refused: the spent card settles, the retry card names the refusal
    /// and carries the as-parked draft, and the right password runs the call
    /// with no further approval card.
    #[tokio::test]
    async fn a_relocked_card_with_refused_material_reparks_the_retry_card_and_runs_after_it() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            // The card parked unlocked, so no unlock ran before the wrong
            // password: the refusal is the first request.
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The folder_list run: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");

        // The session locks while the card waits, and the card's material is
        // refused.
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        assert!(failure.needs_unlock, "the retry card asks for the master password");
        // The retry card re-parks the as-parked draft's fields, never a
        // refilled draft's.
        assert_eq!(failure.item_id, first.item_id);
        assert_eq!(failure.item_name, first.item_name);
        assert_eq!(failure.field, first.field);
        assert_eq!(failure.destination, first.destination);
        assert_eq!(failure.attachment, first.attachment);
        assert!(!call.is_finished(), "the blocked call stays parked behind the retry");
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the spent id is gone");
        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 1, "one line for the refused unlock: {audit}");
        assert_eq!(lines[0]["tool"], "vault__folder_list");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert!(
            lines.iter().all(|line| line["result"] != "ok"),
            "nothing ran while the retry card waited: {audit}"
        );

        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        // The retry's unlock runs the approved call directly: no further card
        // parks.
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::AskPending { draft, .. }) = frame
                            && draft.id != first.id
                            && draft.id != failure.id
                        {
                            panic!("another card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the call completes")
        .expect("the list runs");
        assert_eq!(result["folders"], serde_json::json!([]));
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let audit = audit_text(&dir);
        assert!(audit.contains("\"result\":\"ok\""), "{audit}");
    }

    /// The batch card's typed unlock material opens the session in place: the
    /// card parks unlocked, the session locks while it waits, and the answer
    /// unlocks and runs the approved batch with no further card and no
    /// door-lost audit.
    #[tokio::test]
    async fn a_batch_operation_card_with_material_unlocks_and_runs_without_another_card() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The folder_list run: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        // The session locks while the card waits.
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame
                            && draft.id != first.id
                        {
                            panic!("another batch card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the batch completes")
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 1);
        assert_eq!(
            outcome.results[0].result.as_ref().expect("folders listed")["folders"],
            serde_json::json!([])
        );
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let audit = audit_text(&dir);
        assert!(!audit.contains("door was lost"), "{audit}");
        assert!(audit.contains("\"result\":\"ok\""), "{audit}");
    }

    /// **A relocked batch card answered with refused material re-parks the
    /// retry card under a fresh id, and its retry runs the approved batch.**
    /// The card parked unlocked, locked while it waited, and its wrong
    /// password was refused: the spent card settles, the retry card names the
    /// refusal with the as-parked rows, and the right password runs the batch
    /// with no further approval card.
    #[tokio::test]
    async fn a_relocked_batch_card_with_refused_material_reparks_the_retry_card_and_runs_after_it()
    {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            // The card parked unlocked, so no unlock ran before the wrong
            // password: the refusal is the first request.
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // Two folder_list runs: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        // The session locks while the card waits, and the card's material is
        // refused.
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        assert!(failure.needs_unlock, "the retry card asks for the master password");
        assert_eq!(failure.actions, first.actions, "the retry card re-parks the as-parked rows");
        assert!(!call.is_finished(), "the blocked batch stays parked behind the retry");
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the spent id is gone");
        let audit = audit_text(&dir);
        let lines: Vec<serde_json::Value> = audit
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .filter(|line: &serde_json::Value| line.get("tool").is_some())
            .collect();
        assert_eq!(lines.len(), 2, "one failed-unlock line per action: {audit}");
        for line in &lines {
            assert_eq!(line["tool"], "vault__folder_list");
            assert_eq!(line["decision"], "approve");
            assert_eq!(line["result"], "failed: login_refused");
        }

        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame
                            && draft.id != first.id
                            && draft.id != failure.id
                        {
                            panic!("another batch card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the batch completes")
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        for result in &outcome.results {
            assert_eq!(
                result.result.as_ref().expect("folders listed")["folders"],
                serde_json::json!([])
            );
        }
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let audit = audit_text(&dir);
        assert!(audit.contains("\"result\":\"ok\""), "{audit}");
    }

    /// **A seat the host reports gone begins no call.** A single call and a
    /// batch both return Abandoned before preparing, parking, emitting or
    /// auditing anything.
    #[tokio::test]
    async fn a_dead_seat_parks_nothing_and_abandons_single_and_batch_calls() {
        use forge_primitives::AskSource;

        let (workspace, facade, caller, dir, mut rx) = locked_worker_workspace();
        workspace.set_seat_live(false);

        let single = facade.folder_list(&caller).await.expect_err("the seat is gone");
        assert!(matches!(single, VaultToolError::Abandoned), "{single:?}");
        let batch = facade
            .batch(&caller, vec![VaultAction::FolderList])
            .await
            .expect_err("the seat is gone");
        assert!(matches!(batch, VaultToolError::Abandoned), "{batch:?}");

        assert!(workspace.asks.asks(&caller).is_empty(), "no card is parked");
        assert!(rx.try_recv().is_err(), "no update is emitted");
        let audit = audit_text(&dir);
        assert!(!audit.lines().any(|line| line.contains("\"tool\"")), "{audit}");
    }

    /// **A batch `get` slot cleared while the batch card waited is refreshed
    /// before the run even when the session did not lock, and a confirmation
    /// card names the new destination.** The reveal root can be lost without
    /// a relock; the gate refreshes every stale batch slot on the way to
    /// `batch_approved` and parks a confirmation card because the refreshed
    /// destination is not the one the approved card named.
    #[tokio::test]
    async fn a_batch_get_slot_cleared_under_an_unlocked_operation_card_is_refreshed() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let (workspace, facade, caller, _dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(!draft.needs_unlock);
        let stale = draft.actions[0].destination.clone().expect("the get names a slot");
        // The reveal root is cleared while the card waits, with the session
        // staying unlocked.
        session.reveal().clear();
        assert!(!std::path::Path::new(&stale).exists(), "the slot is gone");
        approve(&workspace, &caller, draft.id);
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, draft.id, "the confirmation card parks under a fresh id");
        assert!(!confirm.needs_unlock, "the session is still open");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        assert_eq!(confirm.actions[0].item_name.as_deref(), Some("bank"));
        assert_eq!(confirm.actions[0].summary, "read password for 'bank'");
        let confirmed =
            confirm.actions[0].destination.clone().expect("the confirmation names a destination");
        assert_ne!(confirmed, stale, "the confirmation card names the refreshed destination");
        approve(&workspace, &caller, confirm.id);
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[draft.id, confirm.id],
            "the batch completes",
        )
        .await
        .expect("the batch runs");
        let result = outcome.results[0].result.as_ref().expect("the get reveals");
        let path = result["values"][0]["path"].as_str().expect("a reveal path");
        assert_ne!(path, stale, "the stale slot was replaced");
        assert_eq!(
            std::path::Path::new(path).parent().expect("the slot dir").display().to_string(),
            confirmed,
            "the run writes into the destination the confirmation card named",
        );
        assert_eq!(std::fs::read(path).expect("the reveal file"), b"hunter2");
    }

    /// **Declining the confirmation card for a refreshed destination runs
    /// nothing and writes nothing.** The reveal root was cleared while the
    /// batch card waited; the refreshed destination parks a confirmation
    /// card, and declining it returns Rejected, leaves the stale slot gone
    /// and the fresh slot unwritten, and audits `not run`.
    #[tokio::test]
    async fn a_batch_confirmation_card_decline_runs_nothing_and_leaves_the_stale_slot_unwritten() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![("/api/ciphers/item-1", cipher)]).await;
        let (workspace, facade, caller, dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(!draft.needs_unlock, "the batch card parks on an unlocked session");
        let stale = draft.actions[0].destination.clone().expect("the get names a slot");
        session.reveal().clear();
        assert!(!std::path::Path::new(&stale).exists(), "the slot is gone");
        approve(&workspace, &caller, draft.id);
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, draft.id, "the confirmation card parks under a fresh id");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        let fresh = confirm.actions[0].destination.clone().expect("the confirmation names a slot");
        assert_ne!(fresh, stale, "the confirmation card names the refreshed destination");
        assert!(std::path::Path::new(&fresh).exists(), "the fresh slot was prepared");
        decline(&workspace, &caller, confirm.id);
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Rejected)), "{result:?}");
        assert!(!std::path::Path::new(&stale).exists(), "the stale slot stays gone");
        assert!(!std::path::Path::new(&fresh).exists(), "the fresh slot is abandoned unwritten");
        let root = session.reveal().prepare().expect("the reveal root");
        let entries: Vec<_> = std::fs::read_dir(&root.path)
            .expect("the reveal root lists")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert!(entries.is_empty(), "no slot directory survives the decline: {entries:?}");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the decline: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line for the declined action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "decline");
        assert_eq!(lines[0]["result"], "not run");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
        let draft_id = draft.id.to_string();
        let draft_lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("vault_ask_resolved") && line.contains(&draft_id))
            .collect();
        assert_eq!(draft_lines.len(), 1, "one ending for the original batch card: {log}");
        assert!(
            draft_lines[0].contains("ending=\"approved\""),
            "the batch card's ending is its answer's: {}",
            draft_lines[0],
        );
        let confirm_id = confirm.id.to_string();
        let confirm_lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("vault_ask_resolved") && line.contains(&confirm_id))
            .collect();
        assert_eq!(confirm_lines.len(), 1, "one ending for the confirmation card: {log}");
        assert!(
            confirm_lines[0].contains("ending=\"declined\""),
            "the confirmation card logs its declined ending: {}",
            confirm_lines[0],
        );
    }

    /// **A batch card with typed unlock material refreshes its stale reveal
    /// slot before running, and a confirmation card names the new
    /// destination.** The card parked unlocked, the lock while it waited
    /// cleared the root, and the material opens the session and the cleared
    /// slot is re-prepared on the way to the run.
    #[tokio::test]
    async fn a_batch_operation_card_with_material_refreshes_the_get_slot() {
        use crate::vault::crypto::{Unlocked, encrypt_str, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            // The unlocked-at-park prepare read.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The run's own read.
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        let stale = first.actions[0].destination.clone().expect("the get names a slot");
        assert!(std::path::Path::new(&stale).exists(), "the card's slot is live");
        // The session locks while the card waits, clearing the root.
        session.lock();
        assert!(!std::path::Path::new(&stale).exists(), "the slot is gone");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, first.id, "the confirmation card parks under a fresh id");
        assert!(!confirm.needs_unlock, "the material opened the session");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        assert_eq!(confirm.actions[0].item_name.as_deref(), Some("bank"));
        assert_eq!(confirm.actions[0].summary, "read password for 'bank'");
        let confirmed =
            confirm.actions[0].destination.clone().expect("the confirmation names a destination");
        assert_ne!(confirmed, stale, "the confirmation card names the refreshed destination");
        approve(&workspace, &caller, confirm.id);
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, confirm.id],
            "the batch completes",
        )
        .await
        .expect("the batch runs");
        let result = outcome.results[0].result.as_ref().expect("the get reveals");
        let path = result["values"][0]["path"].as_str().expect("a reveal path");
        let fresh = std::path::Path::new(path).parent().expect("a slot directory");
        assert_eq!(
            fresh.display().to_string(),
            confirmed,
            "the run writes into the destination the confirmation card named",
        );
        assert_ne!(fresh, std::path::Path::new(&stale), "the stale slot was replaced");
        assert!(!std::path::Path::new(&stale).exists(), "the stale slot stays gone");
        assert_eq!(std::fs::read(path).expect("the reveal file"), b"hunter2");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
        for (id, what) in [(first.id, "the original batch card"), (confirm.id, "the confirmation")]
        {
            let id = id.to_string();
            let lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("vault_ask_resolved") && line.contains(&id))
                .collect();
            assert_eq!(lines.len(), 1, "one approved ending for {what}: {log}");
            assert!(
                lines[0].contains("ending=\"approved\""),
                "{what} logs its approved ending: {}",
                lines[0],
            );
        }
    }

    /// **The card's typed material opens the session in place, but the seat
    /// was swept while that unlock ran**: the call is abandoned, audited as
    /// failed (the session went away before the operation ran), and runs
    /// nothing.
    #[tokio::test]
    async fn an_operation_card_with_material_abandons_when_the_seat_goes_during_unlock() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");
        // The session locks while the card waits; the answer's material
        // unlocks in place.
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one audit line for the abandoned call: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__folder_list");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the session went away before the operation ran");
    }

    /// **A `[vault]` reload during the card's in-place unlock runs nothing
    /// and audits the configuration change**, even though the unlock's
    /// network work landed on the old session.
    #[tokio::test]
    async fn an_operation_card_with_material_does_not_run_after_a_reload_during_unlock() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "no card is parked");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one audit line for the reload: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__folder_list");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the vault configuration changed");
    }

    /// **The batch card's typed material opens the session in place, but the
    /// seat was swept while that unlock ran**: the call is abandoned,
    /// auditing a failed line per action (the session went away before the
    /// operation ran) and running nothing.
    #[tokio::test]
    async fn a_batch_operation_card_with_material_abandons_when_the_seat_goes_during_unlock() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one line per action: {}", audit_text(&dir));
        for line in &lines {
            assert_eq!(line["tool"], "vault__folder_list");
            assert_eq!(line["decision"], "approve");
            assert_eq!(line["result"], "failed: the session went away before the operation ran");
        }
    }

    /// **A `[vault]` reload during the batch card's in-place unlock runs
    /// nothing and audits the configuration change per action.**
    #[tokio::test]
    async fn a_batch_operation_card_with_material_does_not_run_after_a_reload_during_unlock() {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "no card is parked");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one line per action: {}", audit_text(&dir));
        for line in &lines {
            assert_eq!(line["tool"], "vault__folder_list");
            assert_eq!(line["decision"], "approve");
            assert_eq!(line["result"], "failed: the vault configuration changed");
        }
    }

    /// **The batch card parks unlocked, locks while it waits, and a
    /// no-material approval re-parks the lock retry card, while a `[vault]`
    /// reload during that retry's unlock runs nothing**: the approval gate
    /// returns the configuration-changed error and records one line per
    /// action for it, after the two door-lost lines the no-material approval
    /// wrote.
    #[tokio::test]
    async fn a_batch_relocked_without_material_does_not_run_after_a_reload_during_the_retry_unlock()
    {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        // The session locks while the card waits, and its approval carries no
        // unlock material.
        session.lock();
        approve(&workspace, &caller, first.id);
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry unlock card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock, "the retry card asks for the master password");
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "no card is parked");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 4, "two lines per action: {}", audit_text(&dir));
        let lost = lines
            .iter()
            .filter(|line| {
                line["result"]
                    == "failed: the session locked after the operation was approved; the door was lost"
            })
            .count();
        let changed = lines
            .iter()
            .filter(|line| line["result"] == "failed: the vault configuration changed")
            .count();
        assert_eq!(lost, 2, "one door-lost line per action: {}", audit_text(&dir));
        assert_eq!(changed, 2, "one reload line per action: {}", audit_text(&dir));
        assert!(
            lines
                .iter()
                .all(|line| line["tool"] == "vault__folder_list" && line["decision"] == "approve"),
            "{}",
            audit_text(&dir),
        );
    }

    /// **The card was shown and approved, and the seat is swept while the
    /// card's refused material is being checked**: the refusal is audited,
    /// then a failed line says the session went away before the operation ran
    /// - not before the card was shown.
    #[tokio::test]
    async fn an_operation_card_with_material_abandons_when_the_seat_goes_before_the_failure_card_parks()
     {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refused attempt reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then lost run: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(lines[1]["tool"], "vault__folder_list");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "failed: the session went away before the operation ran");
    }

    /// **The batch card was shown and approved, and the seat is swept while
    /// the card's refused material is being checked**: the refusal is audited
    /// per action, then a failed line per action says the session went away
    /// before the operation ran.
    #[tokio::test]
    async fn a_batch_operation_card_with_material_abandons_when_the_seat_goes_before_the_failure_card_parks()
     {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refused attempt reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 4, "two refusals then two lost runs: {}", audit_text(&dir));
        for line in &lines[..2] {
            assert_eq!(line["result"], "failed: login_refused");
        }
        for line in &lines[2..] {
            assert_eq!(line["tool"], "vault__folder_list");
            assert_eq!(line["decision"], "approve");
            assert_eq!(line["result"], "failed: the session went away before the operation ran");
        }
    }

    /// **A single card's refused material re-parks the retry card, and the
    /// seat is swept while the retry unlock runs**: the call abandons,
    /// recording the refusal and then a failed line that says the session
    /// went away before the operation ran.
    #[tokio::test]
    async fn a_refused_operation_card_material_abandons_when_the_seat_goes_during_the_retry_unlock()
    {
        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the card asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        assert!(failure.needs_unlock, "the retry card asks for the master password");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then lost run: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(lines[1]["tool"], "vault__folder_list");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "failed: the session went away before the operation ran");
    }

    /// **A single card's refused material re-parks the retry card, and the
    /// configuration reloads while the retry unlock runs**: nothing runs, and
    /// the refusal and the reload are audited.
    #[tokio::test]
    async fn a_refused_operation_card_material_does_not_run_after_a_reload_during_the_retry_unlock()
    {
        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the card asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then reload: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(lines[1]["tool"], "vault__folder_list");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
    }

    /// **The card parks unlocked, locks while it waits, and a no-material
    /// approval re-parks the lock retry card; the seat is swept while the
    /// retry unlock runs**: the call abandons, recording the lost door and
    /// then a failed line saying the session went away before the operation
    /// ran.
    #[tokio::test]
    async fn a_relocked_operation_card_without_material_abandons_when_the_seat_goes_during_the_retry_unlock()
     {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            },
        );
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock, "the retry card asks for the master password");
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "lost door then lost run: {}", audit_text(&dir));
        assert_eq!(
            lines[0]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert_eq!(lines[1]["tool"], "vault__folder_list");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "failed: the session went away before the operation ran");
    }

    /// **The card parks unlocked, locks while it waits, and a no-material
    /// approval re-parks the lock retry card; the configuration reloads
    /// during the retry unlock**: nothing runs, and the lost door and the
    /// reload are audited.
    #[tokio::test]
    async fn a_relocked_operation_card_without_material_does_not_run_after_a_reload_during_the_retry_unlock()
     {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(!first.needs_unlock, "the card parks on an unlocked session");
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            },
        );
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "lost door then reload: {}", audit_text(&dir));
        assert_eq!(
            lines[0]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert_eq!(lines[1]["tool"], "vault__folder_list");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
    }

    /// **A batch card's refused material re-parks the retry card, and the
    /// seat is swept while the retry unlock runs**: the call abandons,
    /// recording the refusal per action and then a failed line per action
    /// saying the session went away before the operation ran.
    #[tokio::test]
    async fn a_refused_batch_operation_card_material_abandons_when_the_seat_goes_during_the_retry_unlock()
     {
        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the card asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 4, "two refusals then two lost runs: {}", audit_text(&dir));
        for line in &lines[..2] {
            assert_eq!(line["result"], "failed: login_refused");
        }
        for line in &lines[2..] {
            assert_eq!(line["tool"], "vault__folder_list");
            assert_eq!(line["decision"], "approve");
            assert_eq!(line["result"], "failed: the session went away before the operation ran");
        }
    }

    /// **A batch card's refused material re-parks the retry card, and the
    /// configuration reloads while the retry unlock runs**: nothing runs, and
    /// the refusal and the reload are audited per action.
    #[tokio::test]
    async fn a_refused_batch_operation_card_material_does_not_run_after_a_reload_during_the_retry_unlock()
     {
        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the card asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 4, "two refusals then two reloads: {}", audit_text(&dir));
        for line in &lines[..2] {
            assert_eq!(line["result"], "failed: login_refused");
        }
        for line in &lines[2..] {
            assert_eq!(line["tool"], "vault__folder_list");
            assert_eq!(line["decision"], "approve");
            assert_eq!(line["result"], "failed: the vault configuration changed");
        }
    }

    /// **The batch card parks unlocked, locks while it waits, and a
    /// no-material approval re-parks the lock retry card; the seat is swept
    /// while the retry unlock runs**: the call abandons, recording the lost
    /// door per action and then a failed line per action saying the session
    /// went away before the operation ran.
    #[tokio::test]
    async fn a_batch_relocked_without_material_abandons_when_the_seat_goes_during_the_retry_unlock()
    {
        use crate::vault::crypto::{Unlocked, sha256_hex};
        use crate::vault::session::test_install_unlocked;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.batch(&asked, vec![VaultAction::FolderList, VaultAction::FolderList]).await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        session.lock();
        approve(&workspace, &caller, first.id);
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry unlock card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock, "the retry card asks for the master password");
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 4, "two lost doors then two lost runs: {}", audit_text(&dir));
        let lost = lines
            .iter()
            .filter(|line| {
                line["result"]
                    == "failed: the session locked after the operation was approved; the door was lost"
            })
            .count();
        let ran = lines
            .iter()
            .filter(|line| {
                line["result"] == "failed: the session went away before the operation ran"
            })
            .count();
        assert_eq!(lost, 2, "one door-lost line per action: {}", audit_text(&dir));
        assert_eq!(ran, 2, "one lost-run line per action: {}", audit_text(&dir));
        assert!(
            lines
                .iter()
                .all(|line| line["tool"] == "vault__folder_list" && line["decision"] == "approve"),
            "{}",
            audit_text(&dir),
        );
    }

    /// **A locked batch card names only ids; the decrypted names reach the
    /// result rows and audit lines after the unlock, never the card.**
    #[tokio::test]
    async fn a_locked_batch_card_names_no_item_before_unlock_and_reports_names_after() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        });
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let sync_with_cipher = serde_json::json!({
            "profile": { "key": wrapped, "id": "user-1" },
            "folders": [],
            "ciphers": [cipher],
        })
        .to_string();
        let cipher = cipher.to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The refill after the unlock: the get, then the update.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            // The run: the get's read, then the update's sync and PUT.
            step("/api/ciphers/item-1", Reply::Json(cipher)),
            step("/api/sync", Reply::Json(sync_with_cipher)),
            step("/api/ciphers/item-1", Reply::Json("{}".to_owned())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get { id: "item-1".to_owned(), fields: Vec::new() },
                            VaultAction::Update {
                                id: "item-1".to_owned(),
                                patch: PatchInput {
                                    password: Some("new-pass".to_owned()),
                                    ..Default::default()
                                },
                                files: WriteFiles::default(),
                            },
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        assert_eq!(first.actions[0].summary, "read metadata for item item-1");
        assert!(first.actions[0].item_name.is_none(), "a locked row cannot name the item");
        assert_eq!(first.actions[1].summary, "change password on 'item-1'");
        assert!(first.actions[1].item_name.is_none(), "a locked row cannot name the item");
        assert!(first.actions[1].masked_diff.is_some(), "the masked diff needs no keys");

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame {
                            if draft.id == first.id {
                                assert_batch_rows_key_free(
                                    &draft,
                                    "a re-emitted spent batch card",
                                );
                            } else {
                                panic!("a second batch card parked under a new id: {}", draft.id);
                            }
                        }
                    }
                }
            }
        })
        .await
        .expect("the one-step batch completes")
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        assert_eq!(outcome.results[0].summary, "read metadata for 'bank'");
        assert_eq!(outcome.results[0].result.as_ref().expect("metadata")["name"], "bank");
        assert_eq!(outcome.results[1].summary, "change password on 'bank'");
        assert_eq!(outcome.results[1].result.as_ref().expect("update")["name"], "bank");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one audit line per action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["item_name"], "bank");
        assert_eq!(lines[0]["result"], "ok");
        assert_eq!(lines[1]["tool"], "vault__update");
        assert_eq!(lines[1]["item_name"], "bank");
        assert_eq!(lines[1]["result"], "ok");
    }

    /// **A late answer to a spent batch card cannot settle the retry card.**
    /// The refused card's id is spent as its answer lands; a late answer for
    /// it is refused, the retry card stays waiting, and the retry runs the
    /// batch once.
    #[tokio::test]
    async fn a_late_answer_to_a_spent_batch_card_cannot_settle_the_retry_card() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The folder_list run: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        assert!(failure.needs_unlock);
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the spent id is gone");

        // A late answer for the spent first card is refused and leaves the
        // retry card waiting.
        assert!(
            !workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: Some("open sesame".to_owned()),
                    two_factor: None,
                    released: None,
                },
            ),
            "the spent batch card id takes no answer",
        );
        assert!(
            workspace.asks.is_waiting(failure.id, &caller),
            "the late answer cannot settle the retry card",
        );
        assert_eq!(
            workspace.asks.held(&caller),
            vec![(forge_primitives::PendingInteractionKind::Vault, 1)],
            "only the retry card is parked",
        );

        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                tokio::select! {
                    finished = &mut call => {
                        break finished.expect("the call finishes");
                    }
                    frame = rx.recv() => {
                        if let Some(VaultUpdate::BatchAskPending { draft, .. }) = frame
                            && draft.id != first.id
                            && draft.id != failure.id
                        {
                            panic!("another batch card parked: {}", draft.id);
                        }
                    }
                }
            }
        })
        .await
        .expect("the batch completes")
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 1);
        assert_eq!(
            outcome.results[0].result.as_ref().expect("folders listed")["folders"],
            serde_json::json!([])
        );
        assert!(
            !workspace.asks.resolve(
                failure.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the retry card's spent id takes no second answer",
        );
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one refusal then one run: {}", audit_text(&dir));
        assert_eq!(
            lines.iter().filter(|line| line["result"] == "ok").count(),
            1,
            "the batch ran exactly once: {}",
            audit_text(&dir),
        );
    }

    /// **A locked card names only the id; the name reaches the audit line
    /// only after the unlock, and no frame re-draws the settled card with it.**
    #[tokio::test]
    async fn a_locked_card_names_no_item_before_unlock_and_audits_the_name_after() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        });
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let sync_with_cipher = serde_json::json!({
            "profile": { "key": wrapped, "id": "user-1" },
            "folders": [],
            "ciphers": [cipher],
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };

        // A locked get: the card names the id only; the audit line names the
        // item once the unlock made the name readable.
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.to_string())),
            step("/api/ciphers/item-1", Reply::Json(cipher.to_string())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        assert!(first.item_name.is_none(), "a locked card cannot name the item");
        assert!(first.summary.contains("item-1"), "{}", first.summary);
        assert!(
            !first.summary.contains("bank"),
            "the locked summary leaks no name: {}",
            first.summary
        );

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let result = call.await.expect("the call finishes").expect("the get runs");
        assert_eq!(result["name"], "bank");
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame {
                assert!(
                    draft.item_name.is_none(),
                    "no frame re-draws the card with the name: {}",
                    draft.summary,
                );
                assert_eq!(draft.id, first.id, "no second card parks");
            }
        }
        let lines = tool_audit_lines(&dir);
        let line =
            lines.iter().find(|line| line["tool"] == "vault__get").expect("a get audit line");
        assert_eq!(line["item_name"], "bank");
        assert_eq!(line["result"], "ok");
        assert_eq!(line["decision"], "approve");

        // A locked update draws the same key-free card and audits the name
        // once the unlock decrypts it.
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.to_string())),
            step("/api/sync", Reply::Json(sync_with_cipher)),
            step("/api/ciphers/item-1", Reply::Json("{}".to_owned())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                let patch =
                    PatchInput { password: Some("new-pass".to_owned()), ..Default::default() };
                facade.update(&asked, "item-1", &patch, &WriteFiles::default()).await
            })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        assert!(first.item_name.is_none(), "a locked card cannot name the item");
        assert!(first.summary.contains("item-1"), "{}", first.summary);
        assert!(
            !first.summary.contains("bank"),
            "the locked summary leaks no name: {}",
            first.summary
        );
        assert!(first.masked_diff.is_some(), "the masked diff needs no keys");

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let result = call.await.expect("the call finishes").expect("the update runs");
        assert_eq!(result["name"], "bank");
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame {
                assert!(
                    draft.item_name.is_none(),
                    "no frame re-draws the card with the name: {}",
                    draft.summary,
                );
                assert_eq!(draft.id, first.id, "no second card parks");
            }
        }
        let lines = tool_audit_lines(&dir);
        let line = lines
            .iter()
            .find(|line| line["tool"] == "vault__update")
            .expect("an update audit line");
        assert_eq!(line["item_name"], "bank");
        assert_eq!(line["result"], "ok");
    }

    /// **A duplicate answer on the spent lock card runs nothing twice.** The
    /// first answer spends the id; a late answer for it is refused, and the
    /// fill ran once.
    #[tokio::test]
    async fn a_duplicate_answer_to_a_spent_lock_card_runs_nothing_twice() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "uri": encrypt_str("https://bank.example/login", &unlock.user_key).expect("the uri"),
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade.fill(&asked, "item-1", "password", Some("#password")).await
            })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        assert!(
            workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: Some("open sesame".to_owned()),
                    two_factor: None,
                    released: None,
                },
            ),
            "the first answer lands",
        );
        assert!(
            !workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the spent id takes no second answer",
        );
        let result = call.await.expect("the call finishes").expect("the fill runs");
        assert_eq!(result["filled"], true);
        assert_eq!(workspace.fills.lock().len(), 1, "the fill ran exactly once");
        let lines = tool_audit_lines(&dir);
        assert_eq!(
            lines.iter().filter(|line| line["result"] == "ok").count(),
            1,
            "one operation line for the one run: {}",
            audit_text(&dir),
        );
    }

    /// **Decline and send-back on a locked card run nothing and audit `not
    /// run`.** The session stays locked and no second card parks.
    #[tokio::test]
    async fn a_locked_card_decline_and_send_back_run_nothing_and_audit_not_run() {
        use forge_primitives::AskSource;

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let address: std::net::SocketAddr = "127.0.0.1:1".parse().expect("addr");
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());

        let declined_facade = Arc::clone(&facade);
        let declined_caller = caller.clone();
        let declined = tokio::spawn(async move {
            declined_facade.get(&declined_caller, "item-1", &["password".to_owned()]).await
        });
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        decline(&workspace, &caller, first.id);
        let refused = declined.await.expect("the decline finishes");
        assert!(matches!(refused, Err(VaultToolError::Rejected)), "{refused:?}");
        assert!(session.is_locked(), "a decline does not unlock");

        let sent_facade = Arc::clone(&facade);
        let sent_caller = caller.clone();
        let sent_back_call = tokio::spawn(async move {
            sent_facade.get(&sent_caller, "item-1", &["password".to_owned()]).await
        });
        let second = parked_draft(&mut rx).await;
        assert!(second.needs_unlock);
        send_back(&workspace, &caller, second.id, "use the other item");
        let refused = sent_back_call.await.expect("the send-back finishes");
        assert!(
            matches!(&refused, Err(VaultToolError::SentBack { note }) if note == "use the other item"),
            "{refused:?}",
        );
        assert!(session.is_locked(), "a send-back does not unlock");

        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame {
                panic!("a card parked for a refused call: {}", draft.id);
            }
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one line per refused call: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "decline");
        assert_eq!(lines[0]["result"], "not run");
        assert_eq!(lines[1]["tool"], "vault__get");
        assert_eq!(lines[1]["decision"], "send_back");
        assert_eq!(lines[1]["result"], "not run");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
        let first_id = first.id.to_string();
        let declined_lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("vault_ask_resolved") && line.contains(&first_id))
            .collect();
        assert_eq!(declined_lines.len(), 1, "one ending for the declined card: {log}");
        assert!(
            declined_lines[0].contains("ending=\"declined\""),
            "the decline's ending label: {}",
            declined_lines[0],
        );
        let second_id = second.id.to_string();
        let sent_lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("vault_ask_resolved") && line.contains(&second_id))
            .collect();
        assert_eq!(sent_lines.len(), 1, "one ending for the sent-back card: {log}");
        assert!(
            sent_lines[0].contains("ending=\"sent_back\""),
            "the send-back's ending label: {}",
            sent_lines[0],
        );
    }

    /// **Decline and send-back on a single retry card run nothing.** A wrong
    /// password re-parks the retry card; declining it returns Rejected and
    /// sending it back returns SentBack with its note, each audits `not run`,
    /// leaves the session locked, and parks no card.
    #[tokio::test]
    async fn a_single_retry_card_decline_and_send_back_run_nothing() {
        use forge_primitives::AskSource;

        for send_back_decision in [false, true] {
            let capture = LogCapture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::DEBUG)
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);

            let unlock = unlockable();
            let refused = r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
            let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
            let address = serve_steps(vec![
                step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
                step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            ])
            .await;
            let dir = tempfile::tempdir().expect("tempdir");
            let (workspace, facade, caller, session, mut rx) =
                locked_unlockable_workspace(address, dir.path());
            let asked = caller.clone();
            let call = {
                let facade = Arc::clone(&facade);
                tokio::spawn(
                    async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
                )
            };
            let first = parked_draft(&mut rx).await;
            assert!(first.needs_unlock);
            workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: Some("the wrong password".to_owned()),
                    two_factor: None,
                    released: None,
                },
            );
            let failure = loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                    .await
                    .expect("the failure card re-parks")
                    .expect("the seat stream stays open");
                if let VaultUpdate::AskPending { draft, .. } = frame
                    && draft.id != first.id
                {
                    break draft;
                }
            };
            assert_eq!(failure.summary, "the master password was refused; type it again to retry");
            assert!(failure.needs_unlock, "the retry card asks for the password again");
            assert!(failure.item_name.is_none(), "the retry card is the key-free as-parked draft");
            assert!(!call.is_finished(), "the blocked call waits behind the retry");
            if send_back_decision {
                send_back(&workspace, &caller, failure.id, "stop");
                let error = call.await.expect("the call finishes").expect_err("sent back");
                assert!(
                    matches!(&error, VaultToolError::SentBack { note } if note == "stop"),
                    "{error:?}"
                );
            } else {
                decline(&workspace, &caller, failure.id);
                let error = call.await.expect("the call finishes").expect_err("declined");
                assert!(matches!(error, VaultToolError::Rejected), "{error:?}");
            }
            assert!(session.is_locked(), "the retry card refusal does not unlock");
            while let Ok(frame) = rx.try_recv() {
                assert!(
                    !matches!(
                        frame,
                        VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                    ),
                    "no further card parks: {frame:?}",
                );
            }
            assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
            let decision = if send_back_decision { "send_back" } else { "decline" };
            let lines = tool_audit_lines(&dir);
            assert_eq!(lines.len(), 2, "refusal then {decision}: {}", audit_text(&dir));
            assert_eq!(lines[0]["tool"], "vault__get");
            assert_eq!(lines[0]["decision"], "approve");
            assert_eq!(lines[0]["result"], "failed: login_refused");
            assert_eq!(lines[1]["tool"], "vault__get");
            assert_eq!(lines[1]["decision"], decision);
            assert_eq!(lines[1]["result"], "not run");
            let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
            assert_eq!(
                log.lines().filter(|line| line.contains("vault_ask_resolved")).count(),
                2,
                "one ending per answered card: {log}",
            );
            let first_id = first.id.to_string();
            let first_lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("vault_ask_resolved") && line.contains(&first_id))
                .collect();
            assert_eq!(first_lines.len(), 1, "the spent card ends exactly once: {log}");
            assert!(
                first_lines[0].contains("ending=\"approved\""),
                "the spent card's ending is its answer's: {}",
                first_lines[0],
            );
            let failure_id = failure.id.to_string();
            let ending_label = if send_back_decision { "sent_back" } else { "declined" };
            let ending = format!("ending=\"{ending_label}\"");
            let failure_lines: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("vault_ask_resolved") && line.contains(&failure_id))
                .collect();
            assert_eq!(failure_lines.len(), 1, "the retry card ends exactly once: {log}");
            assert!(
                failure_lines[0].contains(&ending),
                "the retry card logs its {ending_label} ending: {}",
                failure_lines[0],
            );
        }
    }

    /// **An approval with no unlock material on a card drawn locked returns
    /// `Locked`, audits the existing sentence and parks no retry card.**
    #[tokio::test]
    async fn a_locked_approval_without_unlock_material_audits_and_returns_locked() {
        use forge_primitives::AskSource;

        let address: std::net::SocketAddr = "127.0.0.1:1".parse().expect("addr");
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        approve(&workspace, &caller, first.id);
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Locked)), "{result:?}");
        assert!(session.is_locked(), "nothing unlocked the session");
        assert!(workspace.asks.asks(&caller).is_empty(), "no retry card parks");
        while let Ok(frame) = rx.try_recv() {
            if let VaultUpdate::AskPending { draft, .. } = frame {
                panic!("a retry card parked: {}", draft.id);
            }
        }
        let audit = audit_text(&dir);
        assert!(
            audit.contains("failed: a locked session was approved without the master password"),
            "{audit}",
        );
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "{audit}");
    }

    /// **A locked batch card approved with no unlock material returns
    /// `Locked`, audits the existing sentence once per action and parks no
    /// retry card.**
    #[tokio::test]
    async fn a_locked_batch_approval_without_unlock_material_audits_and_returns_locked() {
        use forge_primitives::AskSource;

        let address: std::net::SocketAddr = "127.0.0.1:1".parse().expect("addr");
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            },
                            VaultAction::FolderList,
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the batch card asks for the unlock");
        approve(&workspace, &caller, first.id);
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the no-material approval returns without a card",
        )
        .await;
        assert!(matches!(outcome, Err(VaultToolError::Locked)), "{outcome:?}");
        assert!(session.is_locked(), "nothing unlocked the session");
        assert!(workspace.asks.asks(&caller).is_empty(), "no retry card parks");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one line per action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[1]["tool"], "vault__folder_list");
        for line in &lines {
            assert_eq!(line["decision"], "approve");
            assert_eq!(
                line["result"],
                "failed: a locked session was approved without the master password"
            );
        }
    }

    /// **A retry card approved with no unlock material returns `Locked`,
    /// audits the existing sentence and parks no third card.**
    #[tokio::test]
    async fn a_retry_card_approval_without_unlock_material_returns_locked() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        approve(&workspace, &caller, failure.id);
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the no-material retry approval returns without another card",
        )
        .await;
        assert!(matches!(result, Err(VaultToolError::Locked)), "{result:?}");
        assert!(session.is_locked(), "nothing unlocked the session");
        assert!(workspace.asks.asks(&caller).is_empty(), "no further card parks");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then locked without material: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(
            lines[1]["result"],
            "failed: a locked session was approved without the master password"
        );
    }

    /// **The batch twin of the retry card approved with no unlock material:
    /// `Locked` with one audit line per action and no third card.**
    #[tokio::test]
    async fn a_batch_retry_card_approval_without_unlock_material_returns_locked() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        approve(&workspace, &caller, failure.id);
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the no-material retry approval returns without another card",
        )
        .await;
        assert!(matches!(outcome, Err(VaultToolError::Locked)), "{outcome:?}");
        assert!(session.is_locked(), "nothing unlocked the session");
        assert!(workspace.asks.asks(&caller).is_empty(), "no further card parks");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then locked without material: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(
            lines[1]["result"],
            "failed: a locked session was approved without the master password"
        );
    }

    /// **The unlock-phase approval writes both audit lines.** The unlock
    /// lifecycle line stays and the operation's per-action line is written
    /// once, with `ok`.
    #[tokio::test]
    async fn a_locked_approval_writes_both_the_unlock_and_the_operation_audit_lines() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        call.await.expect("the call finishes").expect("the get runs");

        let audit = audit_text(&dir);
        let parsed: Vec<serde_json::Value> =
            audit.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let unlocks: Vec<&serde_json::Value> =
            parsed.iter().filter(|line| line["event"] == "unlock").collect();
        assert_eq!(unlocks.len(), 1, "one unlock lifecycle line: {audit}");
        assert_eq!(unlocks[0]["outcome"], "ok");
        let ops: Vec<&serde_json::Value> =
            parsed.iter().filter(|line| line["tool"] == "vault__get").collect();
        assert_eq!(ops.len(), 1, "one per-operation line, written once: {audit}");
        assert_eq!(ops[0]["decision"], "approve");
        assert_eq!(ops[0]["result"], "ok");
        assert_eq!(ops[0]["item_name"], "bank");
    }

    /// **A refused unlock ends the spent card approved and the retry card
    /// with its own ending.** Wrong password settles card A as approved and
    /// parks card B under a fresh id; the retry's answer ends B approved once,
    /// and the spent id takes no answer.
    #[tokio::test]
    async fn a_refused_unlock_ends_the_spent_card_approved_and_the_retry_card_its_own_ending() {
        use forge_primitives::AskSource;

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.search(&asked, "bank", None).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        assert!(failure.needs_unlock);
        assert!(
            !workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the spent card's id takes no answer",
        );

        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let result = call.await.expect("the call finishes").expect("the search runs");
        assert_eq!(result["items"], serde_json::json!([]));
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");

        let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
        let resolved: Vec<&str> =
            log.lines().filter(|line| line.contains("vault_ask_resolved")).collect();
        assert_eq!(resolved.len(), 2, "one ending per answered card, never a duplicate: {log}");
        for line in &resolved {
            assert!(line.contains("ending=\"approved\""), "the answer's own ending: {line}");
        }
        let first_id = first.id.to_string();
        let failure_id = failure.id.to_string();
        assert_eq!(
            resolved.iter().filter(|line| line.contains(&first_id)).count(),
            1,
            "card A ends exactly once: {log}",
        );
        assert_eq!(
            resolved.iter().filter(|line| line.contains(&failure_id)).count(),
            1,
            "retry card B ends exactly once: {log}",
        );
    }

    /// **A second relock after the retry unlock fails the call as locked.**
    /// The session locks during the refill after the unlock, the retry
    /// unlock runs, and the session locks again during the second refill:
    /// the call returns `Locked` with the door-lost audit line and parks no
    /// further card.
    #[tokio::test]
    async fn a_second_relock_after_the_retry_fails_locked() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {},
        })
        .to_string();
        let (seen1, seen1_rx) = tokio::sync::oneshot::channel();
        let (release1, release1_rx) = tokio::sync::oneshot::channel();
        let (seen2, seen2_rx) = tokio::sync::oneshot::channel();
        let (release2, release2_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher.clone()),
                pause: Some((seen1, release1_rx)),
            },
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen2, release2_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.get(&asked, "item-1", &[]).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen1_rx.await.expect("the refill reached the server");
        session.lock();
        release1.send(()).expect("the server answers");
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock);

        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen2_rx.await.expect("the second refill reached the server");
        session.lock();
        release2.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Locked)), "{result:?}");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no further card is parked: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let audit = audit_text(&dir);
        let lost = audit
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|line| {
                line["result"]
                    == "failed: the session locked after the operation was approved; the door was lost"
            })
            .count();
        assert_eq!(lost, 2, "the first lock and the second relock are both audited: {audit}");
    }

    /// **A relock that overtakes the retry card's own unlock work fails the
    /// call as locked.** The retry card's password reaches the server and the
    /// session locks while that unlock is on the network: the call returns
    /// `Locked` with the door-lost audit line and parks no third card.
    #[tokio::test]
    async fn a_relock_overtaking_a_retry_unlock_fails_locked_without_another_card() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked card asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        session.lock();
        release.send(()).expect("the server answers");
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the relock during the retry unlock returns without a card",
        )
        .await;
        assert!(matches!(result, Err(VaultToolError::Locked)), "{result:?}");
        assert!(session.is_locked(), "the relock stands");
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then lost door: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(
            lines[1]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **The batch twin of the relock that overtakes the retry card's unlock:
    /// the call returns `Locked` with one door-lost line per action and parks
    /// no third card.**
    #[tokio::test]
    async fn a_batch_relock_overtaking_a_retry_unlock_fails_locked_without_another_card() {
        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the locked batch asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        session.lock();
        release.send(()).expect("the server answers");
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the relock during the retry unlock returns without a card",
        )
        .await;
        assert!(matches!(outcome, Err(VaultToolError::Locked)), "{outcome:?}");
        assert!(session.is_locked(), "the relock stands");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then lost door: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(
            lines[1]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **A reload during an unlock attempt that is refused parks no retry
    /// card.** The refusal is audited, then the reload: the call returns
    /// `SESSION_CHANGED` and nothing stays parked.
    #[tokio::test]
    async fn a_reload_during_a_refused_unlock_parks_no_retry_card() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked card asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the reload during the refused unlock returns without a card",
        )
        .await;
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "no retry card is parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then reload: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **A reload during a retry unlock that is also overtaken by a relock
    /// returns `SESSION_CHANGED`.** The reload outranks the unlock failure:
    /// nothing runs, no card parks, and the refusal then the reload are
    /// audited.
    #[tokio::test]
    async fn a_reload_and_relock_during_a_retry_unlock_return_session_changed() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_list(&asked).await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        session.lock();
        release.send(()).expect("the server answers");
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the reload and relock during the retry unlock return without a card",
        )
        .await;
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "no card stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then reload: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **The batch twin of the reload and relock during a retry unlock: the
    /// reload outranks the relock, nothing runs, and each action audits the
    /// refusal then the reload.**
    #[tokio::test]
    async fn a_batch_reload_and_relock_during_a_retry_unlock_return_session_changed() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the retry unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        session.lock();
        release.send(()).expect("the server answers");
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the reload and relock during the retry unlock return without a card",
        )
        .await;
        assert!(
            matches!(&outcome, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{outcome:?}",
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "no card stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then reload: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **The batch twin of the reload during a refused unlock: no retry card
    /// parks, and each action audits the refusal then the reload.**
    #[tokio::test]
    async fn a_batch_reload_during_a_refused_unlock_parks_no_retry_card() {
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            Step {
                path: "/identity/accounts/prelogin",
                reply: Reply::Json(unlock.prelogin.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the locked batch asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the unlock reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the reload during the refused unlock returns without a card",
        )
        .await;
        assert!(
            matches!(&outcome, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{outcome:?}",
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "no retry card is parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "refusal then reload: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **A relock after a refused then retried unlock fails the batch as
    /// locked.** The locked batch card's password is refused, the retry card
    /// opens the door, and the session locks again during the refill after
    /// the retry: the call returns `Locked` with one door-lost audit line
    /// per action and parks no further card.
    #[tokio::test]
    async fn a_batch_relock_after_a_refused_then_retried_unlock_fails_locked() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen, release_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the locked batch asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        assert!(failure.needs_unlock, "the retry card asks for the password again");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        session.lock();
        release.send(()).expect("the server answers");
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the second relock returns without a card",
        )
        .await;
        assert!(matches!(outcome, Err(VaultToolError::Locked)), "{outcome:?}");
        assert!(session.is_locked(), "the relock stands");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the refusal: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "the refusal then the door lost: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(
            lines[1]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **A relock after a refused then retried single unlock fails the call
    /// as locked.** The locked card's password is refused, the retry card
    /// opens the door, and the session locks again during the refill after
    /// the retry: the call returns `Locked` with the door-lost audit line and
    /// parks no further card.
    #[tokio::test]
    async fn a_relock_after_a_refused_then_retried_unlock_fails_locked() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let refused =
            r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                .to_owned();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Status { code: 400, body: refused }),
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen, release_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked card asks for the unlock");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("the wrong password".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let failure = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the failure card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(failure.summary, "the master password was refused; type it again to retry");
        assert!(failure.needs_unlock, "the retry card asks for the password again");
        workspace.asks.resolve(
            failure.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        session.lock();
        release.send(()).expect("the server answers");
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, failure.id],
            "the second relock returns without a card",
        )
        .await;
        assert!(matches!(result, Err(VaultToolError::Locked)), "{result:?}");
        assert!(session.is_locked(), "the relock stands");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the refusal: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "the refusal then the door lost: {}", audit_text(&dir));
        assert_eq!(lines[0]["result"], "failed: login_refused");
        assert_eq!(
            lines[1]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert!(lines.iter().all(|line| line["result"] != "ok"), "nothing ran");
    }

    /// **A retry card after a refill that decrypted a name and then relocked
    /// re-parks from the as-parked draft.** The folder delete's refill reads
    /// the folder name, the session locks before the refill returns, and the
    /// retry card the relock parks carries no refilled name or summary; its
    /// retry unlock runs the delete and the name reaches the result.
    #[tokio::test]
    async fn a_refilled_single_retry_card_reparks_the_as_parked_key_free_draft() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let folders = serde_json::json!({
            "data": [{
                "id": "folder-1",
                "name": encrypt_str("bank", &unlock.user_key).expect("the folder name"),
            }],
            "object": "list",
            "continuationToken": null,
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/folders",
                reply: Reply::Json(folders.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
            step("/api/folders/folder-1", Reply::Json("{}".to_owned())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.folder_delete(&asked, "folder-1").await })
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        assert!(first.item_name.is_none(), "a locked card cannot name the folder");
        assert_eq!(first.summary, "delete folder folder-1 (its items move to No Folder)");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        // The refill holds the keys it read before the lookup; locking now
        // lets it decrypt the name, and only then does the gate see the lock.
        session.lock();
        release.send(()).expect("the server answers");
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock);
        assert!(retry.item_name.is_none(), "the retry card carries no refilled name");
        assert!(
            !retry.summary.contains("bank"),
            "the retry card carries no refilled summary: {}",
            retry.summary,
        );
        let lost = tool_audit_lines(&dir)
            .into_iter()
            .find(|line| {
                line["result"]
                    == "failed: the session locked after the operation was approved; the door was lost"
            })
            .expect("the relock audit line");
        assert_eq!(
            lost["item_name"],
            "bank",
            "the refill decrypted the folder name before the relock: {}",
            audit_text(&dir),
        );
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, retry.id],
            "the delete completes",
        )
        .await
        .expect("the delete runs");
        assert_eq!(result["deleted"], true);
        assert_eq!(result["name"], "bank", "the retry unlock named the folder: {result}");
    }

    /// **A batch retry card after a refill that decrypted a name and then
    /// relocked re-parks the as-parked key-free rows.** The first action's
    /// refill decrypts the item name, the session locks during the second
    /// action's refill, and the retry card the relock parks shows only the
    /// key-free rows; its retry unlock runs every action.
    #[tokio::test]
    async fn a_refilled_batch_retry_card_reparks_the_as_parked_key_free_rows() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {},
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The refill: the first action decrypts the name; the second is
            // held while the session locks.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The retry's refill, then the run's reads.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get { id: "item-1".to_owned(), fields: Vec::new() },
                            VaultAction::Get { id: "item-1".to_owned(), fields: Vec::new() },
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        assert_eq!(first.actions[0].summary, "read metadata for item item-1");
        assert_eq!(first.actions[1].summary, "read metadata for item item-1");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the second refill reached the server");
        session.lock();
        release.send(()).expect("the server answers");
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame {
                if draft.id == first.id {
                    assert_batch_rows_key_free(&draft, "a re-emitted spent batch card");
                    continue;
                }
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock);
        assert!(retry.actions[0].item_name.is_none(), "the decrypted name is not on the card");
        assert!(retry.actions[1].item_name.is_none());
        assert_eq!(retry.actions[0].summary, "read metadata for item item-1");
        assert_eq!(retry.actions[1].summary, "read metadata for item item-1");
        assert!(
            !serde_json::to_string(&retry).expect("serialise").contains("bank"),
            "the retry card carries no refilled name or summary",
        );
        let lost: Vec<serde_json::Value> = tool_audit_lines(&dir)
            .into_iter()
            .filter(|line| {
                line["result"]
                    == "failed: the session locked after the operation was approved; the door was lost"
            })
            .collect();
        assert_eq!(lost.len(), 2, "one door-lost line per action: {}", audit_text(&dir));
        assert_eq!(
            lost[0]["item_name"],
            "bank",
            "the first action's refill decrypted before the relock: {}",
            audit_text(&dir),
        );
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, retry.id],
            "the batch completes",
        )
        .await
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        assert!(outcome.results.iter().all(|row| row.result.is_ok()));
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
    }

    /// **A `[vault]` reload during the refill after a successful unlock runs
    /// nothing.** The refill read is held, the session is swapped, and the
    /// post-refill liveness check returns `SESSION_CHANGED` and audits the
    /// configuration change.
    #[tokio::test]
    async fn a_reload_during_the_refill_after_unlock_runs_nothing() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen, release_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the reload: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line for the lost run: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the vault configuration changed");
    }

    /// **A seat teardown during the refill after a successful unlock abandons
    /// without parking.** The refill read is held, the seat's intents are
    /// swept, and the post-refill liveness check returns `Abandoned` with the
    /// lost-run audit and no card.
    #[tokio::test]
    async fn a_seat_teardown_during_the_refill_after_unlock_abandons_without_parking() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen, release_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the teardown: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line for the lost run: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the session went away before the operation ran");
    }

    /// **A `[vault]` reload during the refill after the relock retry runs
    /// nothing.** The first refill loses the door, the retry card opens it,
    /// and the session swaps during the retry's refill: the call returns
    /// `SESSION_CHANGED` and audits the lost door and the reload.
    #[tokio::test]
    async fn a_reload_during_the_retry_refill_after_a_relock_runs_nothing() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let (seen1, seen1_rx) = tokio::sync::oneshot::channel();
        let (release1, release1_rx) = tokio::sync::oneshot::channel();
        let (seen2, seen2_rx) = tokio::sync::oneshot::channel();
        let (release2, release2_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher.clone()),
                pause: Some((seen1, release1_rx)),
            },
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen2, release2_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(
                async move { facade.get(&asked, "item-1", &["password".to_owned()]).await },
            )
        };
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen1_rx.await.expect("the refill reached the server");
        session.lock();
        release1.send(()).expect("the server answers");
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::AskPending { draft, .. } = frame
                && draft.id != first.id
            {
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen2_rx.await.expect("the retry refill reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release2.send(()).expect("the server answers");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the reload: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "the lost door then the reload: {}", audit_text(&dir));
        assert_eq!(
            lines[0]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert_eq!(lines[1]["tool"], "vault__get");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
    }

    /// **A `[vault]` reload during the batch relock retry's refill runs
    /// nothing.** The locked batch loses its door on the first refill, the
    /// retry card opens it, and the session swaps during the retry's refill:
    /// the post-refresh liveness check returns `SESSION_CHANGED` and audits
    /// the lost door and the reload per action.
    #[tokio::test]
    async fn a_batch_reload_during_the_retry_refill_after_a_relock_runs_nothing() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let (seen1, seen1_rx) = tokio::sync::oneshot::channel();
        let (release1, release1_rx) = tokio::sync::oneshot::channel();
        let (seen2, seen2_rx) = tokio::sync::oneshot::channel();
        let (release2, release2_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher.clone()),
                pause: Some((seen1, release1_rx)),
            },
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen2, release2_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen1_rx.await.expect("the refill reached the server");
        session.lock();
        release1.send(()).expect("the server answers");
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame {
                if draft.id == first.id {
                    assert_batch_rows_key_free(&draft, "a re-emitted spent batch card");
                    continue;
                }
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock);
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen2_rx.await.expect("the retry refill reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release2.send(()).expect("the server answers");
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, retry.id],
            "the reload stops the batch",
        )
        .await;
        assert!(
            matches!(&outcome, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{outcome:?}",
        );
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the reload: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "the lost door then the reload: {}", audit_text(&dir));
        assert_eq!(
            lines[0]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
        assert_eq!(lines[1]["tool"], "vault__get");
        assert_eq!(lines[1]["decision"], "approve");
        assert_eq!(lines[1]["result"], "failed: the vault configuration changed");
    }

    /// **A locked batch relocked during its refill retries through the failure
    /// card and runs after the confirmation names the refreshed destination.**
    /// The first refill loses the door, the retry card re-parks the as-parked
    /// rows (the old destination), and the retry unlock refreshes a fresh slot
    /// under the cleared root: a confirmation card names the new destination
    /// and its approval runs the reveal write there.
    #[tokio::test]
    async fn a_locked_batch_relock_after_refill_retries_and_confirms_the_refreshed_destination() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher.clone()),
                pause: Some((seen, release_rx)),
            },
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The retry's refill, then the run's read.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        let stale = first.actions[0].destination.clone().expect("the locked get names a slot");
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        session.lock();
        release.send(()).expect("the server answers");
        let retry = loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                .await
                .expect("the retry card re-parks")
                .expect("the seat stream stays open");
            if let VaultUpdate::BatchAskPending { draft, .. } = frame {
                if draft.id == first.id {
                    assert_batch_rows_key_free(&draft, "a re-emitted spent batch card");
                    continue;
                }
                break draft;
            }
        };
        assert_eq!(
            retry.summary,
            "the vault locked while the card waited; unlock it again to retry"
        );
        assert!(retry.needs_unlock);
        assert_eq!(
            retry.actions[0].destination.as_deref(),
            Some(stale.as_str()),
            "the retry card re-parks the as-parked destination",
        );
        workspace.asks.resolve(
            retry.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        // The retry unlock refreshed a new slot path the approved cards never
        // named, so a confirmation card parks naming the refreshed row.
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, first.id);
        assert_ne!(confirm.id, retry.id);
        assert!(!confirm.needs_unlock, "the retry opened the session");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        let confirmed =
            confirm.actions[0].destination.clone().expect("the confirmation names a slot");
        assert_ne!(confirmed, stale, "the confirmation card names the fresh destination");
        assert_eq!(confirm.actions[0].item_name.as_deref(), Some("bank"));
        assert!(std::path::Path::new(&confirmed).exists(), "the fresh slot was prepared");
        approve(&workspace, &caller, confirm.id);
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, retry.id, confirm.id],
            "the batch completes",
        )
        .await
        .expect("the batch runs");
        let result = outcome.results[0].result.as_ref().expect("the get reveals");
        let path = result["values"][0]["path"].as_str().expect("a reveal path");
        assert_eq!(std::fs::read(path).expect("the reveal file"), b"hunter2");
        assert_eq!(
            std::path::Path::new(path).parent().expect("the slot dir").display().to_string(),
            confirmed,
            "the run writes into the destination the confirmation card named",
        );
        assert!(!std::path::Path::new(&stale).exists(), "the stale slot is gone");
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
    }

    /// **The unlock is the approval.** Approving a locked card with the master
    /// password unlocks the shared session and runs the call in one step: no
    /// second card parks under a fresh id.
    #[tokio::test]
    async fn a_locked_approval_unlocks_and_runs_in_one_step() {
        use crate::vault::crypto::{derive_master_key, encrypt_str};

        let pre = crate::vault::models::Prelogin {
            kdf: 0,
            kdf_iterations: 100_000,
            kdf_memory: None,
            kdf_parallelism: None,
        };
        let master_key =
            derive_master_key("open sesame", "vault@example.com", &pre).expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key.0).expect("the name"),
            "login": { "password": encrypt_str("hunter2", &user_key.0).expect("the password") },
        });
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let address = serve_vault(vec![
            ("/identity/accounts/prelogin", prelogin),
            ("/identity/connect/token", token),
            ("/api/sync", sync),
            // The refill after the unlock, and the run's own read.
            ("/api/ciphers/item-1", cipher.to_string()),
            ("/api/ciphers/item-1", cipher.to_string()),
        ])
        .await;
        let (workspace, mut rx) = test_host(Path::new("/tmp"));
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = Arc::new(test_session(&config, None, "store").expect("session"));
        *workspace.vault.write() = Some(session);
        let facade = facade_for(&workspace);
        let caller = SessionSlot::orchestrator("Default", "forge");

        let reader = Arc::clone(&facade);
        let reader_caller = caller.clone();
        let mut call = tokio::spawn(async move {
            reader.get(&reader_caller, "item-1", &["password".to_owned()]).await
        });
        let first = parked_draft(&mut rx).await;
        assert!(first.needs_unlock, "the locked session asks for the unlock");
        assert!(first.item_name.is_none(), "a locked card cannot name the item");
        assert_eq!(
            first.summary, "read password for item item-1",
            "the locked card names only the id",
        );

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let result = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the one-step call completes",
        )
        .await
        .expect("the read runs");
        let path = result["values"][0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), b"hunter2");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card frame is emitted after the approval completes: {frame:?}",
            );
        }
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the card id is spent");
        assert!(
            !workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: None,
                    two_factor: None,
                    released: None,
                },
            ),
            "the spent id takes no second answer",
        );
    }

    /// **The batch unlock is the batch approval.** Approving a locked batch
    /// card with the master password unlocks the shared session and runs the
    /// actions in one step: no second batch card parks under a fresh id.
    #[tokio::test]
    async fn a_locked_batch_unlocks_and_runs_in_one_step() {
        use crate::vault::crypto::encrypt_str;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The refill after the unlock, and the run's own read.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the locked batch asks for the unlock");
        assert_eq!(first.actions.len(), 1);
        assert!(first.actions[0].item_name.is_none(), "a locked row cannot name the item");
        assert_eq!(first.actions[0].summary, "read password for item item-1");

        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );

        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the one-step batch completes",
        )
        .await
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 1);
        let value = outcome.results[0].result.as_ref().expect("the get runs");
        let path = value["values"][0]["path"].as_str().expect("a path");
        assert_eq!(std::fs::read(path).expect("the file"), b"hunter2");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no batch card frame is emitted after the approval completes: {frame:?}",
            );
        }

        // A two-action locked batch keeps its count headline and runs both
        // actions in order under the one card.
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(r#"{"id":"folder-1"}"#.to_owned())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::FolderCreate { name: "f".to_owned() },
                            VaultAction::FolderList,
                        ],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the locked batch asks for the unlock");
        assert_eq!(first.summary, "2 vault actions, applied in order");
        assert_eq!(first.actions.len(), 2);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the one-step batch completes",
        )
        .await
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        assert_eq!(outcome.results[0].result.as_ref().expect("folder created")["id"], "folder-1");
        assert_eq!(
            outcome.results[1].result.as_ref().expect("folders listed")["folders"],
            serde_json::json!([])
        );
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no batch card frame is emitted after the approval completes: {frame:?}",
            );
        }
        assert!(!workspace.asks.is_waiting(first.id, &caller), "the card's id is spent");
    }

    /// **A `[vault]` reload during the batch refill after unlock runs
    /// nothing.** The locked batch's approve opens the session, then the
    /// refill read is held while the session swaps: the post-refill liveness
    /// check returns `SESSION_CHANGED`, parks no card and runs no action.
    #[tokio::test]
    async fn a_batch_reload_during_the_refill_after_unlock_runs_nothing() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen, release_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        release.send(()).expect("the server answers");
        let outcome =
            finish_without_new_cards(&mut call, &mut rx, &[first.id], "the reload stops the batch")
                .await;
        assert!(
            matches!(&outcome, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{outcome:?}",
        );
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the reload: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line per action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the vault configuration changed");
    }

    /// **A seat teardown during the batch refill after unlock abandons
    /// without parking.** The refill read is held, the seat's intents are
    /// swept, and the post-refill liveness check returns `Abandoned` with the
    /// lost-run audit and no card or action run.
    #[tokio::test]
    async fn a_batch_seat_teardown_during_the_refill_after_unlock_abandons_without_parking() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let (seen, seen_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            Step {
                path: "/api/ciphers/item-1",
                reply: Reply::Json(cipher),
                pause: Some((seen, release_rx)),
            },
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, _session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock);
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        seen_rx.await.expect("the refill reached the server");
        workspace.asks.abandon(&caller);
        release.send(()).expect("the server answers");
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the teardown stops the batch",
        )
        .await;
        assert!(matches!(outcome, Err(VaultToolError::Abandoned)), "{outcome:?}");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the teardown: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line per action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the session went away before the operation ran");
    }

    /// **Sending the confirmation card back runs nothing and abandons the
    /// refreshed reveal slot.** The slot cleared while the batch card waited
    /// parks a confirmation card naming the fresh destination; a send-back
    /// returns the note, audits `not run` per action and leaves the fresh
    /// slot unwritten and gone.
    #[tokio::test]
    async fn a_batch_confirmation_card_send_back_runs_nothing_and_abandons_the_fresh_slot() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![("/api/ciphers/item-1", cipher)]).await;
        let (workspace, facade, caller, dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(!draft.needs_unlock, "the batch card parks on an unlocked session");
        let stale = draft.actions[0].destination.clone().expect("the get names a slot");
        session.reveal().clear();
        assert!(!std::path::Path::new(&stale).exists(), "the slot is gone");
        approve(&workspace, &caller, draft.id);
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, draft.id, "the confirmation card parks under a fresh id");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        let fresh = confirm.actions[0].destination.clone().expect("the confirmation names a slot");
        assert_ne!(fresh, stale, "the confirmation card names the refreshed destination");
        assert!(std::path::Path::new(&fresh).exists(), "the fresh slot was prepared");
        send_back(&workspace, &caller, confirm.id, "not there");
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::SentBack { note }) if note == "not there"),
            "{result:?}",
        );
        assert!(!std::path::Path::new(&stale).exists(), "the stale slot stays gone");
        assert!(!std::path::Path::new(&fresh).exists(), "the fresh slot is abandoned unwritten");
        let root = session.reveal().prepare().expect("the reveal root");
        let entries: Vec<_> = std::fs::read_dir(&root.path)
            .expect("the reveal root lists")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert!(entries.is_empty(), "no slot directory survives the send-back: {entries:?}");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the send-back: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line for the sent-back action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "send_back");
        assert_eq!(lines[0]["result"], "not run");
        let log = String::from_utf8_lossy(&capture.0.lock().expect("log capture")).into_owned();
        let draft_id = draft.id.to_string();
        let draft_lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("vault_ask_resolved") && line.contains(&draft_id))
            .collect();
        assert_eq!(draft_lines.len(), 1, "one ending for the original batch card: {log}");
        assert!(
            draft_lines[0].contains("ending=\"approved\""),
            "the batch card's ending is its answer's: {}",
            draft_lines[0],
        );
        let confirm_id = confirm.id.to_string();
        let confirm_lines: Vec<&str> = log
            .lines()
            .filter(|line| line.contains("vault_ask_resolved") && line.contains(&confirm_id))
            .collect();
        assert_eq!(confirm_lines.len(), 1, "one ending for the confirmation card: {log}");
        assert!(
            confirm_lines[0].contains("ending=\"sent_back\""),
            "the confirmation card logs its sent_back ending: {}",
            confirm_lines[0],
        );
    }

    /// **A `[vault]` reload while the confirmation card waits runs nothing.**
    /// The confirmation approval settles with `SESSION_CHANGED`, audits the
    /// configuration change per action, parks no card and abandons the fresh
    /// slot.
    #[tokio::test]
    async fn a_batch_reload_during_the_confirmation_card_runs_nothing() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![("/api/ciphers/item-1", cipher)]).await;
        let (workspace, facade, caller, dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(!draft.needs_unlock, "the batch card parks on an unlocked session");
        let stale = draft.actions[0].destination.clone().expect("the get names a slot");
        session.reveal().clear();
        assert!(!std::path::Path::new(&stale).exists(), "the slot is gone");
        approve(&workspace, &caller, draft.id);
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, draft.id, "the confirmation card parks under a fresh id");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        let fresh = confirm.actions[0].destination.clone().expect("the confirmation names a slot");
        assert_ne!(fresh, stale, "the confirmation card names the refreshed destination");
        let next = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "other@example.com".to_owned(),
            idle_minutes: None,
        };
        *workspace.vault.write() = Some(Arc::new(
            test_session(&next, Some(dir.path()), "store").expect("the new session"),
        ));
        approve(&workspace, &caller, confirm.id);
        let result = call.await.expect("the call finishes");
        assert!(
            matches!(&result, Err(VaultToolError::Message(message)) if message.contains("configuration changed")),
            "{result:?}",
        );
        assert!(!std::path::Path::new(&fresh).exists(), "the fresh slot is abandoned unwritten");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the reload: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line per action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the vault configuration changed");
    }

    /// **A seat teardown after the confirmation answer abandons before any
    /// action runs.** The confirmation card parks, its approval is resolved,
    /// and the seat is swept before the handler resumes: `Abandoned` with the
    /// lost-run audit, no action and no card.
    #[tokio::test]
    async fn a_batch_confirmation_approval_abandons_when_the_seat_goes_before_the_run() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};
        use forge_primitives::AskSource;

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let address = serve_vault(vec![("/api/ciphers/item-1", cipher)]).await;
        let (workspace, facade, caller, dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        let stale = draft.actions[0].destination.clone().expect("the get names a slot");
        session.reveal().clear();
        assert!(!std::path::Path::new(&stale).exists(), "the slot is gone");
        approve(&workspace, &caller, draft.id);
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, draft.id, "the confirmation card parks under a fresh id");
        let fresh = confirm.actions[0].destination.clone().expect("the confirmation names a slot");
        assert_ne!(fresh, stale, "the confirmation card names the refreshed destination");
        approve(&workspace, &caller, confirm.id);
        workspace.asks.abandon(&caller);
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), call)
            .await
            .expect("the call finishes")
            .expect("the call task joins");
        assert!(matches!(result, Err(VaultToolError::Abandoned)), "{result:?}");
        assert!(!std::path::Path::new(&fresh).exists(), "the fresh slot is abandoned unwritten");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no card parks after the teardown: {frame:?}",
            );
        }
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line per action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the session went away before the operation ran");
        assert!(
            lines.iter().all(|line| line["result"] != "ok"),
            "no action ran: {}",
            audit_text(&dir),
        );
    }

    /// **A retry card from the confirmation re-parks the as-parked rows with
    /// the confirmed destinations, never the refilled rows, and its retry
    /// unlock that loses the destination again fails with the moved-again
    /// message.** Both the
    /// no-material and the refused-password confirmation branches are
    /// covered.
    #[tokio::test]
    async fn a_confirmation_retry_reparks_the_as_parked_rows_with_the_confirmed_destination() {
        use crate::vault::crypto::encrypt_str;
        use forge_primitives::AskSource;

        for refuse_with_password in [false, true] {
            let unlock = unlockable();
            let cipher = serde_json::json!({
                "id": "item-1",
                "type": 1,
                "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
                "login": {
                    "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
                },
            })
            .to_string();
            let refused =
                r#"{"error":"invalid_grant","error_description":"Username or password is incorrect"}"#
                    .to_owned();
            let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
            let mut steps = vec![
                step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
                step("/identity/connect/token", Reply::Json(unlock.token.clone())),
                step("/api/sync", Reply::Json(unlock.sync.clone())),
                // The initial post-unlock refill.
                step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            ];
            if refuse_with_password {
                // The confirmation's wrong password is refused.
                steps.push(step(
                    "/identity/accounts/prelogin",
                    Reply::Json(unlock.prelogin.clone()),
                ));
                steps.push(step(
                    "/identity/connect/token",
                    Reply::Status { code: 400, body: refused },
                ));
            }
            // The retry card's successful unlock; the moved destination after
            // it fails the batch before any action runs.
            steps.push(step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())));
            steps.push(step("/identity/connect/token", Reply::Json(unlock.token.clone())));
            steps.push(step("/api/sync", Reply::Json(unlock.sync.clone())));
            let address = serve_steps(steps).await;
            let dir = tempfile::tempdir().expect("tempdir");
            let (workspace, facade, caller, session, mut rx) =
                locked_unlockable_workspace(address, dir.path());
            let asked = caller.clone();
            let mut call = {
                let facade = Arc::clone(&facade);
                tokio::spawn(async move {
                    facade
                        .batch(
                            &asked,
                            vec![VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            }],
                        )
                        .await
                })
            };
            let first = parked_batch(&mut rx).await;
            assert!(first.needs_unlock);
            assert_eq!(first.actions[0].summary, "read password for item item-1");
            assert!(first.actions[0].item_name.is_none());
            let stale = first.actions[0].destination.clone().expect("the locked get names a slot");
            // The reveal root is cleared while the locked batch waits.
            session.lock();
            workspace.asks.resolve(
                first.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: Some("open sesame".to_owned()),
                    two_factor: None,
                    released: None,
                },
            );
            let confirm = parked_batch(&mut rx).await;
            assert_ne!(confirm.id, first.id);
            assert!(!confirm.needs_unlock, "the unlock opened the session");
            assert_eq!(
                confirm.summary,
                "the reveal destination moved; approving runs the batch at the new destination",
            );
            assert_eq!(confirm.actions[0].item_name.as_deref(), Some("bank"));
            assert_eq!(confirm.actions[0].summary, "read password for 'bank'");
            let confirmed = confirm.actions[0]
                .destination
                .clone()
                .expect("the confirmation names a destination");
            assert_ne!(confirmed, stale, "the confirmation names the refreshed destination");

            // The session locks again while the confirmation waits, clearing
            // the fresh slot, and the confirmation's answer does not open it.
            session.lock();
            if refuse_with_password {
                workspace.asks.resolve(
                    confirm.id,
                    &caller,
                    VaultAskAnswer {
                        decision: VaultAskDecision::Approve,
                        master_password: Some("the wrong password".to_owned()),
                        two_factor: None,
                        released: None,
                    },
                );
            } else {
                approve(&workspace, &caller, confirm.id);
            }
            let retry = loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv())
                    .await
                    .expect("the retry card re-parks")
                    .expect("the seat stream stays open");
                if let VaultUpdate::BatchAskPending { draft, .. } = frame
                    && draft.id != first.id
                    && draft.id != confirm.id
                {
                    break draft;
                }
            };
            let expected_sentence = if refuse_with_password {
                "the master password was refused; type it again to retry"
            } else {
                "the vault locked while the card waited; unlock it again to retry"
            };
            assert_eq!(retry.summary, expected_sentence);
            assert!(retry.needs_unlock);
            assert_eq!(retry.actions.len(), 1);
            assert!(
                retry.actions[0].item_name.is_none(),
                "the retry card carries no refilled name",
            );
            assert_eq!(
                retry.actions[0].summary, "read password for item item-1",
                "the retry row is the as-parked row, never the refilled summary",
            );
            assert_eq!(
                retry.actions[0].destination.as_deref(),
                Some(confirmed.as_str()),
                "the retry row names the confirmed destination",
            );
            assert!(
                !serde_json::to_string(&retry).expect("serialise").contains("bank"),
                "the retry card carries no refilled name or summary",
            );

            workspace.asks.resolve(
                retry.id,
                &caller,
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: Some("open sesame".to_owned()),
                    two_factor: None,
                    released: None,
                },
            );
            let outcome = finish_without_new_cards(
                &mut call,
                &mut rx,
                &[first.id, confirm.id, retry.id],
                "the retry unlock moves the destination again without another card",
            )
            .await;
            assert!(
                matches!(&outcome, Err(VaultToolError::Message(message)) if message == "the reveal destination moved again; nothing ran"),
                "{outcome:?}"
            );
            while let Ok(frame) = rx.try_recv() {
                assert!(
                    !matches!(
                        frame,
                        VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                    ),
                    "no third card parks: {frame:?}",
                );
            }
            assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
            let lines = tool_audit_lines(&dir);
            assert_eq!(
                lines.len(),
                2,
                "the refusal then the moved destination: {}",
                audit_text(&dir),
            );
            let expected_first = if refuse_with_password {
                "failed: login_refused"
            } else {
                "failed: the session locked after the operation was approved; the door was lost"
            };
            assert_eq!(lines[0]["result"], expected_first);
            assert_eq!(
                lines[1]["result"],
                "failed: the reveal destination moved again; nothing ran",
                "the retry unlock moved the destination again: {}",
                audit_text(&dir),
            );
            assert!(
                lines.iter().all(|line| line["result"] != "ok"),
                "nothing ran: {}",
                audit_text(&dir),
            );
        }
    }

    /// **A lock while the confirmation card waits: the typed material opens
    /// the session, the refreshed destination moved again, and the batch
    /// fails with `the reveal destination moved again; nothing ran` before
    /// any action runs, the audit naming the moved destination.** No third
    /// card parks.
    #[tokio::test]
    async fn a_confirmation_lock_with_material_fails_moved_again_before_any_action_runs() {
        use crate::vault::crypto::{Unlocked, encrypt_str, sha256_hex};
        use crate::vault::session::test_install_unlocked;
        use forge_primitives::AskSource;

        let unlock = unlockable();
        let wrapped = serde_json::from_str::<serde_json::Value>(&unlock.token).expect("token json")
            ["Key"]
            .as_str()
            .expect("the wrapped key")
            .to_owned();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &unlock.user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &unlock.user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            // The unlocked-at-park prepare read.
            step("/api/ciphers/item-1", Reply::Json(cipher)),
            // The first card's material opens the session.
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The confirmation's material opens the session again.
            step("/identity/accounts/prelogin", Reply::Json(unlock.prelogin.clone())),
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: unlock.user_key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: sha256_hex(wrapped.as_bytes()),
            },
        );
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![VaultAction::Get {
                            id: "item-1".to_owned(),
                            fields: vec!["password".to_owned()],
                        }],
                    )
                    .await
            })
        };
        let first = parked_batch(&mut rx).await;
        assert!(!first.needs_unlock, "the batch card parks on an unlocked session");
        let stale = first.actions[0].destination.clone().expect("the get names a slot");
        // A lock while the first card waits clears the root; the material
        // opens the session and the refresh moves the destination.
        session.lock();
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, first.id, "the confirmation card parks under a fresh id");
        assert!(!confirm.needs_unlock);
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        let confirmed =
            confirm.actions[0].destination.clone().expect("the confirmation names a destination");
        assert_ne!(confirmed, stale, "the confirmation card names the refreshed destination");
        // The session locks again while the confirmation waits: the root is
        // cleared, so the confirmed slot is dead.
        session.lock();
        assert!(!std::path::Path::new(&confirmed).exists(), "the confirmed slot is gone");
        workspace.asks.resolve(
            confirm.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: Some("open sesame".to_owned()),
                two_factor: None,
                released: None,
            },
        );
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id, confirm.id],
            "the confirmation completes without another card",
        )
        .await;
        assert!(
            matches!(&outcome, Err(VaultToolError::Message(message)) if message == "the reveal destination moved again; nothing ran"),
            "{outcome:?}"
        );
        assert!(workspace.asks.asks(&caller).is_empty(), "nothing stays parked");
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "no action ran: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(lines[0]["result"], "failed: the reveal destination moved again; nothing ran");
        let root = session.reveal().prepare().expect("the reveal root");
        let entries: Vec<_> = std::fs::read_dir(&root.path)
            .expect("the reveal root lists")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert!(entries.is_empty(), "no refreshed slot survives the failure: {entries:?}");
    }

    /// **A confirmation card draws the refreshed rows; its retry rows are
    /// the as-parked rows with the confirmed destinations.** No retry row
    /// carries a name or summary a refill decrypted.
    #[tokio::test]
    async fn batch_confirmation_rows_are_refreshed_and_retry_rows_keep_the_as_parked_draft() {
        let (_workspace, facade, caller, _dir, _rx) = locked_worker_workspace();
        let session = facade.session().expect("the session");
        let group = uuid::Uuid::new_v4();
        let mut item = facade
            .prepare_action(
                &session,
                &caller,
                VaultAction::Get { id: "item-1".to_owned(), fields: vec!["password".to_owned()] },
                RevealSlot::Batch(group),
                None,
            )
            .await
            .expect("a locked get prepares");
        let parked_rows = vec![VaultBatchItem::from_draft(&item.draft)];
        assert_eq!(parked_rows[0].summary, "read password for item item-1");
        assert!(parked_rows[0].item_name.is_none());
        // A refill wrote a decrypted name and summary into the item draft,
        // and the refresh moved its destination.
        item.draft.item_name = Some("bank".to_owned());
        item.draft.summary = "read password for 'bank'".to_owned();
        item.draft.destination = Some("/tmp/confirmed-slot".to_owned());

        let confirmation = batch_confirmation(std::slice::from_ref(&item), &parked_rows);
        assert_eq!(confirmation.rows[0].item_name.as_deref(), Some("bank"));
        assert_eq!(confirmation.rows[0].summary, "read password for 'bank'");
        assert_eq!(confirmation.rows[0].destination.as_deref(), Some("/tmp/confirmed-slot"));
        assert_eq!(confirmation.retry_rows[0].item_name, None);
        assert_eq!(confirmation.retry_rows[0].summary, "read password for item item-1");
        assert_eq!(confirmation.retry_rows[0].destination.as_deref(), Some("/tmp/confirmed-slot"));
    }

    /// **A lock before a moved-destination confirmation can park fails the
    /// batch as `Locked` and parks no card.** The lock cleared the reveal
    /// root the refresh prepared into, so the confirmation path audits the
    /// lost door per action and registers no confirmation card.
    #[tokio::test]
    async fn a_locked_session_before_the_confirmation_fails_locked_without_parking() {
        use forge_primitives::AskSource;

        let address: std::net::SocketAddr = "127.0.0.1:1".parse().expect("addr");
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let group = uuid::Uuid::new_v4();
        let mut item = facade
            .prepare_action(
                &session,
                &caller,
                VaultAction::Get { id: "item-1".to_owned(), fields: vec!["password".to_owned()] },
                RevealSlot::Batch(group),
                None,
            )
            .await
            .expect("a locked get prepares");
        let parked_rows = vec![VaultBatchItem::from_draft(&item.draft)];
        let stale = item.draft.destination.clone().expect("the locked get names a slot");
        // The lock clears the reveal root and the refresh moves the destination
        // to a slot the parked rows never named.
        session.lock();
        ProdVaultFacade::refresh_batch_slots(&session, std::slice::from_mut(&mut item))
            .expect("the refresh re-prepares the stale slot");
        assert_ne!(
            item.draft.destination.as_deref(),
            Some(stale.as_str()),
            "the destination moved",
        );
        let intent = workspace.asks.begin(&caller);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            facade.confirm_moved_destination(&caller, &intent, &session, &mut [item], &parked_rows),
        )
        .await
        .expect("the lock guard returns without parking a card");
        assert!(matches!(result, Err(VaultToolError::Locked)), "{result:?}");
        assert!(workspace.asks.asks(&caller).is_empty(), "no confirmation card parks");
        while let Ok(frame) = rx.try_recv() {
            assert!(
                !matches!(
                    frame,
                    VaultUpdate::AskPending { .. } | VaultUpdate::BatchAskPending { .. }
                ),
                "no confirmation card parks: {frame:?}",
            );
        }
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 1, "one line for the one action: {}", audit_text(&dir));
        assert_eq!(lines[0]["tool"], "vault__get");
        assert_eq!(lines[0]["decision"], "approve");
        assert_eq!(
            lines[0]["result"],
            "failed: the session locked after the operation was approved; the door was lost"
        );
    }

    /// **Every refreshed destination in a multi-row batch is confirmed and
    /// written.** Two `get` actions lose their slots while the card waits;
    /// one confirmation card names both refreshed destinations, and after
    /// approval both files land in those destinations.
    #[tokio::test]
    async fn a_batch_confirmation_names_both_refreshed_destinations_and_writes_both_files() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            // The prepare reads for the two actions.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            // The run reads for the two actions.
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
        ])
        .await;
        let (workspace, facade, caller, dir, mut rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move {
                facade
                    .batch(
                        &asked,
                        vec![
                            VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            },
                            VaultAction::Get {
                                id: "item-1".to_owned(),
                                fields: vec!["password".to_owned()],
                            },
                        ],
                    )
                    .await
            })
        };
        let draft = parked_batch(&mut rx).await;
        assert!(!draft.needs_unlock);
        assert_eq!(draft.actions.len(), 2);
        let stale: Vec<String> = draft
            .actions
            .iter()
            .map(|row| row.destination.clone().expect("each get names a slot"))
            .collect();
        assert_ne!(stale[0], stale[1], "each get prepared its own slot");
        session.reveal().clear();
        assert!(!std::path::Path::new(&stale[0]).exists());
        assert!(!std::path::Path::new(&stale[1]).exists());
        approve(&workspace, &caller, draft.id);
        let confirm = parked_batch(&mut rx).await;
        assert_ne!(confirm.id, draft.id, "the confirmation card parks under a fresh id");
        assert_eq!(
            confirm.summary,
            "the reveal destination moved; approving runs the batch at the new destination",
        );
        assert_eq!(confirm.actions.len(), 2);
        let confirmed: Vec<String> = confirm
            .actions
            .iter()
            .map(|row| row.destination.clone().expect("each row names a destination"))
            .collect();
        assert_ne!(confirmed[0], stale[0]);
        assert_ne!(confirmed[1], stale[1]);
        assert_ne!(confirmed[0], confirmed[1], "both refreshed destinations are named");
        for (row, destination) in confirm.actions.iter().zip(confirmed.iter()) {
            assert_eq!(row.item_name.as_deref(), Some("bank"));
            assert_eq!(row.summary, "read password for 'bank'");
            assert!(std::path::Path::new(destination).exists(), "the refreshed slot exists");
        }
        approve(&workspace, &caller, confirm.id);
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[draft.id, confirm.id],
            "the batch completes",
        )
        .await
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 2);
        for (index, destination) in confirmed.iter().enumerate() {
            let result = outcome.results[index].result.as_ref().expect("the get reveals");
            let path = result["values"][0]["path"].as_str().expect("a reveal path");
            assert_eq!(
                Path::new(path).parent().expect("the slot dir").display().to_string(),
                *destination,
                "file {index} lands in the destination the confirmation card named",
            );
            assert_eq!(std::fs::read(path).expect("the reveal file"), b"hunter2");
        }
        let lines = tool_audit_lines(&dir);
        assert_eq!(lines.len(), 2, "one audit line per action: {}", audit_text(&dir));
        assert!(lines.iter().all(|line| line["result"] == "ok"));
        assert!(!std::path::Path::new(&stale[0]).exists(), "the first stale slot is gone");
        assert!(!std::path::Path::new(&stale[1]).exists(), "the second stale slot is gone");
    }

    /// **A locked batch approves with released material too.** The gesture's
    /// material unlocks the shared session and runs the actions under one
    /// card with no second card.
    #[tokio::test]
    async fn a_locked_batch_released_approval_unlocks_and_runs_in_one_step() {
        let unlock = unlockable();
        let folders = r#"{"data":[],"object":"list","continuationToken":null}"#.to_owned();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            // The released material's token refresh and sync.
            step("/identity/connect/token", Reply::Json(unlock.token.clone())),
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            // The folder_list run: ensure_keys_current's sync, then the list.
            step("/api/sync", Reply::Json(unlock.sync.clone())),
            step("/api/folders", Reply::Json(folders)),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let (workspace, facade, caller, session, mut rx) =
            locked_unlockable_workspace(address, dir.path());
        let asked = caller.clone();
        let mut call = {
            let facade = Arc::clone(&facade);
            tokio::spawn(async move { facade.batch(&asked, vec![VaultAction::FolderList]).await })
        };
        let first = parked_batch(&mut rx).await;
        assert!(first.needs_unlock, "the locked batch asks for the unlock");
        assert!(first.actions[0].item_name.is_none());
        workspace.asks.resolve(
            first.id,
            &caller,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: Some(VaultReleased {
                    refresh_token: "refresh".to_owned(),
                    user_key: unlock.user_key.to_base64().to_string(),
                }),
            },
        );
        let outcome = finish_without_new_cards(
            &mut call,
            &mut rx,
            &[first.id],
            "the released batch completes",
        )
        .await
        .expect("the batch runs");
        assert_eq!(outcome.results.len(), 1);
        assert_eq!(
            outcome.results[0].result.as_ref().expect("folders listed")["folders"],
            serde_json::json!([])
        );
        assert!(!session.is_locked(), "the released material unlocked the session");
        let audit = audit_text(&dir);
        let parsed: Vec<serde_json::Value> =
            audit.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let unlocks: Vec<&serde_json::Value> =
            parsed.iter().filter(|line| line["event"] == "unlock").collect();
        assert_eq!(unlocks.len(), 1, "one unlock lifecycle line: {audit}");
        assert_eq!(unlocks[0]["door"], "released");
        assert_eq!(unlocks[0]["outcome"], "ok");
        let ops: Vec<&serde_json::Value> =
            parsed.iter().filter(|line| line["tool"] == "vault__folder_list").collect();
        assert_eq!(ops.len(), 1, "one per-action line: {audit}");
        assert_eq!(ops[0]["result"], "ok");
    }

    /// **A failed later fill refill keeps the origins an earlier refill
    /// decrypted.** The prepared draft stores the origins and only a fresh
    /// answer replaces them, so the origin-bearing summary survives a lookup
    /// that fails.
    #[tokio::test]
    async fn a_failed_fill_refill_keeps_the_origins_an_earlier_refill_decrypted() {
        use crate::vault::crypto::{encrypt_str, make_symmetric_key, sha256_hex};

        let user_key = make_symmetric_key();
        let cipher = serde_json::json!({
            "id": "item-1",
            "type": 1,
            "name": encrypt_str("bank", &user_key).expect("the name"),
            "login": {
                "uri": encrypt_str("https://bank.example/login", &user_key).expect("the uri"),
                "password": encrypt_str("hunter2", &user_key).expect("the password"),
            },
        })
        .to_string();
        let step = |path: &'static str, reply: Reply| Step { path, reply, pause: None };
        let address = serve_steps(vec![
            step("/api/ciphers/item-1", Reply::Json(cipher.clone())),
            step("/api/ciphers/item-1", Reply::Json(cipher)),
            step("/api/ciphers/item-1", Reply::Status { code: 500, body: "{}".to_owned() }),
        ])
        .await;
        let (_workspace, facade, caller, _dir, _rx, session) =
            unlocked_worker_workspace(address, user_key, sha256_hex(b"unlocked-key"));
        let mut item = facade
            .prepare_action(
                &session,
                &caller,
                VaultAction::Fill {
                    item_id: "item-1".to_owned(),
                    field: "password".to_owned(),
                    target: None,
                },
                RevealSlot::Root,
                None,
            )
            .await
            .expect("the fill prepares");
        let origin_summary = "type password for 'bank' into https://bank.example (the item's URI is https://bank.example)";
        assert_eq!(item.draft.summary, origin_summary);
        facade.refill_action(&session, &mut item).await;
        assert_eq!(item.draft.summary, origin_summary, "a successful refill keeps the origins");
        facade.refill_action(&session, &mut item).await;
        assert_eq!(
            item.draft.summary, origin_summary,
            "a failed later lookup keeps the origins the earlier refill decrypted",
        );
        assert_eq!(item.draft.item_name.as_deref(), Some("bank"));
    }
}
