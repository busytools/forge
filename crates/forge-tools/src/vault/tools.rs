//! The vault family's MCP tools (`mcp__forge__vault__*`).
//!
//! Thirteen tools, every one held for the reader's approval: the blocked
//! handler parks a `VaultDraft` in the family's registry, the dock draws it,
//! and no operation runs in the vault unless the answer approved it. The card
//! never carries a secret value; a reveal happens only after approval and
//! travels in the tool result.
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

use crate::vault::facade::{CreateInput, PatchInput, VaultFacade, VaultToolError};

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
                 updated_at}]}. Passwords, notes, TOTP seeds and card numbers are never \
                 decrypted by a search. The call is held for the reader's approval, and the \
                 card shows the query and the hit count."
            }
            VaultTool::Get => {
                "Read one vault item. By default returns metadata only: id, name, type, \
                 username, uris, folder_id, card brand, attachments and dates. Pass `fields` to \
                 write one or more selected values to private temp files and answer their \
                 paths: password, notes, custom:<name>, card.cardholder, card.number, \
                 card.expiry (JSON: expMonth and expYear) and card.code, plus totp (the \
                 computed code; the seed itself is never revealed). \
                 **The answer is a path, never a value. Hand the path to the program that \
                 needs the secret. Do not open, cat or print the file yourself - anything you \
                 read enters this conversation and is recorded.** The files sit in a private \
                 per-process temp directory; the next read replaces them and the vault's lock \
                 removes them. When a page needs the value typed, use vault__fill instead of \
                 revealing and retyping. The call is held; the card names the item, the \
                 fields and the destination."
            }
            VaultTool::Create => {
                "Create a login, secure note or card. `type` defaults to login. A login sets \
                 username, password, uri and totp (an otpauth:// URI or the bare base32 seed); \
                 a card sets cardholder_name, number, exp_month, exp_year, code and optionally \
                 brand; a note uses notes. Pass `custom_fields` as [{name, value, type?}] with \
                 type text, hidden or boolean. Pass `password_file` or `notes_file` instead of \
                 the inline value to read it from a file inside this session's working \
                 directory, so the secret never crosses this call. The call is held; the card \
                 says what is being created and masks every secret value."
            }
            VaultTool::Update => {
                "Change fields on one item. `patch` accepts name, username, password, uri, \
                 totp, notes, cardholder_name, number, exp_month, exp_year, code, brand, \
                 folder_id and custom_fields; only the fields present are changed. Pass \
                 `password_file` or `notes_file` at the top level instead of the inline value \
                 to read it from a file inside this session's working directory, so the secret \
                 never crosses this call. The call is held; the card names the item and a \
                 masked diff, never the values."
            }
            VaultTool::Trash => {
                "Move one item to the trash (a soft delete). The call is held; the card names \
                 the item. Use vault__restore to bring it back."
            }
            VaultTool::Restore => {
                "Restore one item from the trash. The call is held; the card names the item."
            }
            VaultTool::AttachmentGet => {
                "Download and decrypt one attachment to `destination`, which must resolve \
                 inside this session's working directory. Returns {path, size, sha256}; the \
                 file is written mode 0600. The call is held; the card names the item, the \
                 attachment and its size."
            }
            VaultTool::AttachmentPut => {
                "Upload one file from `path`, which must resolve inside this session's working \
                 directory. Pass `replace_attachment_id` to replace an existing attachment as \
                 one held intent naming both files; the delete is never a separate tool. \
                 Returns {id, name, size, sha256}. The card names the file, its size and \
                 whether it replaces an attachment."
            }
            VaultTool::FolderList => {
                "List the vault's folders as {folders: [{id, name}]}. The call is held."
            }
            VaultTool::FolderCreate => {
                "Create a folder. The call is held; the card names the folder."
            }
            VaultTool::FolderUpdate => {
                "Rename a folder. The call is held; the card names the folder and the new name."
            }
            VaultTool::FolderDelete => {
                "Delete a folder permanently. Its items are not deleted; they move to No \
                 Folder. The call is held; the card says so plainly."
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
                    ("password", "Login password."),
                    (
                        "password_file",
                        "A path to a file holding the password, inside this session's working \
                         directory. Mutually exclusive with password.",
                    ),
                    ("uri", "Login URI."),
                    ("totp", "Login TOTP seed: an otpauth:// URI or the bare base32 seed."),
                    ("notes", "Notes for any type."),
                    (
                        "notes_file",
                        "A path to a file holding the note body, inside this session's working \
                         directory. Mutually exclusive with notes.",
                    ),
                    ("cardholder_name", "Card cardholder."),
                    ("number", "Card number."),
                    ("exp_month", "Card expiry month."),
                    ("exp_year", "Card expiry year."),
                    ("code", "Card CVV."),
                    ("brand", "Card brand."),
                    ("folder_id", "Folder id."),
                ] {
                    properties.insert(
                        key.to_owned(),
                        serde_json::json!({ "type": "string", "description": description }),
                    );
                }
                properties.insert(
                    "custom_fields".to_owned(),
                    serde_json::json!({
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "value": { "type": "string" },
                                "type": { "type": "string", "enum": ["text", "hidden", "boolean"] }
                            },
                            "required": ["name", "value"],
                            "additionalProperties": false,
                        }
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
                        "description": "A path to a file holding the password, inside this session's working directory. Mutually exclusive with patch.password."
                    },
                    "notes_file": {
                        "type": "string",
                        "description": "A path to a file holding the note body, inside this session's working directory. Mutually exclusive with patch.notes."
                    },
                    "patch": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "username": { "type": "string" },
                            "password": { "type": "string" },
                            "uri": { "type": "string" },
                            "totp": { "type": "string" },
                            "notes": { "type": "string" },
                            "cardholder_name": { "type": "string" },
                            "number": { "type": "string" },
                            "exp_month": { "type": "string" },
                            "exp_year": { "type": "string" },
                            "code": { "type": "string" },
                            "brand": { "type": "string" },
                            "folder_id": { "type": "string" },
                            "custom_fields": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "name": { "type": "string" },
                                        "value": { "type": "string" },
                                        "type": { "type": "string", "enum": ["text", "hidden", "boolean"] }
                                    },
                                    "required": ["name", "value"],
                                    "additionalProperties": false,
                                }
                            }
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
                struct Args {
                    id: String,
                    #[serde(default)]
                    patch: PatchInput,
                    #[serde(default)]
                    password_file: Option<String>,
                    #[serde(default)]
                    notes_file: Option<String>,
                }
                let args = match parse::<Args>(input) {
                    Ok(args) => args,
                    Err(output) => return output,
                };
                reply(
                    self.facade
                        .update(
                            &self.slot,
                            &args.id,
                            &args.patch,
                            args.password_file.as_deref(),
                            args.notes_file.as_deref(),
                        )
                        .await,
                )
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
            VaultTool::FolderList => reply(self.facade.folder_list(&self.slot).await),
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
struct SearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
struct GetArgs {
    id: String,
    #[serde(default)]
    fields: Vec<String>,
}

#[derive(serde::Deserialize)]
struct IdArgs {
    id: String,
}

#[derive(serde::Deserialize)]
struct AttachmentGetArgs {
    item_id: String,
    attachment_id: String,
    destination: String,
}

#[derive(serde::Deserialize)]
struct AttachmentPutArgs {
    item_id: String,
    path: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    replace_attachment_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct FolderNameArgs {
    name: String,
}

#[derive(serde::Deserialize)]
struct FolderUpdateArgs {
    id: String,
    name: String,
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
            SessionSlot::lead("Default", "forge"),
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
        let family =
            VaultTools::new(facade as Arc<dyn VaultFacade>, SessionSlot::lead("Default", "forge"));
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

    /// A seed reaches the facade only if the schema names it: the schemas are
    /// closed, so an unnamed argument is refused by the CLI before the call.
    #[test]
    fn the_create_and_update_schemas_accept_a_totp_seed() {
        let create = VaultTools::schema(VaultTool::Create);
        let update = VaultTools::schema(VaultTool::Update);

        assert!(create["properties"].get("totp").is_some(), "create names totp");
        assert!(
            update["properties"]["patch"]["properties"].get("totp").is_some(),
            "update names totp",
        );
    }

    /// A secret can arrive as a path, so both schemas name the file inputs;
    /// a closed schema that omits one refuses the call before the facade.
    #[test]
    fn the_create_and_update_schemas_accept_credential_files() {
        let create = VaultTools::schema(VaultTool::Create);
        let update = VaultTools::schema(VaultTool::Update);

        for field in ["password_file", "notes_file"] {
            assert!(create["properties"].get(field).is_some(), "create names {field}");
            assert!(update["properties"].get(field).is_some(), "update names {field}");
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
            SessionSlot::lead("Default", "forge"),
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
            SessionSlot::lead("Default", "forge"),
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
            vec![(Some("pw.txt".to_owned()), Some("note.txt".to_owned()))],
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
            SessionSlot::lead("Default", "forge"),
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
        let family =
            VaultTools::new(facade as Arc<dyn VaultFacade>, SessionSlot::lead("Default", "forge"));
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
        let family =
            VaultTools::new(facade as Arc<dyn VaultFacade>, SessionSlot::lead("Default", "forge"));
        assert!(family.call("agents__spawn", json!({})).await.is_none());
    }
}
