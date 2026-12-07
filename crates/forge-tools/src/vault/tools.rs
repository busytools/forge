//! The vault family's MCP tools (`mcp__forge__vault__*`).
//!
//! Thirteen tools, every one held for the reader's approval: the blocked
//! handler parks a `VaultDraft` in the family's registry, the dock draws it,
//! and no operation runs in the vault unless the answer approved it. The card
//! never carries a secret value, and neither does a result: a read answers
//! with the path of a private temp file, and a fill types the value into the
//! page without it ever crossing the call.
//!
//! The family describes itself through `forge_mcp::ToolProvider`, so the
//! host registers it without this crate depending on the CLI subprocess
//! crate: the names, descriptions and schemas here are what the host
//! advertises, unchanged from when the host owned them.

use std::sync::Arc;

use forge_mcp::{ProviderFuture, ToolOutput, ToolProvider, ToolSpec};
use forge_primitives::SessionSlot;
use forge_primitives::vault::VaultTool;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::vault::facade::{
    CreateInput, CustomFieldFileInput, PatchInput, VaultFacade, VaultToolError, WriteFiles,
};

/// The vault family, bound to the session whose dock answers its calls.
pub struct VaultTools {
    facade: Arc<dyn VaultFacade>,
    slot: SessionSlot,
}

impl VaultTools {
    pub fn new(facade: Arc<dyn VaultFacade>, slot: SessionSlot) -> Self {
        Self { facade, slot }
    }

    fn describe(tool: VaultTool) -> &'static str {
        match tool {
            VaultTool::Search => {
                "Search the vault by item name, username or URI, case-insensitively. Returns \
                 metadata only: {items: [{id, name, username, uris, folder, collection, \
                 updated_at}]}. The `collection` field is always null: this family does not \
                 read collections. Passwords, notes, TOTP seeds, card numbers and CVVs are \
                 never decrypted by a search. The call is held for the reader's approval, and \
                 the card shows the query and the hit count. The card is the approval for this \
                 call, so never pre-ask the same decision in chat first."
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
                 revealing and retyping. The call is held; the card names the item, the \
                 fields and the destination. The card is the approval for this call, so never \
                 pre-ask the same decision in chat first."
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
                 is being created and masks every secret value. The card is the approval for this \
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
                 card names the item and a masked diff, never the values. The card is the \
                 approval for this call, so never pre-ask the same decision in chat first."
            }
            VaultTool::Trash => {
                "Move one item to the trash (a soft delete). The call is held; the card names \
                 the item. Use vault__restore to bring it back. The card is the approval for this \
                 call, so never pre-ask the same decision in chat first."
            }
            VaultTool::Restore => {
                "Restore one item from the trash. The call is held; the card names the item. \
                 The card is the approval for this call, so never pre-ask the same decision \
                 in chat first."
            }
            VaultTool::Fill => {
                "Type one of an item's values into the page the session's browser has open - \
                 the focused element, or `target`'s selector - in process. **The value crosses \
                 no tool result and no model context**, so a login is one card instead of a \
                 reveal and a retype. `field` takes password, notes, totp (the computed code), \
                 custom:<name>, card.cardholder, card.number or card.code; a card's expiry is \
                 two values and is not a fill field. Refused when the tab's origin differs \
                 from the item's URI, naming both. The call is held; the card names the item, \
                 the field and the origin. The card is the approval for this call, so never \
                 pre-ask the same decision in chat first."
            }
            VaultTool::AttachmentGet => {
                "Download and decrypt one attachment to `destination`, which must resolve \
                 inside this session's working directory. Returns {path, size, sha256}; the \
                 file is written mode 0600. The call is held; the card names the item, the \
                 attachment and its size. The card is the approval for this call, so never \
                 pre-ask the same decision in chat first."
            }
            VaultTool::AttachmentPut => {
                "Upload one file from `path`, which must resolve inside this session's working \
                 directory. Pass `replace_attachment_id` to replace an existing attachment as \
                 one held intent naming both files; the delete is never a separate tool. \
                 Returns {id, name, size, sha256, replaced}; `replaced` is the removed \
                 attachment's id, null when none was replaced. The card names the file, its \
                 size and whether it replaces an attachment. The card is the approval for this \
                 call, so never pre-ask the same decision in chat first."
            }
            VaultTool::FolderList => {
                "List the vault's folders as {folders: [{id, name}]}. The call is held. The \
                 card is the approval for this call, so never pre-ask the same decision in \
                 chat first."
            }
            VaultTool::FolderCreate => {
                "Create a folder. The call is held; the card names the folder. The card is \
                 the approval for this call, so never pre-ask the same decision in chat first."
            }
            VaultTool::FolderUpdate => {
                "Rename a folder. The call is held; the card names the folder by its id and \
                 the new name. The card is the approval for this call, so never pre-ask the \
                 same decision in chat first."
            }
            VaultTool::FolderDelete => {
                "Delete a folder permanently. Its items are not deleted; they move to No \
                 Folder. The call is held; the card says so plainly. The card is the \
                 approval for this call, so never pre-ask the same decision in chat first."
            }
        }
    }

    fn schema(tool: VaultTool) -> Value {
        match tool {
            VaultTool::Search => serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Text to match against item name, username or URI." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Maximum rows to return; defaults to 20." }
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

    async fn invoke(&self, tool: VaultTool, input: Value) -> ToolOutput {
        match tool {
            VaultTool::Search => {
                let args = match parse::<SearchArgs>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(self.facade.search(&self.slot, &args.query, args.limit).await)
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
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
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
                let args = match parse::<Args>(input) {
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
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct NoArgs {}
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
}

impl ToolProvider for VaultTools {
    fn tools(&self) -> Vec<ToolSpec> {
        VaultTool::ALL
            .into_iter()
            .map(|tool| ToolSpec {
                name: tool.as_str().to_owned(),
                description: Self::describe(tool).to_owned(),
                schema: Self::schema(tool),
            })
            .collect()
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
    ) -> ProviderFuture<'a, Option<Result<ToolOutput, String>>> {
        Box::pin(async move {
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

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, ToolOutput> {
    serde_json::from_value(value)
        .map_err(|error| ToolOutput::error(format!("invalid arguments: {error}")))
}

fn reply(result: Result<Value, VaultToolError>) -> ToolOutput {
    match result {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(json) => ToolOutput::text(json),
            Err(error) => ToolOutput::error(format!("the result did not serialise: {error}")),
        },
        Err(error) => ToolOutput::error(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::MockVaultFacade;
    use serde_json::json;

    async fn call(tool: VaultTool, args: Value) -> (ToolOutput, Vec<String>) {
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
        assert_eq!(described.len(), VaultTool::ALL.len(), "one description per tool");
        for (tool, described) in VaultTool::ALL.into_iter().zip(described) {
            assert_eq!(described.name, tool.as_str());
            assert!(!described.description.is_empty());
            assert_eq!(
                described.schema["additionalProperties"],
                json!(false),
                "{} is not closed",
                tool.as_str(),
            );
        }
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

    /// **Every vault call is held, so every description says the card is
    /// the approval.** The hold already asks the reader; pre-asking the
    /// same call in chat buys a second approval for that call, and the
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

    /// The family registers every tool when the host asks what it offers.
    #[test]
    fn every_tool_registers() {
        let facade = Arc::new(MockVaultFacade::new());
        let family = VaultTools::new(
            facade as Arc<dyn VaultFacade>,
            SessionSlot::orchestrator("Default", "forge"),
        );
        let names: Vec<String> = family.tools().into_iter().map(|tool| tool.name).collect();
        for tool in VaultTool::ALL {
            assert!(names.contains(&tool.as_str().to_owned()), "{} missing", tool.as_str());
        }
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
}
