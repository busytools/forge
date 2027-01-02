//! The vault family's host-native tools (`vault__*`).
//!
//! Thirteen single tools plus `vault__batch`: every uncached call is held for
//! the reader's approval, unless an identical repeat read by the same seat
//! while the vault stays unlocked reuses its approval (audited `cached`), and
//! a batch whose every action is an already-cached read runs with no card.
//! Valid write calls always park a card. The blocked handler parks a `VaultDraft` (or
//! one `VaultBatchDraft` for a batch) in the family's registry, the dock draws
//! it, and no held operation runs in the vault unless the answer approved it.
//! The card never carries a secret value, and neither does a result: a read
//! answers with the path of a private temp file, and a fill types the value
//! into the page without it ever crossing the call.
//!
//! The family describes itself through `HostToolProvider`, so the host
//! registers it without this crate depending on the CLI subprocess crate:
//! the names, descriptions and schemas here are what the host advertises,
//! unchanged from when the host owned them.

use std::sync::Arc;

use forge_primitives::SessionSlot;
use forge_primitives::vault::VaultTool;
use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::native::host::{HostToolOutput, HostToolProvider, HostToolSpec};
use crate::vault::facade::{
    CreateInput, CustomFieldFileInput, PatchInput, VaultFacade, VaultToolError, WriteFiles,
};
use crate::vault::{MAX_BATCH_ACTIONS, VaultAction, VaultBatchOutcome};

/// The one batch tool, advertised beside the thirteen single tools.
const BATCH_TOOL: &str = "vault__batch";

/// The vault family, bound to the session whose dock answers its calls.
pub struct VaultTools {
    facade: Arc<dyn VaultFacade>,
    slot: SessionSlot,
}

impl VaultTools {
    pub fn new(facade: Arc<dyn VaultFacade>, slot: SessionSlot) -> Self {
        Self { facade, slot }
    }

    fn describe(tool: VaultTool) -> String {
        let base = match tool {
            VaultTool::Search => {
                "Search the vault by item name, username or URI, case-insensitively. Returns \
                 metadata only: {items: [{id, name, username, uris, folder, collection, \
                 updated_at}]}. The `collection` field is always null: this family does not \
                 read collections. Passwords, notes, TOTP seeds, card numbers and CVVs are \
                 never returned by a search: TOTP seeds are decrypted only to read the \
                 non-secret otpauth parameters and are never returned. Pass `detail: true` to \
                 add the vault__get metadata keys (type, folder_id, collection_ids, favorite, \
                 revision_date, deleted_date, attachments, card_brand, totp, factor, \
                 custom_fields; never a secret value) to each hit; default false returns the \
                 seven-key rows above. A repeat search with the same normalized query \
                 (trimmed, lowercased), effective limit (default 20, clamped 1 to 100) and \
                 detail flag by the same seat while the vault stays unlocked needs no card \
                 (it is audited `cached`); any vault mutation, a changed vault fingerprint \
                 (any item or folder change), or a vault lock re-approves it. The call is held \
                 unless this seat's identical read is already approved while the vault stays \
                 unlocked. The card shows the query, and the hit count when the session is \
                 open, since a search needs no decrypted metadata to name itself. The card is \
                 the approval for this call, so never pre-ask the same decision in chat first."
            }
            VaultTool::Get => {
                "Read one vault item. By default returns metadata only: id, name, type, \
                 username, uris, folder_id, collection_ids, favorite, card brand, custom-field \
                 names (never values), attachments and dates. Pass `fields` to \
                 write one or more selected values to private temp files and answer their \
                 paths: password, notes, custom:<name>, card.cardholder, card.number, \
                 card.expiry (JSON: expMonth and expYear) and card.code, plus totp (the \
                 computed code; the seed itself is never revealed). Metadata carries a \
                 non-secret `totp` block (present, and an otpauth URI's issuer, account, \
                 digits, period and algorithm) and `factor` when a custom field named `2fa` \
                 holds the site's real second factor (totp, sms, passkey, push or recovery). \
                 **The answer is a path, never a value. Hand the path to the program that \
                 needs the secret. Do not open, cat or print the file yourself - anything you \
                 read enters this conversation and is recorded.** The files sit in a private \
                 per-process temp directory; the next read replaces them and the vault's lock \
                 removes them. When a page needs the value typed, use vault__fill instead of \
                 revealing and retyping. A repeat metadata read, or a repeat of the same field \
                 for the same item, by the same seat while the vault stays unlocked needs no \
                 card (audited `cached`); a write to the item, a changed item revision or \
                 deleted state, or a vault lock re-approves it. Approving a get with `fields` \
                 also records the metadata approval, and a repeat of any previously approved \
                 field is skipped on the card (single calls only; batch rows keep the full \
                 field list). The call is held unless this seat's identical read is already \
                 approved while the vault stays unlocked. The card names the item, the fields \
                 and the destination (for the item's name, a locked card draws only the item \
                 id until unlock names it, while the field list and destination still draw). \
                 The card is the approval for this call, so never pre-ask the same decision in \
                 chat first."
            }
            VaultTool::Create => {
                "Create a login, secure note or card. `type` defaults to login. A login sets \
                 username and uri; a card sets cardholder_name, number_file, exp_month, \
                 exp_year, code_file and optionally brand; a note uses notes. **Every secret \
                 is a file**: `password_file`, `notes_file`, `totp_file` (an otpauth:// URI or \
                 the bare base32 seed), `number_file`, `code_file` and `custom_fields_files` \
                 ([{name, path, type?}] with type text, hidden or boolean), each read from a \
                 file inside this session's working directory; the inline password, notes, \
                 totp, card number, CVV and custom value arguments are gone. `generate: true` \
                 mints the password in process and never answers it, which is the normal way \
                 to create a login. **Never place a secret in an argument, a command line or \
                 your own prose, and never write a secret into a shell command to create the \
                 file - shell arguments are recorded.** The call is held; the card says what \
                 is being created, drawing the caller-supplied name and masking every secret \
                 value even while the vault is locked. A write is never cached; every valid \
                 call parks a card. The card is the approval for this \
                 call, so never pre-ask the same decision in chat first."
            }
            VaultTool::Update => {
                "Change fields on one item. `patch` accepts name, username, uri, \
                 cardholder_name, exp_month, exp_year, brand and folder_id; only the fields \
                 present are changed. **Every secret is a file**: `password_file`, \
                 `notes_file`, `totp_file`, `number_file`, `code_file` and \
                 `custom_fields_files` at the top level, each read from a file inside this \
                 session's working directory; the inline password, notes, totp, card number, \
                 CVV and custom value arguments are gone. `generate: true` mints the password \
                 in process and never answers it. **Never place a secret in an argument, a \
                 command line or your own prose, and never write a secret into a shell command \
                 to create the file - shell arguments are recorded.** The call is held; the \
                 card names the item (for the item's name, a locked card draws only the \
                 item id until unlock names it, while the masked diff still draws) \
                 and a masked diff, never the values. A write is never cached; every valid \
                 call parks a card. The card is the \
                 approval for this call, so never pre-ask the same decision in chat first."
            }
            VaultTool::Trash => {
                "Move one item to the trash (a soft delete). The call is held; the card names \
                 the item (for the item's name, a locked card draws only the item id until \
                 unlock names it). Use \
                 vault__restore to bring it back. A write is never cached; every valid call \
                 parks a card. The card is the approval for this \
                 call, so never pre-ask the same decision in chat first."
            }
            VaultTool::Restore => {
                "Restore one item from the trash. The call is held; the card names the item \
                 (for the item's name, a locked card draws only the item id until unlock \
                 names it). \
                 A write is never cached; every valid call parks a card. \
                 The card is the approval for this call, so never pre-ask the same decision \
                 in chat first."
            }
            VaultTool::Fill => {
                "Type one of an item's values into the page the session's browser has open - the \
                 focused element, or `target`'s selector - in process. **The value crosses no \
                 tool result and no model context**, so a login is one card instead of a reveal \
                 and a retype. `field` takes password, notes, totp (the computed code), \
                 custom:<name>, card.cardholder, card.number or card.code; a card's expiry is two \
                 values and is not a fill field. A matched fill's card summary reads `type \
                 <field> for <item> into <tab> (the item's URI is X)` (`the item's URIs are X, Y` \
                 for several), where <item> is the item's quoted name or `item <id>`, <field> is \
                 the field name, <tab> is the tab's origin, and X and Y are the item's distinct \
                 URI origins (scheme, host and port). **An unlocked \
                 origin mismatch still parks the card**: when the tab's origin is not among the \
                 item's distinct URI origins, or the item has no URI, the summary reads `type \
                 <field> for <item> into <tab> - origin mismatch: the item's URI is X` (`the \
                 item's URIs are X, Y` for several, `the item has no URI` for none), and for a \
                 login item it adds `; approving also adds <tab> to the item's URIs` (a non-login \
                 item, a card or note, cannot store a URI and omits the clause); a locked fill \
                 parks its key-free card (`type <field> for item <id> into <tab>`, no callout) \
                 and defers the check until unlock. Approving an unlocked mismatch card types the \
                 value and, for a login item, appends the tab origin to the item's URIs so a \
                 later fill on that origin is a matched fill (the primary URI stays; a login with \
                 no URI at all gains the origin as its primary) and returns {filled, field, \
                 remembered_origin}, that origin string; an origin already among the item's URIs \
                 when the fill runs skips the write and still answers remembered_origin, and a \
                 non-login item (a card or note, or a login that stopped being one before the \
                 run) adds no URI and answers {filled, field}. A matched fill returns \
                 {filled, field}. The remember write runs before the typing: a failed key check \
                 before the write or a failed remember write returns the write error (`the \
                 operation did not run: ...`, or `the server answered but the reply could not be \
                 read; check before retrying: ...` when the write's success reply could not be \
                 read) and types nothing; a typing failure after the write returns an error naming \
                 the origin added and the typing failure (`was added to the item's URIs`, or `was \
                 already among the item's URIs` when the origin was already listed and the write \
                 was skipped), and the value typed is read from the item as the remember step \
                 left it, so a code or field changed meanwhile is the one typed (when that read \
                 fails, the call types nothing and returns `the origin <tab> was added to the \
                 item's URIs, but the value could not be read: ...` if the write added it, or the \
                 plain read error otherwise; a decrypt failure there locks the session). \
                 vault__update rewrites the primary URI and the URI-list entry that held it, so a \
                 remembered origin that became the item's primary is replaced by \
                 `vault__update patch.uri`; an origin appended beside an existing primary is \
                 removed in the Vaultwarden web interface. Only a matched fill caches. A repeat \
                 fill of the same item, field and tab origin by the same seat while the vault \
                 stays unlocked needs no card (audited `cached`); a write to the item, a changed \
                 item revision or deleted state, a different tab origin, or a vault lock \
                 re-approves it. A mismatch fill has no cached approval, seeds none and always \
                 cards. The fill is keyed by item, field and the tab origin the card names (the \
                 target selector is not part of the key); a tab whose origin moved away from the \
                 origin the card named refuses without typing and remembers nothing: `the tab's \
                 origin changed; nothing was typed` when the card was a mismatch card or the tab \
                 moved to another of the item's origins, and `the tab is on X but the item's URI \
                 is Y; nothing was typed` (or the item's no-URI refusal) when a matched or locked \
                 card's tab moved to an origin outside the item's URIs. A locked session defers \
                 the origin check until unlock and checks before typing: a mismatch after unlock \
                 refuses without typing or remembering (`the tab is on X but the item's URI is Y; \
                 nothing was typed` when the item has one distinct origin, `the tab is on X but \
                 the item's URIs are Y, Z; nothing was typed` when it has several, or `the item \
                 has no URI, so there is nothing to check the tab against` when the item's key is \
                 held), leaves the session unlocked and re-parks no card; a later vault__fill \
                 call on an origin outside the item's URIs parks the mismatch card (or the \
                 no-URI card for an item with no URI). \
                 An unlocked fill on an item whose organization key the session does not hold \
                 refuses before any card: with a URI it answers `the item's URI could not be \
                 read, so there is nothing to check the tab against`, and with no URI it answers \
                 with the vault's missing-key error; a URI that fails to decrypt (a corrupt value \
                 or a rotated key) refuses before any card with the crypto error and locks the \
                 session. On a locked session the key-free card parks first and the item fails at \
                 run after unlock with the vault's missing-key error when the item's organization \
                 key is missing (with or without a URI), or with the crypto error and locks the \
                 session when a URI fails to decrypt, typing and remembering nothing. The call is \
                 held unless this seat's \
                 identical read is already approved while the vault stays unlocked. The card \
                 names the item, the field and the origin (for the item's name, a locked card \
                 draws only the item id until unlock names it, while the field and the tab origin \
                 still draw). The card is the approval for this call, so never pre-ask the same \
                 decision in chat first."
            }
            VaultTool::AttachmentGet => {
                "Download and decrypt one attachment to `destination`, which must resolve \
                 inside this session's working directory. Returns {path, size, sha256}; the \
                 file is written mode 0600, and the result carries no item name. A repeat \
                 download of the same item, attachment and destination by the same seat while \
                 the vault stays unlocked needs no card (audited `cached`); a write to the \
                 item, a changed item revision or deleted state, a different destination, or \
                 a vault lock re-approves it. The destination key is the caller's spelling \
                 together with the resolved destination path the card draws, so two spellings \
                 of the same path are distinct keys and a changed resolved path re-approves it. \
                 The call is held \
                 unless this seat's identical read is already approved while the vault stays \
                 unlocked. The card names the item, the attachment and its size when the call \
                 parks on an open session. On a locked card it draws only the item id, the \
                 attachment id and the destination; the unlock records the item name in the \
                 audit line (and a batch result row's summary), while the attachment stays \
                 named by its id. The card is the approval for this call, so never pre-ask \
                 the same decision in chat first."
            }
            VaultTool::AttachmentPut => {
                "Upload one file from `path`, which must resolve inside this session's working \
                 directory. Pass `replace_attachment_id` to replace an existing attachment as \
                 one held intent naming both files; the delete is never a separate tool. \
                 Returns {id, name, size, sha256, replaced}; `name` is the attachment file's \
                 own name, never the item's name, and `replaced` is the removed \
                 attachment's id, null when none was replaced. The card names the file, its \
                 size and whether it replaces an attachment (an existing item's name is \
                 drawn only once the session is open; the attachment file's own name and \
                 size still draw while the vault is locked). A write is never cached; every \
                 valid call parks a card. The card is the approval for \
                 this call, so never pre-ask the same decision in chat first."
            }
            VaultTool::FolderList => {
                "List the vault's folders as {folders: [{id, name}]}. A repeat folder list by \
                 the same seat while the vault's folders are unchanged and the vault stays \
                 unlocked needs no card (audited `cached`); a folder write, a changed folder \
                 fingerprint, or a vault lock re-approves it. The call is held unless this \
                 seat's identical read is already approved while the vault stays unlocked. \
                 The card draws only its `list folders` summary and names no item or folder, \
                 and the folder names are decrypted when the action runs after unlock. The \
                 card is the approval for this call, so never pre-ask the same decision in \
                 chat first."
            }
            VaultTool::FolderCreate => {
                "Create a folder. The call is held; the card names the folder by the \
                 caller-supplied name even while the vault is locked. A write is never cached; \
                 every valid call parks a card. The card is \
                 the approval for this call, so never pre-ask the same decision in chat first."
            }
            VaultTool::FolderUpdate => {
                "Rename a folder. The call is held; the card names the folder by its id and \
                 the caller-supplied new name even while the vault is locked. A write is never \
                 cached; every valid call parks a card. The card is \
                 the approval for this call, so never pre-ask the \
                 same decision in chat first."
            }
            VaultTool::FolderDelete => {
                "Delete a folder permanently. Its items are not deleted; they move to No \
                 Folder. The call is held; the card says so plainly (it names the folder on \
                 an open session, and on a locked card draws the folder id in place of the \
                 decrypted name until unlock names it). A write is never cached; every valid \
                 call parks a card. The card is the \
                 approval for this call, so never pre-ask the same decision in chat first."
            }
        };
        format!("{base} To submit several vault actions under one approval, use vault__batch.")
    }

    fn batch_description() -> &'static str {
        "Submit several vault actions in one held call: one approval card lists every \
         action in the order given (or no card when every action is an already-cached read \
         by the same seat while the vault stays unlocked), and one decision covers every \
         action: approving attempts them all in the listed order and declining runs none. \
         `actions` is a \
         list of `{tool, args}` where `tool` is any of the thirteen vault tools and \
         `args` is exactly the object that tool takes. Each action is parsed against \
         its own schema and its inputs are prepared (files read, the create type-field \
         check, reveal field validation and attachment checks) before the card is shown; a \
         patch's item-type check runs when the action runs; an invalid action refuses the \
         whole batch naming its position and tool and nothing is parked. At most 50 \
         actions may ride one batch, and the `attachment_put` files of all actions \
         together may total at most 525 MiB; a batch over that is refused naming the \
         action. After approval every action is attempted in the listed order; if one \
         fails, the rest still run and the result names each action applied or failed \
         with its error - a partial application is the normal failure shape, with no \
         rollback. The result is `{results: [{index, tool, summary, outcome, \
         result|error}]}` in the listed order: `index` is 1-based, `outcome` is \
         `applied` or `failed`, an applied action carries the same `result` its single \
         tool returns. A failed write action's `error` usually carries its operation's \
         outcome class in prose (\"the operation did not run: ...\" or \"the server \
         answered but the reply could not be read; check before retrying: ...\"); a \
         write that landed or partly landed returns a plain message naming what landed, \
         a transport error sending a write before any step landed is wrapped \"the \
         operation did not run\"; a transport error reading the write's own success \
         reply is the unreadable-reply class; a transport error after a landed step \
         keeps the plain landed message. A read the tool makes before its write \
         keeps its own error text when the reply is unreadable; the exception is the \
         fresh server sync a write runs just before sending to confirm the account's \
         wrapped user key has not changed, whose failure is wrapped \
         \"the operation did not run\". A \
         failed read or a refused fill returns the operation's plain error text, and the \
         class is in the prose, not a JSON key. `is_error` is true when any action \
         failed. A declined or sent-back batch returns a plain refusal error, not a \
         results list. Every secret is a file exactly as on the single tools, inside each \
         action's `args`: `password_file`, `notes_file`, `totp_file`, `number_file`, \
         `code_file` and `custom_fields_files`, plus the `generate` flag (a boolean \
         that mints the password in process); never place a secret in an argument, a \
         command line or your own prose - shell arguments are recorded. The card \
         masks every secret value and carries none; it lists each action's tool, \
         summary, item and id (an open-session card draws the item name and id; a \
         card parked while the vault is locked draws the id in place of the \
         decrypted name for an existing item or folder, its summary naming the id; \
         a create or folder-create row draws the caller-supplied name, a \
         folder-update row the folder id and the new name, and a search row its \
         query, since those need no decrypted metadata; the field, destination, \
         masked diff and fill origin still draw), field, destination, masked diff \
         and attachment. A `get` \
         with `fields` in a batch writes into its own private subdirectory under the \
         vault temp directory, so two gets in one batch keep both sets of files; the \
         next reveal (single or batch) replaces the previous plaintext. An unlocked fill row whose \
         tab origin is outside the item's URIs (or an item with no URI) still parks the batch \
         card, with that row's summary carrying the origin mismatch callout and, for a login \
         item, `; approving also adds <tab> to the item's URIs`; approving the batch runs the \
         fill and appends the tab origin to the item's URIs like the single tool (the row's \
         result adds remembered_origin, whether the fill wrote the origin or found it already \
         listed; a non-login item adds no URI and answers {filled, field}), and a mismatch fill \
         is never cached. When the \
         vault is locked, checks that need the keys (item lookups, a fill's origin) \
         are deferred while the vault is locked and checked when the action runs; a \
         deferred check that fails (a fill origin mismatch, a tab whose origin moved to \
         another of the item's origins than the card named, or an item with no URI among them) \
         fails only that item while the rest still run and remembers nothing. \
         Approving a locked card unlocks the shared session and runs the actions in \
         one step, with no second card - except a destination confirmation when a \
         reveal destination moved. The trigger is any lock or cleared reveal root \
         that makes the vault ask gate re-prepare a batch get's stale reveal \
         directory (including a lock during or after the post-unlock refill), not \
         only a lock during the batch card's wait. When that happens, the vault ask \
         gate parks a second \
         vault_batch_ask_pending card under a fresh id whose headline is \
         `the reveal destination moved; approving runs the batch at the new destination`; \
         the blocked call waits for respond_vault_ask { key, id, answer } addressed to \
         that new id (not the original batch id). Its rows carry the refreshed \
         destinations, names and summaries; the card parks on an unlocked session. \
         Nothing has run before this card: the get runs only \
         after the confirmation card is approved, and when no destination changed \
         there is no second card. A decline or send-back at the confirmation card \
         runs nothing (the whole batch is audited not run). A retry card from it \
         re-parks from the as-parked rows with the confirmed destinations, never \
         the names or summaries the unlock refilled. A lock that leaves the \
         session locked before the confirmation card can park fails the batch \
         with the Locked error (the vault session is locked; the next call asks \
         for the master password) before any action runs and parks no \
         confirmation card. A lock during the confirmation card's wait that \
         clears the root re-parks a failure card naming the lock (the vault \
         locked while the card waited; unlock it again to retry) when the \
         confirmation's approval carries no unlock material, and fails the \
         batch with `the reveal destination moved again; nothing ran` when the \
         card's own unlock opens the session but the refreshed destination \
         moved again, the audit recording the same. The locked \
         card's rows carry only what needs no keys (each fill action still reads the \
         tab's origin), and after the \
         unlock the result rows' summary carries the refilled summary while each \
         action's result is that tool's own payload (carrying the item name only \
         where that tool returns one; fill returns {filled, field} (a locked fill row never \
         remembers, so no remembered_origin), attachment_get \
         {path, size, sha256} and attachment_put the attachment file's own name, \
         so none of those three carries the item name) and the \
         audit lines record the decrypted item name in item_name, never a summary. \
         If the session locks while the card waits, the card draws the unlock \
         fields: an approval carrying unlock material offered on the card itself (a \
         typed master password or a device unlock) opens the session in place and the \
         actions run; an approval carrying no unlock material on a card parked locked \
         answers with the Locked error (the vault session is locked; the next call asks \
         for the master password) and runs nothing, while a card drawn unlocked that locked \
         while it waited re-parks a card naming the lock and asking for the unlock \
         again, and its retry runs the already-approved actions without another \
         approval card. A refused unlock that a retype fixes (LoginRefused, \
         ReleaseRefused or Locked; the Locked refusal class is the lock overtaking \
         the unlock's own network work, distinct from the terminal Locked error) \
         settles the spent card as approved, records the \
         failure class in the audit, and re-parks a card naming the refusal whose \
         headline summary is the refusal sentence; the retry card re-parks from the \
         rows as they were parked (a card parked on an open session keeps its rows' \
         item names and summaries while its headline summary becomes the refusal \
         sentence; a card parked while locked stays key-free), and its \
         retry unlock runs the already-approved actions without another approval card; \
         any other unlock failure (prelogin, sync, key or transport) ends the batch \
         with the tool row's error and parks no retry card. A vault reload during or \
         after the unlock fails the batch with the vault configuration changed while \
         the call was parked; nothing ran (the SESSION_CHANGED error) and runs nothing. \
         A batch whose every action is an already-cached read by the same seat while the \
         vault stays unlocked runs with no card (audited `cached`). An approved carded batch \
         lists every action and audits every row `approve`, caching each read action that \
         ran and succeeded under the lock generation captured at its prepare and never a \
         write; a card whose wait crossed a lock runs its reads but seeds nothing; a decline \
         or send-back runs nothing, caches nothing and audits its rows `decline` or \
         `send_back` with result `not run`. \
         The call is held unless every action is an already-cached read by the same seat \
         while the vault stays unlocked; the card \
         is the approval for this call, so never pre-ask the same decision in chat \
         first."
    }

    fn batch_schema() -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "actions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_BATCH_ACTIONS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "tool": {
                                "type": "string",
                                "enum": VaultTool::ALL
                                    .iter()
                                    .map(|tool| tool.as_str())
                                    .collect::<Vec<_>>(),
                            },
                            "args": {
                                "type": "object",
                                "description": "The arguments the named tool takes, validated against its own schema",
                            },
                        },
                        "required": ["tool", "args"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["actions"],
            "additionalProperties": false,
        })
    }

    fn schema(tool: VaultTool) -> Value {
        match tool {
            VaultTool::Search => serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Text to match against item name, username or URI." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Maximum rows to return; defaults to 20." },
                    "detail": { "type": "boolean", "description": "When true, each hit also carries the vault__get metadata keys (type, folder_id, collection_ids, favorite, revision_date, deleted_date, attachments, card_brand, totp, factor, custom_fields; never a secret value). Default false keeps the seven-key rows." }
                },
                "required": ["query"],
                "additionalProperties": false,
            }),
            VaultTool::Get => serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The item's id." },
                    "fields": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "string",
                            "pattern": "^(password|notes|totp|card\\.(cardholder|number|expiry|code)|custom:.+)$"
                        },
                        "description": "Values to write to private temp files: password, notes, totp (the computed code), custom:<name>, card.cardholder, card.number, card.expiry or card.code. Each answers as its own path."
                    }
                },
                "required": ["id"],
                "additionalProperties": false,
            }),
            VaultTool::Create => {
                let mut properties = serde_json::Map::new();
                properties.insert("type".to_owned(), serde_json::json!({ "type": "string", "enum": ["login", "note", "card"], "description": "Item type; defaults to login." }));
                properties.insert("name".to_owned(), serde_json::json!({ "type": "string" }));
                for (key, description) in [
                    ("username", "Login username."),
                    (
                        "password_file",
                        "A path to a file holding the password, inside this session's working \
                         directory.",
                    ),
                    ("uri", "Login URI."),
                    (
                        "totp_file",
                        "A path to a file holding the TOTP seed (an otpauth:// URI or the bare \
                         base32 seed), inside this session's working directory.",
                    ),
                    (
                        "notes_file",
                        "A path to a file holding the note body, inside this session's working \
                         directory.",
                    ),
                    ("cardholder_name", "Card cardholder."),
                    (
                        "number_file",
                        "A path to a file holding the card number, inside this session's \
                         working directory.",
                    ),
                    ("exp_month", "Card expiry month."),
                    ("exp_year", "Card expiry year."),
                    (
                        "code_file",
                        "A path to a file holding the card CVV, inside this session's working \
                         directory.",
                    ),
                    ("brand", "Card brand."),
                    ("folder_id", "Folder id."),
                ] {
                    properties.insert(
                        key.to_owned(),
                        serde_json::json!({ "type": "string", "description": description }),
                    );
                }
                properties.insert("custom_fields_files".to_owned(), custom_fields_files_schema());
                properties.insert(
                    "generate".to_owned(),
                    serde_json::json!({
                        "type": "boolean",
                        "description": "Mint the password in process; the result never answers it."
                    }),
                );
                serde_json::json!({
                    "type": "object",
                    "properties": properties,
                    "required": ["name"],
                    "additionalProperties": false,
                })
            }
            VaultTool::Update => serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The item's id." },
                    "password_file": {
                        "type": "string",
                        "description": "A path to a file holding the password, inside this session's working directory."
                    },
                    "notes_file": {
                        "type": "string",
                        "description": "A path to a file holding the note body, inside this session's working directory."
                    },
                    "totp_file": {
                        "type": "string",
                        "description": "A path to a file holding the TOTP seed (an otpauth:// URI or the bare base32 seed), inside this session's working directory."
                    },
                    "number_file": {
                        "type": "string",
                        "description": "A path to a file holding the card number, inside this session's working directory."
                    },
                    "code_file": {
                        "type": "string",
                        "description": "A path to a file holding the card CVV, inside this session's working directory."
                    },
                    "custom_fields_files": custom_fields_files_schema(),
                    "generate": {
                        "type": "boolean",
                        "description": "Mint the password in process; the result never answers it."
                    },
                    "patch": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "username": { "type": "string" },
                            "uri": { "type": "string" },
                            "cardholder_name": { "type": "string" },
                            "exp_month": { "type": "string" },
                            "exp_year": { "type": "string" },
                            "brand": { "type": "string" },
                            "folder_id": { "type": "string" }
                        },
                        "additionalProperties": false,
                    }
                },
                "required": ["id"],
                "additionalProperties": false,
            }),
            VaultTool::Trash | VaultTool::Restore => serde_json::json!({
                "type": "object",
                "properties": { "id": { "type": "string", "description": "The item's id." } },
                "required": ["id"],
                "additionalProperties": false,
            }),
            VaultTool::Fill => serde_json::json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "description": "The item's id." },
                    "field": {
                        "type": "string",
                        "pattern": "^(password|notes|totp|card\\.(cardholder|number|code)|custom:.+)$",
                        "description": "The value to type: password, notes, totp (the computed code), custom:<name>, card.cardholder, card.number or card.code. A card's expiry is two values and is not a fill field."
                    },
                    "target": {
                        "type": "string",
                        "description": "A selector for the element to type into; omit for the focused element."
                    }
                },
                "required": ["item_id", "field"],
                "additionalProperties": false,
            }),
            VaultTool::AttachmentGet => serde_json::json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" },
                    "attachment_id": { "type": "string" },
                    "destination": { "type": "string", "description": "A path inside this session's working directory." }
                },
                "required": ["item_id", "attachment_id", "destination"],
                "additionalProperties": false,
            }),
            VaultTool::AttachmentPut => serde_json::json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string" },
                    "path": { "type": "string", "description": "A file inside this session's working directory." },
                    "name": { "type": "string", "description": "The attachment name; defaults to the file's own name." },
                    "replace_attachment_id": { "type": "string", "description": "The attachment to remove after the new one uploads." }
                },
                "required": ["item_id", "path"],
                "additionalProperties": false,
            }),
            VaultTool::FolderList => serde_json::json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
            VaultTool::FolderCreate => serde_json::json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
                "additionalProperties": false,
            }),
            VaultTool::FolderUpdate => serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "name": { "type": "string" }
                },
                "required": ["id", "name"],
                "additionalProperties": false,
            }),
            VaultTool::FolderDelete => serde_json::json!({
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
                "additionalProperties": false,
            }),
        }
    }

    async fn invoke(&self, tool: VaultTool, input: Value) -> HostToolOutput {
        match tool {
            VaultTool::Search => {
                let args = match parse::<SearchArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(self.facade.search(&self.slot, &args.query, args.limit, args.detail).await)
            }
            VaultTool::Get => {
                let args = match parse::<GetArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(self.facade.get(&self.slot, &args.id, &args.fields).await)
            }
            VaultTool::Create => {
                let args = match parse::<CreateInput>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(self.facade.create(&self.slot, &args).await)
            }
            VaultTool::Update => {
                let args = match parse::<UpdateArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                let files = WriteFiles {
                    password_file: args.password_file,
                    notes_file: args.notes_file,
                    totp_file: args.totp_file,
                    number_file: args.number_file,
                    code_file: args.code_file,
                    custom_fields_files: args.custom_fields_files,
                    generate: args.generate,
                };
                reply(self.facade.update(&self.slot, &args.id, &args.patch, &files).await)
            }
            VaultTool::Trash | VaultTool::Restore => {
                let args = match parse::<IdArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(match tool {
                    VaultTool::Trash => self.facade.trash(&self.slot, &args.id).await,
                    _ => self.facade.restore(&self.slot, &args.id).await,
                })
            }
            VaultTool::Fill => {
                let args = match parse::<FillArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(
                    self.facade
                        .fill(&self.slot, &args.item_id, &args.field, args.target.as_deref())
                        .await,
                )
            }
            VaultTool::AttachmentGet => {
                let args = match parse::<AttachmentGetArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(
                    self.facade
                        .attachment_get(
                            &self.slot,
                            &args.item_id,
                            &args.attachment_id,
                            &args.destination,
                        )
                        .await,
                )
            }
            VaultTool::AttachmentPut => {
                let args = match parse::<AttachmentPutArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(
                    self.facade
                        .attachment_put(
                            &self.slot,
                            &args.item_id,
                            &args.path,
                            args.name.as_deref(),
                            args.replace_attachment_id.as_deref(),
                        )
                        .await,
                )
            }
            VaultTool::FolderList => {
                // **A folder list takes no arguments**, so an unknown one is
                // refused by name rather than silently ignored.
                if let Err(output) = parse::<NoArgs>(input) {
                    return output;
                }
                reply(self.facade.folder_list(&self.slot).await)
            }
            VaultTool::FolderCreate => {
                let args = match parse::<FolderNameArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(self.facade.folder_create(&self.slot, &args.name).await)
            }
            VaultTool::FolderUpdate => {
                let args = match parse::<FolderUpdateArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(self.facade.folder_update(&self.slot, &args.id, &args.name).await)
            }
            VaultTool::FolderDelete => {
                let args = match parse::<IdArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(self.facade.folder_delete(&self.slot, &args.id).await)
            }
        }
    }

    async fn invoke_batch(&self, input: Value) -> HostToolOutput {
        let args = match parse::<BatchArgs>(input) {
            Ok(args) => args,
            Err(output) => return output,
        };
        if args.actions.is_empty() {
            return HostToolOutput::error(
                "invalid arguments: `actions` must contain at least one vault action",
            );
        }
        if args.actions.len() > MAX_BATCH_ACTIONS {
            return HostToolOutput::error(format!(
                "invalid arguments: a vault batch takes at most {MAX_BATCH_ACTIONS} actions; \
                 this one has {}",
                args.actions.len()
            ));
        }
        let mut actions = Vec::with_capacity(args.actions.len());
        for (index, raw) in args.actions.into_iter().enumerate() {
            let position = index + 1;
            let named = raw.get("tool").and_then(Value::as_str).map(str::to_owned);
            let action: BatchActionArgs = match serde_json::from_value(raw) {
                Ok(action) => action,
                Err(error) => {
                    let prefix = match named.as_deref() {
                        Some(tool) => format!("action {position} ({tool})"),
                        None => format!("action {position}"),
                    };
                    return HostToolOutput::error(format!("{prefix}: invalid arguments: {error}"));
                }
            };
            if action.tool == BATCH_TOOL {
                return HostToolOutput::error(format!(
                    "action {position} (vault__batch): a batch cannot contain another batch"
                ));
            }
            let Some(tool) = VaultTool::parse(&action.tool) else {
                return HostToolOutput::error(format!(
                    "action {position} ({}): unknown vault tool; name one of the thirteen vault \
                     tools",
                    action.tool
                ));
            };
            match parse_action(tool, action.args) {
                Ok(parsed) => actions.push(parsed),
                Err(error) => {
                    return HostToolOutput::error(format!(
                        "action {position} ({}): {error}",
                        tool.as_str()
                    ));
                }
            }
        }
        match self.facade.batch(&self.slot, actions).await {
            Ok(outcome) => reply_batch(outcome),
            Err(error) => HostToolOutput::error(error.to_string()),
        }
    }
}

impl HostToolProvider for VaultTools {
    fn tools(&self) -> Vec<HostToolSpec> {
        let mut specs: Vec<HostToolSpec> = VaultTool::ALL
            .into_iter()
            .map(|tool| HostToolSpec {
                name: tool.as_str().to_owned(),
                description: Self::describe(tool),
                input_schema: Self::schema(tool),
                deferred: true,
            })
            .collect();
        specs.push(HostToolSpec {
            name: BATCH_TOOL.to_owned(),
            description: Self::batch_description().to_owned(),
            input_schema: Self::batch_schema(),
            deferred: true,
        });
        specs
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
    ) -> BoxFuture<'a, Option<Result<HostToolOutput, String>>> {
        Box::pin(async move {
            if name == BATCH_TOOL {
                return Some(Ok(self.invoke_batch(input).await));
            }
            // A name this family does not own is not its call to answer.
            let tool = VaultTool::parse(name)?;
            Some(Ok(self.invoke(tool, input).await))
        })
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    detail: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GetArgs {
    id: String,
    #[serde(default)]
    fields: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    id: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FillArgs {
    item_id: String,
    field: String,
    #[serde(default)]
    target: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentGetArgs {
    item_id: String,
    attachment_id: String,
    destination: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentPutArgs {
    item_id: String,
    path: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    replace_attachment_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderNameArgs {
    name: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderUpdateArgs {
    id: String,
    name: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    id: String,
    #[serde(default)]
    patch: PatchInput,
    #[serde(default)]
    password_file: Option<String>,
    #[serde(default)]
    notes_file: Option<String>,
    #[serde(default)]
    totp_file: Option<String>,
    #[serde(default)]
    number_file: Option<String>,
    #[serde(default)]
    code_file: Option<String>,
    #[serde(default)]
    custom_fields_files: Option<Vec<CustomFieldFileInput>>,
    #[serde(default)]
    generate: bool,
}

impl UpdateArgs {
    fn into_action(self) -> VaultAction {
        let files = WriteFiles {
            password_file: self.password_file,
            notes_file: self.notes_file,
            totp_file: self.totp_file,
            number_file: self.number_file,
            code_file: self.code_file,
            custom_fields_files: self.custom_fields_files,
            generate: self.generate,
        };
        VaultAction::Update { id: self.id, patch: self.patch, files }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchArgs {
    /// Each action is parsed inside the loop so a malformed envelope still
    /// names its position and, when the object names one, its tool.
    actions: Vec<Value>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchActionArgs {
    tool: String,
    args: Value,
}

fn invalid_arguments(error: &serde_json::Error) -> String {
    format!("invalid arguments: {error}")
}

/// Parse one action's `args` against its own tool's closed argument struct,
/// building the action the matching single tool would build.
fn parse_action(tool: VaultTool, args: Value) -> Result<VaultAction, String> {
    let invalid = |error: serde_json::Error| invalid_arguments(&error);
    match tool {
        VaultTool::Search => {
            let args: SearchArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::Search { query: args.query, limit: args.limit, detail: args.detail })
        }
        VaultTool::Get => {
            let args: GetArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::Get { id: args.id, fields: args.fields })
        }
        VaultTool::Create => {
            let args: CreateInput = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::Create(args))
        }
        VaultTool::Update => {
            let args: UpdateArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(args.into_action())
        }
        VaultTool::Trash => {
            let args: IdArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::Trash { id: args.id })
        }
        VaultTool::Restore => {
            let args: IdArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::Restore { id: args.id })
        }
        VaultTool::Fill => {
            let args: FillArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::Fill { item_id: args.item_id, field: args.field, target: args.target })
        }
        VaultTool::AttachmentGet => {
            let args: AttachmentGetArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::AttachmentGet {
                item_id: args.item_id,
                attachment_id: args.attachment_id,
                destination: args.destination,
            })
        }
        VaultTool::AttachmentPut => {
            let args: AttachmentPutArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::AttachmentPut {
                item_id: args.item_id,
                path: args.path,
                name: args.name,
                replace_attachment_id: args.replace_attachment_id,
            })
        }
        VaultTool::FolderList => {
            let _: NoArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::FolderList)
        }
        VaultTool::FolderCreate => {
            let args: FolderNameArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::FolderCreate { name: args.name })
        }
        VaultTool::FolderUpdate => {
            let args: FolderUpdateArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::FolderUpdate { id: args.id, name: args.name })
        }
        VaultTool::FolderDelete => {
            let args: IdArgs = serde_json::from_value(args).map_err(invalid)?;
            Ok(VaultAction::FolderDelete { id: args.id })
        }
    }
}

/// The batch tool's result: every action in listed order with its own outcome
/// and result or error; `is_error` is set when any action failed, while the
/// JSON body stays the per-item list.
fn reply_batch(outcome: VaultBatchOutcome) -> HostToolOutput {
    let mut any_failed = false;
    let rows: Vec<Value> = outcome
        .results
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let mut row = serde_json::json!({
                "index": index + 1,
                "tool": item.tool.as_str(),
                "summary": item.summary,
                "outcome": if item.result.is_ok() { "applied" } else { "failed" },
            });
            match item.result {
                Ok(value) => row["result"] = value,
                Err(error) => {
                    any_failed = true;
                    row["error"] = serde_json::json!(error);
                }
            }
            row
        })
        .collect();
    match serde_json::to_string_pretty(&serde_json::json!({ "results": rows })) {
        Ok(text) => {
            let mut output = HostToolOutput::text(text);
            output.is_error = any_failed;
            output
        }
        Err(error) => HostToolOutput::error(format!("the result did not serialise: {error}")),
    }
}

/// The schema of a custom-field file route: the name and type are not
/// secrets, the value is read from `path`.
fn custom_fields_files_schema() -> Value {
    serde_json::json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "path": {
                    "type": "string",
                    "description": "A file inside this session's working directory."
                },
                "type": { "type": "string", "enum": ["text", "hidden", "boolean"] }
            },
            "required": ["name", "path"],
            "additionalProperties": false,
        }
    })
}

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, HostToolOutput> {
    serde_json::from_value(value)
        .map_err(|error| HostToolOutput::error(format!("invalid arguments: {error}")))
}

fn reply(result: Result<Value, VaultToolError>) -> HostToolOutput {
    match result {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(json) => HostToolOutput::text(json),
            Err(error) => HostToolOutput::error(format!("the result did not serialise: {error}")),
        },
        Err(error) => HostToolOutput::error(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::BatchItemOutcome;
    use crate::vault::MockVaultFacade;
    use serde_json::json;

    async fn call(tool: VaultTool, args: Value) -> (HostToolOutput, Vec<String>) {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .call(tool.as_str(), args)
            .await
            .expect("the family owns its own tool")
            .expect("the call answers");
        (output, facade.calls())
    }

    /// Every schema is closed: a field the tool does not name is refused by
    /// the CLI rather than silently ignored.
    #[test]
    fn every_tool_schema_is_closed() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            facade as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let described = family.tools();
        assert_eq!(
            described.len(),
            VaultTool::ALL.len() + 1,
            "one description per single tool plus the batch tool"
        );
        for (tool, described) in VaultTool::ALL.into_iter().zip(&described) {
            assert_eq!(described.name, tool.as_str());
            assert!(!described.description.is_empty());
            assert_eq!(
                described.input_schema["additionalProperties"],
                json!(false),
                "{} is not closed",
                tool.as_str(),
            );
        }
        let batch = described.last().expect("the batch tool");
        assert_eq!(batch.name, "vault__batch");
        assert_eq!(
            batch.input_schema["additionalProperties"],
            json!(false),
            "vault__batch is not closed"
        );
    }

    /// The tool forwards the query and returns the facade's answer.
    #[tokio::test]
    async fn search_forwards_the_query() {
        let (output, calls) = call(VaultTool::Search, json!({ "query": "bank" })).await;
        assert!(!output.is_error, "{output:?}");
        assert_eq!(calls, vec!["vault__search"]);
        let text = format!("{output:?}");
        assert!(text.contains("vault__search"), "{text}");
    }

    /// **Every uncached call is held; every description still states the
    /// card is the approval.** The hold already asks the reader; pre-asking
    /// the same call in chat buys a second approval for that call, and the
    /// caller reads only the description of the tool it is reaching for.
    #[test]
    fn every_held_description_says_the_card_is_the_approval() {
        for tool in VaultTool::ALL {
            let description = VaultTools::describe(tool);
            assert!(
                description.contains("never pre-ask the same decision in chat first"),
                "{} must say the card is the approval: {description}",
                tool.as_str(),
            );
            assert!(
                description.contains("The card is the approval for this call"),
                "{} must state what the card approves before the ban: {description}",
                tool.as_str(),
            );
        }
    }

    /// The search description says `collection` is always null, so a caller
    /// does not go looking for a field this family never fills.
    #[test]
    fn the_search_description_says_collection_is_always_null() {
        let description = VaultTools::describe(VaultTool::Search);
        assert!(description.contains("always null"), "{description}");
    }

    /// The fill tool names its item, its field and an optional selector, and
    /// its description carries the in-process rule.
    #[test]
    fn the_fill_schema_and_description_carry_the_bridge() {
        let schema = VaultTools::schema(VaultTool::Fill);
        assert!(schema["properties"].get("item_id").is_some());
        let pattern = schema["properties"]["field"]["pattern"].as_str().expect("a pattern");
        assert!(pattern.contains("custom:"), "{pattern}");
        assert!(schema["properties"].get("target").is_some(), "a selector is optional");
        assert_eq!(schema["required"], json!(["item_id", "field"]));

        let description = VaultTools::describe(VaultTool::Fill);
        assert!(description.contains("no tool result"), "{description}");
        assert!(description.contains("origin"), "{description}");
        assert!(description.contains("origin mismatch: the item's URI is X"), "{description}");
        assert!(
            description.contains("approving also adds <tab> to the item's URIs"),
            "{description}",
        );
    }

    /// The tool hands the facade the item, the field and the selector: a
    /// dropped target must fail here rather than type into the wrong element.
    #[tokio::test]
    async fn fill_forwards_its_arguments() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .call(
                "vault__fill",
                json!({ "item_id": "item-1", "field": "password", "target": "#pw" }),
            )
            .await
            .expect("the family owns the tool")
            .expect("the call answers");
        assert!(!output.is_error, "{output:?}");
        assert_eq!(
            facade.fills(),
            vec![("item-1".to_owned(), "password".to_owned(), Some("#pw".to_owned()))],
        );
    }

    /// The Get schema admits the `custom:<name>` and `totp` fields the tool
    /// promises; an enum of the fixed names would reject them before the
    /// facade could.
    #[test]
    fn the_get_schema_admits_a_custom_and_a_totp_field() {
        let schema = VaultTools::schema(VaultTool::Get);
        let pattern = schema["properties"]["fields"]["items"]["pattern"]
            .as_str()
            .expect("the fields carry a pattern");
        assert!(pattern.contains("custom:"), "the custom field is admitted: {pattern}");
        assert!(pattern.contains("totp"), "the computed code is admitted: {pattern}");
        assert!(schema["properties"]["fields"]["items"].get("enum").is_none());
        assert!(schema["properties"].get("reveal").is_none(), "the single reveal is gone");
    }

    /// The Get description names the non-secret TOTP block and the `2fa`
    /// custom-field convention, so a caller knows what the metadata answers.
    #[test]
    fn the_get_description_names_the_totp_metadata_and_factor_convention() {
        let description = VaultTools::describe(VaultTool::Get);
        assert!(description.contains("`totp` block"), "{description}");
        assert!(description.contains("issuer, account"), "{description}");
        assert!(description.contains("`2fa`"), "{description}");
        assert!(description.contains("recovery"), "{description}");
    }

    /// **The fill schema refuses what the fill cannot type.** A card's expiry
    /// is two values, so the fill's pattern must not admit it while the
    /// read's does - an admitted field only reaches a refusal the
    /// description already states.
    #[test]
    fn the_fill_schema_refuses_the_card_expiry() {
        let fill = VaultTools::schema(VaultTool::Fill);
        let fill_pattern =
            fill["properties"]["field"]["pattern"].as_str().expect("the field carries a pattern");
        assert!(!fill_pattern.contains("expiry"), "the fill admits expiry: {fill_pattern}");
        for admitted in ["password", "totp", "cardholder", "number", "code"] {
            assert!(fill_pattern.contains(admitted), "the fill admits {admitted}: {fill_pattern}");
        }
        assert!(fill_pattern.contains("card\\."), "card fields are admitted: {fill_pattern}");
        let get = VaultTools::schema(VaultTool::Get);
        let get_pattern = get["properties"]["fields"]["items"]["pattern"]
            .as_str()
            .expect("the fields carry a pattern");
        assert!(get_pattern.contains("expiry"), "the read admits expiry: {get_pattern}");
    }

    /// **The read tool carries the never-read-the-file rule**: the answer is
    /// a path, the agent hands it on, and opening it would record the secret.
    /// Behaviour an agent depends on and cannot infer, shipped as text.
    #[test]
    fn the_get_description_carries_the_never_read_rule() {
        let description = VaultTools::describe(VaultTool::Get);
        assert!(description.contains("path, never a value"), "{description}");
        assert!(description.contains("Do not open, cat or print"), "{description}");
        assert!(description.contains("recorded"), "{description}");
    }

    /// **Every secret is a file on create and update.** The schemas name the
    /// file routes and the generate flag, and no inline password, notes, seed
    /// or custom value can arrive at all.
    #[test]
    fn the_write_schemas_take_secret_files_only() {
        let create = VaultTools::schema(VaultTool::Create);
        let update = VaultTools::schema(VaultTool::Update);

        for (schema, patch) in [(&create, false), (&update, true)] {
            for field in [
                "password_file",
                "notes_file",
                "totp_file",
                "number_file",
                "code_file",
                "custom_fields_files",
                "generate",
            ] {
                assert!(schema["properties"].get(field).is_some(), "{field} is named");
            }
            assert!(schema["properties"].get("password").is_none(), "no inline password");
            assert!(schema["properties"].get("notes").is_none(), "no inline notes");
            assert!(schema["properties"].get("totp").is_none(), "no inline seed");
            assert!(schema["properties"].get("number").is_none(), "no inline card number");
            assert!(schema["properties"].get("code").is_none(), "no inline CVV");
            assert!(schema["properties"].get("custom_fields").is_none(), "no inline custom values");
            if patch {
                for field in ["password", "notes", "totp", "number", "code", "custom_fields"] {
                    assert!(
                        schema["properties"]["patch"]["properties"].get(field).is_none(),
                        "patch names no inline {field}",
                    );
                }
            }
        }
    }

    /// **A retired argument is refused by name.** `vault__get` no longer
    /// takes `reveal`; without a closed arg struct the old call parsed and
    /// silently answered metadata.
    #[tokio::test]
    async fn a_retired_argument_is_refused_by_name() {
        let (output, calls) =
            call(VaultTool::Get, json!({ "id": "item-1", "reveal": "password" })).await;
        assert!(output.is_error);
        assert!(format!("{output:?}").contains("reveal"), "{output:?}");
        assert!(calls.is_empty(), "the facade must not run for a retired argument");

        for (tool, args) in [
            (VaultTool::Search, json!({ "query": "bank", "reveal": "password" })),
            (VaultTool::Fill, json!({ "item_id": "i", "field": "password", "reveal": "x" })),
            (
                VaultTool::AttachmentGet,
                json!({ "item_id": "i", "attachment_id": "a", "destination": "d", "reveal": "x" }),
            ),
            (VaultTool::AttachmentPut, json!({ "item_id": "i", "path": "p", "reveal": "x" })),
            (VaultTool::Trash, json!({ "id": "i", "reveal": "x" })),
            // **The folder family too**, the list included: it takes no
            // arguments, so an unknown one is refused rather than ignored.
            (VaultTool::FolderList, json!({ "reveal": "x" })),
            (VaultTool::FolderCreate, json!({ "name": "f", "reveal": "x" })),
            (VaultTool::FolderUpdate, json!({ "id": "f", "name": "n", "reveal": "x" })),
        ] {
            let (output, calls) = call(tool, args).await;
            assert!(output.is_error, "{} accepts an unknown argument", tool.as_str());
            assert!(calls.is_empty(), "{} ran for an unknown argument", tool.as_str());
        }
    }

    /// An inline secret is refused before the facade runs, naming the field:
    /// silently ignoring it would record the secret and write nothing.
    #[tokio::test]
    async fn an_inline_secret_argument_is_refused() {
        let (output, calls) =
            call(VaultTool::Create, json!({ "name": "bank", "password": "hunter2" })).await;
        assert!(output.is_error);
        assert!(format!("{output:?}").contains("password"), "{output:?}");
        assert!(calls.is_empty(), "the facade must not run for an inline secret");

        let (output, calls) =
            call(VaultTool::Update, json!({ "id": "item-1", "patch": { "password": "hunter2" } }))
                .await;
        assert!(output.is_error);
        assert!(format!("{output:?}").contains("password"), "{output:?}");
        assert!(calls.is_empty());

        // The card's number and CVV are secrets too, and take the same rule.
        for (tool, args) in [
            (
                VaultTool::Create,
                json!({ "name": "card", "type": "card", "number": "4111111111111111" }),
            ),
            (VaultTool::Create, json!({ "name": "card", "type": "card", "code": "123" })),
            (VaultTool::Update, json!({ "id": "i", "patch": { "number": "4111111111111111" } })),
            (VaultTool::Update, json!({ "id": "i", "patch": { "code": "123" } })),
        ] {
            let (output, calls) = call(tool, args).await;
            assert!(output.is_error, "{} accepts an inline card secret", tool.as_str());
            assert!(calls.is_empty(), "{} ran for an inline card secret", tool.as_str());
        }
    }

    /// The write tools carry the file rule as shipped text: the secret is a
    /// path, and a shell command that creates the file is recorded.
    #[test]
    fn the_write_descriptions_carry_the_file_rule() {
        for tool in [VaultTool::Create, VaultTool::Update] {
            let description = VaultTools::describe(tool);
            assert!(description.contains("password_file"), "{description}");
            assert!(description.contains("totp_file"), "{description}");
            assert!(description.contains("custom_fields_files"), "{description}");
            assert!(description.contains("Never place a secret in an argument"), "{description}");
            assert!(description.contains("shell"), "shell arguments are recorded: {description}");
        }
    }

    /// A file-only update is the call the feature exists for, so `patch`
    /// must not be required.
    #[test]
    fn an_update_schema_does_not_require_a_patch() {
        let schema = VaultTools::schema(VaultTool::Update);
        assert_eq!(schema["required"], json!(["id"]));
    }

    /// The tool hands the facade a path, never a value: the arguments carry
    /// `password_file` and the parsed input carries no password.
    #[tokio::test]
    async fn a_create_with_a_password_file_hands_the_facade_a_path() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .call("vault__create", json!({ "name": "pinterest", "password_file": "pinterest.txt" }))
            .await
            .expect("the family owns the tool")
            .expect("the call answers");
        assert!(!output.is_error, "{output:?}");

        let creates = facade.creates();
        assert_eq!(creates.len(), 1);
        assert_eq!(creates[0].password_file.as_deref(), Some("pinterest.txt"));
        assert!(creates[0].password.is_none(), "no value crossed the call");
    }

    /// A file-only update needs no `patch` key, and each path lands in its
    /// own slot: a positional swap would put the password file in
    /// `notes_file` and vice versa, with every other test still passing.
    #[tokio::test]
    async fn a_file_only_update_keeps_each_path_in_its_own_field() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .call(
                "vault__update",
                json!({
                    "id": "item-1",
                    "password_file": "pw.txt",
                    "notes_file": "note.txt",
                }),
            )
            .await
            .expect("the family owns the tool")
            .expect("the call answers");
        assert!(!output.is_error, "{output:?}");

        assert_eq!(
            facade.update_files(),
            vec![WriteFiles {
                password_file: Some("pw.txt".to_owned()),
                notes_file: Some("note.txt".to_owned()),
                ..Default::default()
            }],
        );
    }

    /// A malformed argument fails before the facade runs.
    #[tokio::test]
    async fn a_malformed_argument_is_a_tool_error() {
        let (output, calls) = call(VaultTool::Get, json!({ "reveal": "password" })).await;
        assert!(output.is_error);
        assert!(format!("{output:?}").contains("invalid arguments"), "{output:?}");
        assert!(calls.is_empty(), "the facade must not run for a malformed call");
    }

    /// The facade's refusal is surfaced as an error with its own words.
    #[tokio::test]
    async fn a_facade_refusal_is_a_tool_error() {
        let facade = Arc::new(MockVaultFacade::new());
        facade.fail_next("the vault is locked");
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .call("vault__folder_list", json!({}))
            .await
            .expect("the family owns the tool")
            .expect("the call answers");
        assert!(output.is_error);
        assert!(format!("{output:?}").contains("the vault is locked"), "{output:?}");
    }

    /// A name the family does not own is not its call to answer, so a host
    /// composing several providers reaches the one that does.
    #[tokio::test]
    async fn an_unknown_tool_is_not_mine() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            facade as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        assert!(family.call("agents__spawn", json!({})).await.is_none());
    }

    async fn call_batch(args: Value) -> (HostToolOutput, Vec<String>) {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .call("vault__batch", args)
            .await
            .expect("the family owns the batch tool")
            .expect("the call answers");
        (output, facade.calls())
    }

    fn output_text(output: &HostToolOutput) -> String {
        let Some(crate::native::host::HostToolBlock::Text(text)) = output.blocks.first() else {
            panic!("output_text: the output does not start with a text block");
        };
        text.clone()
    }

    fn outcome(results: Vec<(VaultTool, &str, Result<Value, String>)>) -> VaultBatchOutcome {
        VaultBatchOutcome {
            results: results
                .into_iter()
                .map(|(tool, summary, result)| BatchItemOutcome {
                    tool,
                    summary: summary.to_owned(),
                    result,
                })
                .collect(),
        }
    }

    /// The batch tool is advertised beside the thirteen single tools, and
    /// the wire enum itself stays the thirteen.
    #[test]
    fn the_batch_tool_is_advertised_alongside_the_thirteen() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            facade as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let specs = family.tools();
        assert_eq!(specs.len(), 14);
        assert_eq!(specs.last().expect("the batch spec").name, "vault__batch");
        assert_eq!(VaultTool::ALL.len(), 13, "the wire enum stays the thirteen single tools");
    }

    /// The batch schema is closed, requires `actions`, bounds the list 1..=50,
    /// and every action names one of the thirteen wire tools plus its args.
    #[test]
    fn the_batch_schema_is_closed_and_bounded() {
        let schema = VaultTools::batch_schema();
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["required"], json!(["actions"]));
        let actions = &schema["properties"]["actions"];
        assert_eq!(actions["type"], "array");
        assert_eq!(actions["minItems"], 1);
        assert_eq!(actions["maxItems"], 50);
        let items = &actions["items"];
        assert_eq!(items["additionalProperties"], json!(false));
        assert_eq!(items["required"], json!(["tool", "args"]));
        let names: Vec<&str> = items["properties"]["tool"]["enum"]
            .as_array()
            .expect("the tool enum")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let expected: Vec<&str> = VaultTool::ALL.iter().map(|tool| tool.as_str()).collect();
        assert_eq!(names, expected);
        assert_eq!(items["properties"]["args"]["type"], "object");
        assert_eq!(
            items["properties"]["args"]["description"],
            "The arguments the named tool takes, validated against its own schema",
        );
    }

    /// An empty batch and a nested batch are both refused before the facade
    /// runs.
    #[tokio::test]
    async fn a_batch_refuses_nesting_and_an_empty_list() {
        let (output, calls) = call_batch(json!({ "actions": [] })).await;
        assert!(output.is_error);
        assert!(
            output_text(&output).contains("`actions` must contain at least one vault action"),
            "{}",
            output_text(&output)
        );
        assert!(calls.is_empty(), "an empty batch never reaches the facade");

        let (output, calls) = call_batch(json!({
            "actions": [{ "tool": "vault__batch", "args": { "actions": [] } }]
        }))
        .await;
        assert!(output.is_error);
        assert!(
            output_text(&output)
                .contains("action 1 (vault__batch): a batch cannot contain another batch"),
            "{}",
            output_text(&output)
        );
        assert!(calls.is_empty(), "a nested batch never reaches the facade");
    }

    /// More than fifty actions is refused before the facade runs.
    #[tokio::test]
    async fn a_batch_over_fifty_actions_is_refused() {
        let actions: Vec<Value> =
            (0..51).map(|_| json!({ "tool": "vault__folder_list", "args": {} })).collect();
        let (output, calls) = call_batch(json!({ "actions": actions })).await;
        assert!(output.is_error);
        assert!(
            output_text(&output)
                .contains("a vault batch takes at most 50 actions; this one has 51"),
            "{}",
            output_text(&output)
        );
        assert!(calls.is_empty(), "an over-long batch never reaches the facade");
    }

    /// Exactly fifty actions is the batch limit and reaches the facade.
    #[tokio::test]
    async fn a_batch_of_exactly_fifty_actions_is_accepted() {
        let actions: Vec<Value> =
            (0..50).map(|_| json!({ "tool": "vault__folder_list", "args": {} })).collect();
        let (output, calls) = call_batch(json!({ "actions": actions })).await;
        assert!(!output.is_error, "{output:?}");
        assert_eq!(calls.len(), 50, "all fifty actions reach the facade");
    }

    /// A valid multi-action batch hands every parsed action to the facade in
    /// the listed order and answers the per-item rows the card approved.
    #[tokio::test]
    async fn a_valid_batch_hands_every_action_to_the_facade_and_answers_each_row() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .call(
                "vault__batch",
                json!({
                    "actions": [
                        { "tool": "vault__update", "args": { "id": "item-1", "password_file": "pw.txt" } },
                        { "tool": "vault__get", "args": { "id": "item-1", "fields": ["password"] } },
                        { "tool": "vault__folder_list", "args": {} }
                    ]
                }),
            )
            .await
            .expect("the family owns the batch tool")
            .expect("the call answers");
        assert!(!output.is_error, "{output:?}");

        let actions = facade.batch_actions();
        assert_eq!(actions.len(), 3, "the facade received every action in order");
        match &actions[0] {
            VaultAction::Update { id, files, .. } => {
                assert_eq!(id, "item-1");
                assert_eq!(files.password_file.as_deref(), Some("pw.txt"));
            }
            other => panic!("action 1 is the update, got {}", other.tool().as_str()),
        }
        match &actions[1] {
            VaultAction::Get { id, fields } => {
                assert_eq!(id, "item-1");
                assert_eq!(fields, &["password".to_owned()]);
            }
            other => panic!("action 2 is the get, got {}", other.tool().as_str()),
        }
        assert!(matches!(&actions[2], VaultAction::FolderList));

        let body: Value = serde_json::from_str(&output_text(&output)).expect("the body is JSON");
        let results = body["results"].as_array().expect("the results list");
        assert_eq!(results.len(), 3);
        for (index, tool) in
            ["vault__update", "vault__get", "vault__folder_list"].into_iter().enumerate()
        {
            assert_eq!(results[index]["index"], index + 1, "one-based index");
            assert_eq!(results[index]["tool"], tool);
            assert_eq!(results[index]["outcome"], "applied");
            assert_eq!(results[index]["result"]["tool"], tool);
            assert!(results[index].get("error").is_none());
        }
    }

    /// One failed item marks the batch tool output as an error while the JSON
    /// body keeps every row, the failed one carrying its error text.
    #[tokio::test]
    async fn a_batch_with_a_failed_item_is_an_error_and_keeps_the_row_shape() {
        let facade = Arc::new(MockVaultFacade::new());
        facade.fail_batch_item(1, "the operation did not run: not found: gone");
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = family
            .invoke_batch(json!({
                "actions": [
                    { "tool": "vault__folder_list", "args": {} },
                    { "tool": "vault__trash", "args": { "id": "item-1" } },
                    { "tool": "vault__folder_list", "args": {} }
                ]
            }))
            .await;
        assert!(output.is_error, "a failed item makes the tool output an error");
        let body: Value = serde_json::from_str(&output_text(&output)).expect("the body is JSON");
        let results = body["results"].as_array().expect("the results list");
        assert_eq!(results.len(), 3);
        assert_eq!(results[0]["outcome"], "applied");
        assert_eq!(results[1]["index"], 2);
        assert_eq!(results[1]["tool"], "vault__trash");
        assert_eq!(results[1]["outcome"], "failed");
        assert_eq!(results[1]["error"], "the operation did not run: not found: gone");
        assert!(results[1].get("result").is_none());
        assert_eq!(results[2]["index"], 3);
        assert_eq!(results[2]["outcome"], "applied");
    }

    /// An unknown tool name is refused naming its 1-based position.
    #[tokio::test]
    async fn an_unknown_tool_in_a_batch_is_refused_naming_its_index() {
        let (output, calls) = call_batch(json!({
            "actions": [
                { "tool": "vault__folder_list", "args": {} },
                { "tool": "vault__hard_delete", "args": { "id": "x" } }
            ]
        }))
        .await;
        assert!(output.is_error);
        let text = output_text(&output);
        assert!(text.contains("action 2 (vault__hard_delete): unknown vault tool"), "{text}");
        assert!(calls.is_empty(), "an unknown tool never reaches the facade");
    }

    /// **A malformed action envelope names its position and tool too.** A
    /// missing `args` or a missing `tool` is refused by the envelope parse
    /// before any per-tool parse, and still names the action the agent must
    /// fix; the facade never runs.
    #[tokio::test]
    async fn an_invalid_action_envelope_names_its_position_and_tool() {
        let (output, calls) = call_batch(json!({
            "actions": [
                { "tool": "vault__folder_list", "args": {} },
                { "tool": "vault__folder_list" }
            ]
        }))
        .await;
        assert!(output.is_error);
        let text = output_text(&output);
        assert!(text.contains("action 2 (vault__folder_list)"), "{text}");
        assert!(text.contains("invalid arguments"), "{text}");
        assert!(calls.is_empty(), "a malformed envelope never reaches the facade");

        let (output, calls) =
            call_batch(json!({ "actions": [ { "args": { "query": "a" } } ] })).await;
        assert!(output.is_error);
        let text = output_text(&output);
        assert!(text.contains("action 1"), "{text}");
        assert!(text.contains("invalid arguments"), "{text}");
        assert!(calls.is_empty(), "an envelope with no tool never reaches the facade");
    }

    /// A malformed action refuses the whole batch naming its position and
    /// tool, and the facade never runs.
    #[tokio::test]
    async fn an_invalid_action_refuses_the_whole_batch_naming_its_index_and_tool() {
        let (output, calls) = call_batch(json!({
            "actions": [
                { "tool": "vault__folder_list", "args": {} },
                { "tool": "vault__update", "args": { "id": "item-1", "patch": { "unknown": "x" } } }
            ]
        }))
        .await;
        assert!(output.is_error);
        let text = output_text(&output);
        assert!(text.contains("action 2 (vault__update): invalid arguments:"), "{text}");
        assert!(
            calls.is_empty(),
            "an invalid action refuses the whole batch before the facade runs"
        );
    }

    /// An inline secret inside a batch action is refused by the same closed
    /// argument parser the single tools use, naming the action and field.
    #[tokio::test]
    async fn an_inline_secret_argument_inside_a_batch_is_refused() {
        let (output, calls) = call_batch(json!({
            "actions": [{
                "tool": "vault__create",
                "args": { "name": "bank", "password": "hunter2" }
            }]
        }))
        .await;
        assert!(output.is_error);
        let text = output_text(&output);
        assert!(text.contains("action 1 (vault__create): invalid arguments:"), "{text}");
        assert!(text.contains("password"), "{text}");
        assert!(calls.is_empty(), "the facade never runs for an inline secret in a batch");
    }

    /// A failed item marks the whole tool output as an error, while the body
    /// stays the per-item results JSON.
    #[test]
    fn a_batch_output_is_an_error_when_any_action_failed() {
        let output = reply_batch(outcome(vec![
            (VaultTool::FolderList, "list folders", Ok(json!({ "folders": [] }))),
            (
                VaultTool::Trash,
                "move 'bank' to the trash",
                Err("the operation did not run: not found: gone".to_owned()),
            ),
        ]));
        assert!(output.is_error, "a failed item makes the tool output an error");
        let body: Value = serde_json::from_str(&output_text(&output)).expect("the body is JSON");
        let results = body["results"].as_array().expect("the results list");
        assert_eq!(results[0]["outcome"], "applied");
        assert!(results[0].get("result").is_some());
        assert!(results[0].get("error").is_none());
        assert_eq!(results[1]["outcome"], "failed");
        assert_eq!(results[1]["index"], 2);
        assert_eq!(results[1]["tool"], "vault__trash");
        assert_eq!(results[1]["summary"], "move 'bank' to the trash");
        assert_eq!(results[1]["error"], "the operation did not run: not found: gone");
        assert!(results[1].get("result").is_none());
    }

    /// All applied: the output is not an error and the body is still the
    /// per-item results JSON.
    #[test]
    fn a_batch_output_is_not_an_error_when_all_succeeded() {
        let output = reply_batch(outcome(vec![
            (VaultTool::FolderList, "list folders", Ok(json!({ "folders": [] }))),
            (
                VaultTool::FolderCreate,
                "create folder 'bank'",
                Ok(json!({ "id": "f-1", "name": "bank" })),
            ),
        ]));
        assert!(!output.is_error, "every item applied is a successful call");
        let body: Value = serde_json::from_str(&output_text(&output)).expect("the body is JSON");
        let results = body["results"].as_array().expect("the results list");
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|row| row["outcome"] == "applied"));
    }

    /// The result keeps the agent's listed order and numbers each entry from
    /// one.
    #[test]
    fn the_batch_result_keeps_the_listed_order() {
        let output = reply_batch(outcome(vec![
            (VaultTool::Create, "create a login 'one'", Ok(json!({ "n": 1 }))),
            (VaultTool::Search, "search for 'two'", Ok(json!({ "n": 2 }))),
            (VaultTool::FolderList, "list folders", Ok(json!({ "n": 3 }))),
        ]));
        let body: Value = serde_json::from_str(&output_text(&output)).expect("the body is JSON");
        let results = body["results"].as_array().expect("the results list");
        assert_eq!(results.len(), 3);
        for (index, (tool, summary)) in [
            (VaultTool::Create, "create a login 'one'"),
            (VaultTool::Search, "search for 'two'"),
            (VaultTool::FolderList, "list folders"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(results[index]["index"], index + 1);
            assert_eq!(results[index]["tool"], tool.as_str());
            assert_eq!(results[index]["summary"], summary);
            assert_eq!(results[index]["outcome"], "applied");
            assert_eq!(results[index]["result"]["n"], index + 1);
        }
    }

    /// The batch description says the card is the approval and carries the
    /// order, partial-failure, file-only and 50-action rules.
    #[test]
    fn the_batch_description_says_the_card_is_the_approval() {
        let description = VaultTools::batch_description();
        assert!(description.contains("the card is the approval for this call"), "{description}");
        assert!(
            description.contains("never pre-ask the same decision in chat first"),
            "{description}"
        );
        assert!(description.contains("At most 50 actions"), "{description}");
        assert!(description.contains("attempted in the listed order"), "{description}");
        assert!(description.contains("applied or failed"), "{description}");
        assert!(description.contains("never place a secret in an argument"), "{description}");
        assert!(description.contains("525 MiB"), "the aggregate attachment cap: {description}");
        assert!(description.contains("`is_error` is true when any action failed"), "{description}");
        assert!(description.contains("partial application"), "{description}");
        assert!(description.contains("inside each action's `args`"), "{description}");
        assert!(
            description.contains("Approving a locked card unlocks the shared session and runs"),
            "{description}"
        );
        assert!(
            description.contains("a second vault_batch_ask_pending card under a fresh id"),
            "{description}"
        );
        assert!(
            description.contains(
                "the reveal destination moved; approving runs the batch at the new destination"
            ),
            "{description}"
        );
        assert!(
            description.contains(
                "respond_vault_ask { key, id, answer } addressed to that new id (not the original batch id)"
            ),
            "{description}"
        );
        assert!(
            description.contains("including a lock during or after the post-unlock refill"),
            "{description}"
        );
        assert!(
            description.contains("the get runs only after the confirmation card is approved"),
            "{description}"
        );
        assert!(
            description.contains("when no destination changed there is no second card"),
            "{description}"
        );
        assert!(description.contains("Its rows carry the refreshed destinations"), "{description}");
        assert!(description.contains("the card parks on an unlocked session"), "{description}");
        assert!(description.contains("parks no confirmation card"), "{description}");
        assert!(
            description
                .contains("the vault locked while the card waited; unlock it again to retry"),
            "{description}"
        );
        assert!(
            description.contains("the reveal destination moved again; nothing ran"),
            "{description}"
        );
        assert!(
            description.contains(
                "A decline or send-back at the confirmation card runs nothing (the whole batch is audited not run)"
            ),
            "{description}"
        );
        assert!(
            description.contains(
                "re-parks from the as-parked rows with the confirmed destinations, never the names or summaries the unlock refilled"
            ),
            "{description}"
        );
        assert!(description.contains("fails the batch with the Locked error"), "{description}");
        assert!(description.contains("before any action runs"), "{description}");
        assert!(description.contains("settles the spent card as approved"), "{description}");
        assert!(description.contains("SESSION_CHANGED"), "{description}");
        assert!(
            description.contains("the result rows' summary carries the refilled summary"),
            "{description}"
        );
        assert!(
            description.contains("audit lines record the decrypted item name in item_name"),
            "{description}"
        );
        assert!(
            description.contains("draws the id in place of the decrypted name"),
            "{description}"
        );
        assert!(
            description.contains("a create or folder-create row draws the caller-supplied name"),
            "{description}"
        );
        assert!(description.contains("a search row its query"), "{description}");
        assert!(description.contains("fill returns {filled, field}"), "{description}");
        assert!(!description.contains("unlocks only"), "{description}");
        assert!(!description.contains("draws the id only"), "{description}");
    }

    /// Every single tool's description points at `vault__batch`.
    #[test]
    fn every_single_description_points_to_the_batch_tool() {
        for tool in VaultTool::ALL {
            let description = VaultTools::describe(tool);
            assert!(
                description.contains(
                    "To submit several vault actions under one approval, use vault__batch."
                ),
                "{} must point to vault__batch: {description}",
                tool.as_str(),
            );
        }
    }

    /// The search schema admits the optional `detail` flag, defaults it off,
    /// and keeps the closed schema; the provider's emitted specs carry that
    /// schema's detail property and the description sentences, so the host
    /// advertises exactly what the family describes.
    #[test]
    fn the_search_schema_admits_the_detail_flag_and_the_emitted_specs_carry_it() {
        let schema = VaultTools::schema(VaultTool::Search);
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["required"], json!(["query"]));
        assert_eq!(schema["properties"]["detail"]["type"], json!("boolean"));
        assert!(
            schema["properties"]["detail"]["description"]
                .as_str()
                .expect("a description")
                .contains("Default false"),
            "{schema}",
        );
        assert_eq!(schema["properties"]["query"]["type"], json!("string"));
        assert_eq!(schema["properties"]["limit"]["type"], json!("integer"));
        assert!(
            schema["properties"]["detail"].get("default").is_none(),
            "the default is documented, not a schema keyword: {schema}",
        );

        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            facade as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let specs = family.tools();
        let search = specs
            .iter()
            .find(|spec| spec.name == "vault__search")
            .expect("the search spec is advertised");
        assert_eq!(search.input_schema["properties"]["detail"]["type"], json!("boolean"));
        assert!(search.input_schema["properties"].get("detail").is_some());
        let detail_description = search.input_schema["properties"]["detail"]["description"]
            .as_str()
            .expect("the detail property carries its description");
        assert!(
            detail_description.contains("carries the vault__get metadata keys"),
            "{detail_description}",
        );
        assert!(!detail_description.contains("metadata object"), "{detail_description}");
        for sentence in [
            "Returns metadata only: {items: [",
            "TOTP seeds are decrypted only to read the non-secret otpauth parameters and are \
             never returned.",
            "effective limit (default 20, clamped 1 to 100)",
            "a changed vault fingerprint (any item or folder change)",
            "The call is held unless this seat's identical read is already approved while the \
             vault stays unlocked",
        ] {
            assert!(
                search.description.contains(sentence),
                "missing {sentence:?}: {}",
                search.description
            );
        }
        let get = specs
            .iter()
            .find(|spec| spec.name == "vault__get")
            .expect("the get spec is advertised");
        assert!(get.description.contains("changed item revision or deleted state"));
        let batch = specs
            .iter()
            .find(|spec| spec.name == "vault__batch")
            .expect("the batch spec is advertised");
        assert!(batch.description.contains("An approved carded batch lists every action"));
    }

    /// The search tool forwards `detail` through the single and batch parse and
    /// defaults it false when omitted.
    #[tokio::test]
    async fn search_forwards_detail_and_defaults_it_false() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            Arc::clone(&facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        family
            .call("vault__search", json!({ "query": "bank" }))
            .await
            .expect("the family owns the tool")
            .expect("the call answers");
        family
            .call("vault__search", json!({ "query": "bank", "limit": 7, "detail": true }))
            .await
            .expect("the family owns the tool")
            .expect("the call answers");
        assert_eq!(
            facade.search_details(),
            vec![("bank".to_owned(), None, false), ("bank".to_owned(), Some(7), true),],
            "detail is forwarded and defaults false",
        );

        let batch_facade = Arc::new(MockVaultFacade::new());
        let batch_family = VaultTools::new(
            Arc::clone(&batch_facade) as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let output = batch_family
            .call(
                "vault__batch",
                json!({
                    "actions": [
                        { "tool": "vault__search", "args": { "query": "bank", "detail": true } },
                        { "tool": "vault__search", "args": { "query": "mail" } }
                    ]
                }),
            )
            .await
            .expect("the family owns the batch tool")
            .expect("the call answers");
        assert!(!output.is_error, "{output:?}");
        let actions = batch_facade.batch_actions();
        match actions.first() {
            Some(VaultAction::Search { query, limit, detail }) => {
                assert_eq!(query, "bank");
                assert_eq!(*limit, None);
                assert!(*detail, "the batch parse forwards detail");
            }
            other => {
                panic!("action 1 is a search, got {:?}", other.map(|action| action.tool().as_str()))
            }
        }
        match actions.get(1) {
            Some(VaultAction::Search { query, detail, .. }) => {
                assert_eq!(query, "mail");
                assert!(!*detail, "the batch parse defaults detail false");
            }
            other => {
                panic!("action 2 is a search, got {:?}", other.map(|action| action.tool().as_str()))
            }
        }
    }

    /// The read descriptions name cached repeats and the search description
    /// documents `detail`; every write says it is never cached; the batch names
    /// its cardless and carded rules.
    #[test]
    fn the_descriptions_name_cached_repeats_and_search_detail() {
        let reads = [
            (
                VaultTool::Search,
                "A repeat search with the same normalized query (trimmed, lowercased), \
                 effective limit (default 20, clamped 1 to 100) and detail flag by the same \
                 seat while the vault stays unlocked needs no card (it is audited `cached`); \
                 any vault mutation, a changed vault fingerprint (any item or folder change), \
                 or a vault lock re-approves it.",
            ),
            (
                VaultTool::Get,
                "A repeat metadata read, or a repeat of the same field for the same item, by \
                 the same seat while the vault stays unlocked needs no card (audited `cached`); \
                 a write to the item, a changed item revision or deleted state, or a vault \
                 lock re-approves it.",
            ),
            (
                VaultTool::Fill,
                "A repeat fill of the same item, field and tab origin by the same seat while \
                 the vault stays unlocked needs no card (audited `cached`); a write to the \
                 item, a changed item revision or deleted state, a different tab origin, or a \
                 vault lock re-approves it.",
            ),
            (
                VaultTool::AttachmentGet,
                "A repeat download of the same item, attachment and destination by the same \
                 seat while the vault stays unlocked needs no card (audited `cached`); a write \
                 to the item, a changed item revision or deleted state, a different \
                 destination, or a vault lock re-approves it.",
            ),
            (
                VaultTool::FolderList,
                "A repeat folder list by the same seat while the vault's folders are unchanged \
                 and the vault stays unlocked needs no card (audited `cached`); a folder write, \
                 a changed folder fingerprint, or a vault lock re-approves it.",
            ),
        ];
        for (tool, sentence) in reads {
            let description = VaultTools::describe(tool);
            assert!(
                description.contains(sentence),
                "{} must name its cached repeat: {description}",
                tool.as_str(),
            );
            assert!(
                description.contains(
                    "The call is held unless this seat's identical read is already approved \
                     while the vault stays unlocked"
                ),
                "{} must qualify the held sentence: {description}",
                tool.as_str(),
            );
            assert!(
                !description.contains("The call is held;"),
                "{} keeps the unqualified held sentence: {description}",
                tool.as_str(),
            );
        }
        let search = VaultTools::describe(VaultTool::Search);
        assert!(search.contains("Returns metadata only: {items: ["), "{search}");
        assert!(
            search.contains(
                "TOTP seeds are decrypted only to read the non-secret otpauth parameters and \
                 are never returned."
            ),
            "{search}",
        );
        assert!(!search.contains("the seed is never returned"), "{search}");
        assert!(!search.contains("`detail` parses it"), "{search}");
        assert!(search.contains("Pass `detail: true`"), "{search}");
        assert!(
            search.contains("to add the vault__get metadata keys (type, folder_id"),
            "{search}",
        );
        assert!(!search.contains("metadata object"), "{search}");
        assert!(search.contains("never a secret value"), "{search}");
        assert!(
            search.contains(
                "(type, folder_id, collection_ids, favorite, revision_date, deleted_date, \
                 attachments, card_brand, totp, factor, custom_fields"
            ),
            "the detail keys list stays: {search}",
        );
        assert!(search.contains("default false returns the seven-key rows above"), "{search}");

        let get = VaultTools::describe(VaultTool::Get);
        assert!(
            get.contains(
                "Approving a get with `fields` also records the metadata approval, and a \
                 repeat of any previously approved field is skipped on the card (single calls \
                 only; batch rows keep the full field list)."
            ),
            "{get}",
        );
        let fill = VaultTools::describe(VaultTool::Fill);
        assert!(
            fill.contains(
                "The fill is keyed by item, field and the tab origin the card names (the \
                 target selector is not part of the key); a tab whose origin moved away from \
                 the origin the card named refuses without typing and remembers nothing: `the \
                 tab's origin changed; nothing was typed` when the card was a mismatch card or \
                 the tab moved to another of the item's origins, and `the tab is on X but the \
                 item's URI is Y; nothing was typed` (or the item's no-URI refusal) when a \
                 matched or locked card's tab moved to an origin outside the item's URIs."
            ),
            "{fill}",
        );
        let attachment = VaultTools::describe(VaultTool::AttachmentGet);
        assert!(
            attachment.contains(
                "The destination key is the caller's spelling together with the resolved \
                 destination path the card draws, so two spellings of the same path are \
                 distinct keys and a changed resolved path re-approves it."
            ),
            "{attachment}",
        );

        for tool in [
            VaultTool::Create,
            VaultTool::Update,
            VaultTool::Trash,
            VaultTool::Restore,
            VaultTool::AttachmentPut,
            VaultTool::FolderCreate,
            VaultTool::FolderUpdate,
            VaultTool::FolderDelete,
        ] {
            let description = VaultTools::describe(tool);
            assert!(
                description.contains("A write is never cached; every valid call parks a card."),
                "{} must say a write is never cached: {description}",
                tool.as_str(),
            );
            assert!(
                !description.contains("every call parks a card"),
                "{} keeps the unqualified write sentence: {description}",
                tool.as_str(),
            );
        }
        let batch = VaultTools::batch_description();
        assert!(
            batch.contains(
                "A batch whose every action is an already-cached read by the same seat while \
                 the vault stays unlocked runs with no card (audited `cached`). An approved \
                 carded batch lists every action and audits every row `approve`, caching each \
                 read action that ran and succeeded under the lock generation captured at its \
                 prepare and never a write; a card whose wait crossed a lock runs its reads but \
                 seeds nothing; a decline or send-back runs nothing, caches nothing and audits \
                 its rows `decline` or `send_back` with result `not run`."
            ),
            "{batch}",
        );
        assert!(
            !batch.contains("a carded batch lists every action"),
            "the unqualified carded-batch sentence is gone: {batch}",
        );
        assert!(
            batch.contains(
                "one approval card lists every action in the order given (or no card when \
                 every action is an already-cached read by the same seat while the vault \
                 stays unlocked)"
            ),
            "{batch}",
        );
        assert!(
            batch.contains(
                "The call is held unless every action is an already-cached read by the same \
                 seat while the vault stays unlocked"
            ),
            "{batch}",
        );
        assert!(
            batch.contains(
                "An unlocked fill row whose tab origin is outside the item's URIs (or an item \
                 with no URI) still parks the batch card"
            ),
            "{batch}",
        );
    }
}
