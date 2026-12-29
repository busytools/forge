//! Settings host-native tools - forge's configuration, read through the same
//! catalogue the settings document is built from and written through the
//! same validated writer (`settings__*`).
//!
//! The four tools are ANY-CALLER and always on for every session. The
//! config is what the session itself runs under, so no project can
//! withhold the door to it.
//!
//! - `settings__index` - the catalogue's shape: type, state and effect
//!   class per key, no values.
//! - `settings__get` - one key's value; the caller's own project's keys and
//!   the global keys read freely, another project's key is refused by name.
//! - `settings__set` - one catalogue-validated save of one key or a batch
//!   of them, always held for the reader's approval before anything is
//!   written.
//! - `settings__unset` - clears one key, or removes a declared account by
//!   its whole entry path `accounts.<display_name>`, on the same terms.
//!
//! - [`facade`] - the `SettingsFacade` seam: the family's view of its host,
//!   with a mock for the tool tests. The production impl lives in the
//!   workspace's `mcp_host`.

use std::sync::Arc;

use forge_primitives::SessionSlot;
use futures::future::BoxFuture;

use crate::native::host::{HostToolOutput, HostToolProvider, HostToolSpec};
use crate::settings::facade::{
    SettingsError, SettingsFacade, SettingsSetItem, SettingsWriteOutcome,
};

pub mod facade;

/// One tool's own shape, in the family's terms.
#[async_trait::async_trait]
trait Tool {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn input_schema(&self) -> serde_json::Value;
    async fn call(&self, input: serde_json::Value) -> HostToolOutput;
}

/// One tool as the host advertises it.
fn spec(tool: &dyn Tool) -> HostToolSpec {
    HostToolSpec {
        name: tool.name().to_owned(),
        description: tool.description().to_owned(),
        input_schema: tool.input_schema(),
        deferred: true,
    }
}

/// The settings family's host-native tools, over one caller's facade.
pub struct SettingsTools {
    index: Index,
    get: Get,
    set: Set,
    unset: Unset,
}

impl SettingsTools {
    /// Called for BOTH orchestrator and thread sessions, unconditionally: the
    /// config is every session's own environment.
    pub fn new(facade: Arc<dyn SettingsFacade>, slot: SessionSlot) -> Self {
        Self {
            index: Index { facade: facade.clone(), slot: slot.clone() },
            get: Get { facade: facade.clone(), slot: slot.clone() },
            set: Set { facade: facade.clone(), slot: slot.clone() },
            unset: Unset { facade, slot },
        }
    }
}

impl HostToolProvider for SettingsTools {
    fn tools(&self) -> Vec<HostToolSpec> {
        vec![spec(&self.index), spec(&self.get), spec(&self.set), spec(&self.unset)]
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: serde_json::Value,
    ) -> BoxFuture<'a, Option<Result<HostToolOutput, String>>> {
        Box::pin(async move {
            // A name this family does not own is not its call to answer.
            let tool: &dyn Tool = match name {
                "settings__index" => &self.index,
                "settings__get" => &self.get,
                "settings__set" => &self.set,
                "settings__unset" => &self.unset,
                _ => return None,
            };
            Some(Ok(tool.call(input).await))
        })
    }
}

fn tool_error(error: &SettingsError) -> HostToolOutput {
    HostToolOutput::error(error.message())
}

fn effect_name(effect: forge_primitives::EffectClass) -> &'static str {
    effect.as_str()
}

struct Index {
    facade: Arc<dyn SettingsFacade>,
    slot: SessionSlot,
}

#[async_trait::async_trait]
impl Tool for Index {
    fn name(&self) -> &'static str {
        "settings__index"
    }

    fn description(&self) -> &'static str {
        "Read forge's configuration shape: every catalogue key with its type, whether this \
         config sets it, and when an edit takes effect (`live`, `next session`, `restart`). \
         No values cross, so this is the shape of the file without its \
         contents. A key with instances lists the ones this config declares; the \
         `accounts[]` instances are the declared accounts, and a new account is created \
         through settings__set by writing its required keys in one batch. settings__get takes \
         one of those concrete paths (for example `accounts.<display_name>.token`). A declared \
         account is removed by settings__unset on its whole entry path \
         `accounts.<display_name>`. forge's configuration is read and edited through \
         these settings tools, not by opening or editing a file: a direct filesystem read or \
         edit of the config is the wrong door even when it works, because it skips the \
         catalogue's validation and the reader's approval. Any session may call this. It \
         describes the config this server has loaded: only a write adopts a file changed on \
         disk, so a read may lag an out-of-band edit until one does."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        })
    }

    async fn call(&self, _input: serde_json::Value) -> HostToolOutput {
        match self.facade.index(&self.slot).await {
            Ok(text) => HostToolOutput::text(text),
            Err(error) => tool_error(&error),
        }
    }
}

struct Get {
    facade: Arc<dyn SettingsFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct KeyArgs {
    key: String,
}

#[async_trait::async_trait]
impl Tool for Get {
    fn name(&self) -> &'static str {
        "settings__get"
    }

    fn description(&self) -> &'static str {
        "Read one configuration key's effective value. `key` is a concrete catalogue path as \
         settings__index lists it, with the instance filled in where the table repeats \
         (`server.port`, `accounts.<display_name>.token`, \
         `orgs.<org>.projects.<project>.model`). A project's orchestrator and threads read their own \
         project's keys and the global keys freely; another project's key is refused by name, \
         naming the owning project and how to request it - ask that project's orchestrator through the \
         peer channel (`agents__send_message` to that org and project, label \"orchestrator\"), or, \
         for a session that has no peer channel, report the need to your reader. Nothing reads \
         another project's settings silently. forge's configuration is read and edited through \
         these settings tools, not by opening or editing a file: a direct filesystem read or \
         edit of the config is the wrong door even when it works. The answer carries `set` \
         beside `value`: `set` says whether the config file itself names the key, while \
         `value` is the key's effective value, so an unset key can still answer a built-in - an unset \
         `engine` answers the engine its scope runs, and `settings__index` states the same \
         `unset` for it. The value is the loaded config's: only a write adopts a file changed \
         on disk, so this read may lag an out-of-band edit until one does."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "The concrete catalogue path, with its instance.",
                },
            },
            "required": ["key"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: serde_json::Value) -> HostToolOutput {
        let args: KeyArgs = match serde_json::from_value(input) {
            Ok(args) => args,
            Err(err) => return HostToolOutput::error(format!("invalid arguments: {err}")),
        };
        match self.facade.get(&self.slot, &args.key).await {
            Ok(value) => {
                let body = serde_json::json!({
                    "key": value.key,
                    "pattern": value.pattern,
                    "effect": effect_name(value.effect),
                    "set": value.set,
                    "value": value.value,
                });
                match serde_json::to_string_pretty(&body) {
                    Ok(text) => HostToolOutput::text(text),
                    Err(err) => {
                        HostToolOutput::error(format!("response serialization failed: {err}"))
                    }
                }
            }
            Err(error) => tool_error(&error),
        }
    }
}

struct Set {
    facade: Arc<dyn SettingsFacade>,
    slot: SessionSlot,
}

#[derive(serde::Deserialize)]
struct SetArgs {
    edits: Vec<SettingsSetItem>,
}

fn effect_names(effects: &[forge_primitives::EffectClass]) -> String {
    effects.iter().map(|effect| effect_name(*effect)).collect::<Vec<_>>().join(", ")
}

#[async_trait::async_trait]
impl Tool for Set {
    fn name(&self) -> &'static str {
        "settings__set"
    }

    fn description(&self) -> &'static str {
        "Change one or more configuration keys. `edits` is a list of `{\"key\", \"value\"}` \
         objects, each key a concrete catalogue path as settings__index lists it and each \
         value in the key's own type. One call is one validated save, so a section whose keys \
         are mutually required - the vault's `url` and `email`, say - is created by sending \
         both in the same call. A new account is created the same way, in one batch: send \
         `accounts.<name>.display_name` with the value exactly equal to `<name>`, plus \
         `accounts.<name>.provider`, `accounts.<name>.token` and `accounts.<name>.models` in \
         that one call (`base_url` too for `codex`, `openrouter` and `zai`, which require \
         it); an `anthropic` account may carry a `base_url` to reach an \
         Anthropic-compatible endpoint, and the gateway forwards that account's child \
         traffic there. A new account's name may not extend another account's: \
         `accounts.Stargate.env.*` beside a declared `Stargate` is refused, because those \
         paths also read as `Stargate`'s own env keys. Optional per-account keys - \
         `accounts.<name>.model_slugs.<model>`, `accounts.<name>.model_aliases.<model>` and \
         `accounts.<name>.env.<KEY>` - ride the same write. Adding `<name>` to \
         `orgs.<org>.accounts` (or `fallback_accounts`) in that write makes the account \
         usable; the list is replaced whole, so resend the org's current names with the new \
         one appended. Creation and its org attach are one save and one approval. The \
         approval card shows the account token masked, and approving still writes the value \
         you sent. A declared account is removed by settings__unset on `accounts.<name>`, not \
         by settings__set. The whole batch is validated by the catalogue and the loader \
         first - an unknown key, a wrong type, a save that changes nothing, or a result the \
         loader would refuse is refused naming what failed before anything is asked - and \
         then ALWAYS held for the reader's approval: the write parks in the dock with every \
         key and its current and proposed value, applies through the same validated config \
         writer only when they approve, and this call returns which happened. The card - that \
         dock prompt - is the approval for this call, so never pre-ask the same decision in chat \
         first. There is no unparked write \
         path, for your own project or any other. \
         forge's configuration is read and edited through these settings tools, not by \
         opening or editing a file: a direct filesystem read or edit of the config is the \
         wrong door even when it works."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "minItems": 1,
                    "description": "The keys and their new values, applied as one validated \
                                    save and one held write. Send a section's mutually \
                                    required keys together.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "key": {
                                "type": "string",
                                "description": "The concrete catalogue path, with its instance.",
                            },
                            "value": {
                                "description": "The new value in the key's own type (string, \
                                                number, boolean or list of strings). \
                                                settings__index states it.",
                                "anyOf": [
                                    { "type": "string" },
                                    { "type": "number" },
                                    { "type": "boolean" },
                                    { "type": "array", "items": { "type": "string" } },
                                ],
                            },
                        },
                        "required": ["key", "value"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["edits"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: serde_json::Value) -> HostToolOutput {
        let args: SetArgs = match serde_json::from_value(input) {
            Ok(args) => args,
            Err(err) => return HostToolOutput::error(format!("invalid arguments: {err}")),
        };
        if args.edits.is_empty() {
            return HostToolOutput::error("a write needs at least one edit; nothing was written");
        }
        let keys: Vec<String> = args.edits.iter().map(|item| item.key.clone()).collect();
        let named = keys.iter().map(|key| format!("`{key}`")).collect::<Vec<_>>().join(", ");
        match self.facade.set(&self.slot, args.edits).await {
            Ok(SettingsWriteOutcome::Applied { effects, .. }) => {
                if let [key] = keys.as_slice() {
                    HostToolOutput::text(format!(
                        "the reader approved; `{key}` was written and takes effect {}",
                        effect_names(&effects),
                    ))
                } else {
                    HostToolOutput::text(format!(
                        "the reader approved; {} keys were written and take effect {}: {named}",
                        keys.len(),
                        effect_names(&effects),
                    ))
                }
            }
            Ok(SettingsWriteOutcome::Declined) => {
                if let [key] = keys.as_slice() {
                    HostToolOutput::text(format!(
                        "the reader declined; `{key}` is unchanged and nothing was written",
                    ))
                } else {
                    HostToolOutput::text(format!(
                        "the reader declined; none of the {} keys changed and nothing was \
                         written: {named}",
                        keys.len(),
                    ))
                }
            }
            Err(error) => tool_error(&error),
        }
    }
}

struct Unset {
    facade: Arc<dyn SettingsFacade>,
    slot: SessionSlot,
}

#[async_trait::async_trait]
impl Tool for Unset {
    fn name(&self) -> &'static str {
        "settings__unset"
    }

    fn description(&self) -> &'static str {
        "Clear one optional configuration key, returning it to its default, or remove a \
         declared account by unsetting its whole entry path `accounts.<display_name>`. `key` \
         is a concrete catalogue path as settings__index lists it, or an account's entry path \
         `accounts.<display_name>`. A required key is refused by name before anything is \
         asked. Unsetting a declared account's whole entry - `key` = \
         `accounts.<display_name>`, the instance name settings__index lists - removes that \
         account: its whole [[accounts]] record including the model_slugs, model_aliases and \
         env subkeys, and the name is dropped from every org's accounts and fallback_accounts \
         list that names it in the same save. The card shows the removed record (its token \
         and the gateway credential env keys ANTHROPIC_AUTH_TOKEN, CLAUDE_CODE_OAUTH_TOKEN \
         and ANTHROPIC_API_KEY masked; the record is read from the file's own table) and \
         each org list's current and new names for the orgs that name it; an account no org \
         lists gets the removal row alone. \
         A row that removes an entry reads as removed from the configuration. The save is \
         refused before anything is asked when an org's accounts list would be left empty, \
         no account would remain, a project's model would be served by no account of its \
         org, or the account's usage probe (the boot-time usage read: for an `anthropic` \
         account a minimal `/v1/messages` call whose response headers carry the rate-limit \
         windows; other providers read their usage endpoint) is \
         still loading; the boot probe settles - an `anthropic` account with a `base_url` \
         is not probed at all and settles ready, every other account settles ready or \
         bailed - so retry once it settles. A path that reads as both an account's entry \
         and another \
         account's key is refused naming both readings; rename the colliding account first. \
         Sessions already bound to the removed account keep working on the \
         models it declared; no new selection is placed on it. Like settings__set the edit \
         is ALWAYS held for the reader's approval: it parks in the dock with the key, the \
         value it holds now and the state the write would leave - cleared to its default for \
         a key, or removed from the configuration for a whole account entry - applies through \
         the same validated config writer only when they approve, and this call returns which \
         happened. The card - that dock - is the approval for this call, so never pre-ask \
         the same decision in chat first. forge's configuration is read and edited through \
         these settings tools, not by opening or editing a file: a direct filesystem read or \
         edit of the config is the wrong door even when it works."
    }

    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "key": {
                    "type": "string",
                    "description": "The concrete catalogue path, with its instance, or an \
                                    account's whole entry path `accounts.<display_name>` to \
                                    remove that account.",
                },
            },
            "required": ["key"],
            "additionalProperties": false,
        })
    }

    async fn call(&self, input: serde_json::Value) -> HostToolOutput {
        let args: KeyArgs = match serde_json::from_value(input) {
            Ok(args) => args,
            Err(err) => return HostToolOutput::error(format!("invalid arguments: {err}")),
        };
        match self.facade.unset(&self.slot, &args.key).await {
            Ok(SettingsWriteOutcome::Applied { effects, removed }) => {
                let what = if removed { "was removed" } else { "was cleared" };
                HostToolOutput::text(format!(
                    "the reader approved; `{}` {what} and takes effect {}",
                    args.key,
                    effect_names(&effects),
                ))
            }
            Ok(SettingsWriteOutcome::Declined) => HostToolOutput::text(format!(
                "the reader declined; `{}` is unchanged and nothing was written",
                args.key,
            )),
            Err(error) => tool_error(&error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::facade::MockSettingsFacade;
    use crate::test_support::text_of;

    /// The one line every settings tool carries: the file is not the door.
    const SHIPPED: &str = "forge's configuration is read and edited through these settings \
                           tools, not by opening or editing a file: a direct filesystem read \
                           or edit of the config is the wrong door even when it works";

    fn slot() -> SessionSlot {
        SessionSlot::orchestrator("Default", "forge")
    }

    fn tools(facade: Arc<dyn SettingsFacade>) -> SettingsTools {
        SettingsTools::new(facade, slot())
    }

    async fn call(tools: &SettingsTools, name: &str, args: serde_json::Value) -> (String, bool) {
        let output = HostToolProvider::call(tools, name, args)
            .await
            .expect("the family answers a tools/call")
            .expect("the name is one the family owns");
        (text_of(&output).to_owned(), output.is_error)
    }

    /// Every name the family advertises is one its dispatcher answers, and a
    /// name it does not own is not its call to answer. The specs and the
    /// `call` match are two hand-maintained lists, so a renamed arm must
    /// redden here rather than leave a tool advertised but undispatchable.
    #[tokio::test]
    async fn every_advertised_settings_tool_is_dispatchable() {
        let tools = tools(MockSettingsFacade::new().into_arc());
        for spec in HostToolProvider::tools(&tools) {
            assert!(
                HostToolProvider::call(&tools, &spec.name, serde_json::json!({})).await.is_some(),
                "{} is advertised but no call arm answers it",
                spec.name,
            );
        }
        assert!(
            HostToolProvider::call(&tools, "settings__not_a_tool", serde_json::json!({}))
                .await
                .is_none(),
            "a name this family does not own is not its call to answer",
        );
    }

    #[tokio::test]
    async fn index_returns_the_facades_text_and_takes_no_arguments() {
        let facade = MockSettingsFacade::new();
        *facade.index_text.lock() = "server.port  number  set  restart".to_owned();
        let tools = tools(facade.into_arc());

        let (text, is_error) = call(&tools, "settings__index", serde_json::json!({})).await;

        assert!(!is_error);
        assert!(text.contains("server.port"));
    }

    #[tokio::test]
    async fn get_renders_the_value_with_its_effect() {
        let facade = MockSettingsFacade::new();
        facade.values.lock().insert("server.port".to_owned(), serde_json::json!(8790));
        let tools = tools(facade.into_arc());

        let (text, is_error) =
            call(&tools, "settings__get", serde_json::json!({ "key": "server.port" })).await;

        assert!(!is_error, "{text}");
        assert!(text.contains("8790"), "{text}");
        assert!(text.contains("live"), "{text}");
        assert!(text.contains("\"set\": true"), "a set key says so: {text}");
    }

    /// **`set` follows the file, not the answered value.** A key the file
    /// does not set can still answer an effective value (an unset `engine`
    /// answers the built-in), and it must read `set: false` so the answer
    /// does not contradict `settings__unset`'s "already unset".
    #[tokio::test]
    async fn get_reports_an_unset_key_as_unset_beside_its_effective_value() {
        let facade = MockSettingsFacade::new();
        facade.values.lock().insert("orgs.Org.engine".to_owned(), serde_json::json!("forge"));
        facade.unset_keys.lock().insert("orgs.Org.engine".to_owned());
        let tools = tools(facade.into_arc());

        let (text, is_error) =
            call(&tools, "settings__get", serde_json::json!({ "key": "orgs.Org.engine" })).await;

        assert!(!is_error, "{text}");
        assert!(text.contains("\"set\": false"), "the file sets nothing: {text}");
        assert!(text.contains("\"forge\""), "and the value is the resolved engine: {text}");
    }

    #[tokio::test]
    async fn a_refused_read_hands_the_refusal_through() {
        let facade = MockSettingsFacade::new();
        *facade.missing.lock() = Some(SettingsError::ForeignProject {
            key: "orgs.Acme.projects.web.model".to_owned(),
            org: "Acme".to_owned(),
            project: "web".to_owned(),
        });
        let tools = tools(facade.into_arc());

        let (text, is_error) = call(
            &tools,
            "settings__get",
            serde_json::json!({ "key": "orgs.Acme.projects.web.model" }),
        )
        .await;

        assert!(is_error);
        assert!(text.contains("Acme/web"), "the owner is named: {text}");
        assert!(text.contains("agents__send_message"), "the request path is named: {text}");
    }

    /// One call carries the whole batch, the keys arrive in the order the
    /// caller wrote them, and the result says which effects it lands with.
    #[tokio::test]
    async fn set_passes_the_batch_and_says_which_happened() {
        let mock = Arc::new(MockSettingsFacade::new());
        *mock.write_result.lock() = Some(Ok(SettingsWriteOutcome::Applied {
            effects: vec![forge_primitives::EffectClass::Live, forge_primitives::EffectClass::Live],
            removed: false,
        }));
        let facade: Arc<dyn SettingsFacade> = mock.clone();
        let tools = tools(facade);

        let (text, is_error) = call(
            &tools,
            "settings__set",
            serde_json::json!({
                "edits": [
                    { "key": "vault.url", "value": "https://vault.test" },
                    { "key": "vault.email", "value": "me@vault.test" },
                ],
            }),
        )
        .await;

        assert!(!is_error, "{text}");
        assert!(text.contains("the reader approved"), "{text}");
        assert!(text.contains("live"), "the effect is stated: {text}");
        let calls = mock.set_calls.lock();
        assert_eq!(calls.len(), 1, "the tool handed the batch through once");
        let (caller, items) = &calls[0];
        assert_eq!(caller, &slot(), "the write is the caller's");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].key, "vault.url");
        assert_eq!(items[0].value, serde_json::json!("https://vault.test"));
        assert_eq!(items[1].key, "vault.email");
        assert_eq!(items[1].value, serde_json::json!("me@vault.test"));
    }

    /// An empty batch is refused by the tool itself, before the facade: a
    /// save that changes nothing is not a write.
    #[tokio::test]
    async fn set_refuses_an_empty_batch() {
        let mock = Arc::new(MockSettingsFacade::new());
        let facade: Arc<dyn SettingsFacade> = mock.clone();
        let tools = tools(facade);

        let (text, is_error) =
            call(&tools, "settings__set", serde_json::json!({ "edits": [] })).await;

        assert!(is_error, "{text}");
        assert!(text.contains("at least one"), "{text}");
        assert!(mock.set_calls.lock().is_empty(), "nothing reached the facade");
    }

    /// **The tools' descriptions and schemas are shipped text**: every tool
    /// says the config is read and edited here (never a path), `get` states
    /// the set split and the cross-project rule, the write tools state the
    /// hold, and `set` states the batch form and the account-creation route.
    #[test]
    fn tool_descriptions_and_schemas_carry_the_shipped_rules() {
        let index = Index { facade: MockSettingsFacade::new().into_arc(), slot: slot() };
        let get = Get { facade: MockSettingsFacade::new().into_arc(), slot: slot() };
        let set = Set { facade: MockSettingsFacade::new().into_arc(), slot: slot() };
        let unset = Unset { facade: MockSettingsFacade::new().into_arc(), slot: slot() };
        let get_desc = get.description();
        let set_desc = set.description();
        let unset_desc = unset.description();
        for (name, description) in [
            ("settings__index", index.description()),
            ("settings__get", get_desc),
            ("settings__set", set_desc),
            ("settings__unset", unset_desc),
        ] {
            assert!(
                description.contains(SHIPPED),
                "{name}: the shipped text is missing from a tool description: {description}",
            );
            assert!(
                !description.contains("forge.toml") && !description.contains(".toml"),
                "{name}: a tool description advertises the config path: {description}",
            );
        }

        for needed in [
            "`set` says whether the config file itself names the key",
            "`value` is the key's effective value",
            "`settings__index` states the same `unset` for it",
            "another project's key is refused by name",
            "agents__send_message",
            "report the need to your reader",
        ] {
            assert!(get_desc.contains(needed), "the description states {needed}: {get_desc}");
        }

        for (name, description, clauses) in [
            (
                "settings__set",
                set_desc,
                vec![
                    "ALWAYS held for the reader's approval",
                    "no unparked write path",
                    "The card - that dock prompt - is the approval for this call",
                ],
            ),
            (
                "settings__unset",
                unset_desc,
                vec![
                    "ALWAYS held for the reader's approval",
                    "The card - that dock - is the approval for this call",
                ],
            ),
        ] {
            for clause in clauses {
                assert!(description.contains(clause), "{name} states {clause}: {description}");
            }
            assert!(
                description.contains("never pre-ask the same decision in chat first"),
                "{name}: the card is the approval, not a formality after a chat ask: {description}",
            );
        }

        let schema = set.input_schema();
        assert_eq!(schema["properties"]["edits"]["type"], "array");
        assert!(schema["properties"].get("key").is_none(), "one shape, not two");
        assert_eq!(schema["required"], serde_json::json!(["edits"]));
        let item = &schema["properties"]["edits"]["items"];
        assert_eq!(item["required"], serde_json::json!(["key", "value"]));
        for needed in ["one validated save", "mutually required"] {
            assert!(set_desc.contains(needed), "settings__set states {needed}: {set_desc}");
        }

        for needed in [
            "`accounts.<name>.display_name` with the value exactly equal to `<name>`",
            "`accounts.<name>.provider`",
            "`accounts.<name>.token`",
            "`accounts.<name>.models`",
            "in that one call",
            "`base_url` too for `codex`, `openrouter` and `zai`, which require it",
            "A new account's name may not extend another account's",
            "the list is replaced whole",
        ] {
            assert!(set_desc.contains(needed), "the description states {needed}: {set_desc}");
        }
        for (needed, why) in [
            ("`accounts.<name>.model_slugs.<model>`", "the optional slug key is named"),
            ("`accounts.<name>.model_aliases.<model>`", "the optional alias key is named"),
            ("`accounts.<name>.env.<KEY>`", "the optional env key is named"),
            ("`orgs.<org>.accounts` (or `fallback_accounts`)", "the org attach is named"),
            ("one save and one approval", "the one-save form is stated"),
            ("The approval card shows the account token masked", "the masking is stated"),
            (
                "an `anthropic` account may carry a `base_url` to reach an \
                 Anthropic-compatible endpoint, and the gateway forwards that account's \
                 child traffic there",
                "the anthropic base_url rule is stated",
            ),
        ] {
            assert!(set_desc.contains(needed), "{why}: {set_desc}");
        }

        let index_desc = index.description();
        assert!(
            index_desc.contains(
                "the `accounts[]` instances are the declared accounts, and a new account is \
                 created through settings__set by writing its required keys in one batch"
            ),
            "the index names the creation route: {index_desc}",
        );
        for needed in [
            "accounts.<display_name>",
            "removes that account",
            "model_slugs, model_aliases and env subkeys",
            "dropped from every org's accounts and fallback_accounts list",
            "its token and the gateway credential env keys ANTHROPIC_AUTH_TOKEN, \
             CLAUDE_CODE_OAUTH_TOKEN and ANTHROPIC_API_KEY masked",
            "the record is read from the file's own table",
            "reads as both an account's entry and another account's key is refused naming \
             both readings",
            "reads as removed from the configuration",
            "an account no org lists gets the removal row alone",
            "would be left empty",
            "no account would remain",
            "a project's model would be served by no account of its org",
            "still loading",
            "the boot probe settles",
            "not probed at all and settles ready",
            "keep working on the models it declared",
            "no new selection is placed on it",
        ] {
            assert!(unset_desc.contains(needed), "settings__unset states {needed}: {unset_desc}");
        }
        assert!(
            index_desc.contains(
                "A declared account is removed by settings__unset on its whole entry path \
                 `accounts.<display_name>`"
            ),
            "the index names the removal route: {index_desc}",
        );
        assert!(
            set_desc.contains(
                "A declared account is removed by settings__unset on `accounts.<name>`, not by \
                 settings__set"
            ),
            "settings__set names the removal route: {set_desc}",
        );
    }

    /// **The unset result says what happened.** An account removal reports
    /// `was removed`; a cleared leaf keeps `was cleared`.
    #[tokio::test]
    async fn unset_result_says_removed_or_cleared() {
        for (removed, key, expected) in
            [(true, "accounts.Qwen4", "was removed"), (false, "client.theme", "was cleared")]
        {
            let mock = Arc::new(MockSettingsFacade::new());
            *mock.write_result.lock() = Some(Ok(SettingsWriteOutcome::Applied {
                effects: vec![forge_primitives::EffectClass::Live],
                removed,
            }));
            let facade: Arc<dyn SettingsFacade> = mock;
            let tools = tools(facade);

            let (text, is_error) =
                call(&tools, "settings__unset", serde_json::json!({ "key": key })).await;

            let other = if removed { "was cleared" } else { "was removed" };
            assert!(!is_error, "{text}");
            assert!(text.contains(expected), "{text}");
            assert!(!text.contains(other), "{text}");
        }
    }

    /// #3024: the `value` property names the types it accepts, a number
    /// among them, so the schema no longer leaves a numeric value untyped.
    #[test]
    fn set_schema_names_the_value_types_it_accepts() {
        let set = Set { facade: MockSettingsFacade::new().into_arc(), slot: slot() };
        let value = &set.input_schema()["properties"]["edits"]["items"]["properties"]["value"];
        // A competing top-level `type` would undo the point: a reader that
        // sees `string` there can ignore the `anyOf`, so the property names
        // its types through `anyOf` alone.
        assert!(
            value.get("type").is_none(),
            "the value names its types through anyOf alone: {value}"
        );
        let branches = value["anyOf"].as_array().expect("the value names its accepted types");
        let accepted =
            branches.iter().filter_map(|branch| branch["type"].as_str()).collect::<Vec<_>>();
        for named in ["string", "number", "boolean", "array"] {
            assert!(accepted.contains(&named), "the value does not accept `{named}`: {value}");
        }
        let list =
            branches.iter().find(|branch| branch["type"] == "array").expect("the list branch");
        assert_eq!(list["items"]["type"], "string", "a list value is strings: {value}");
    }

    /// #3024: `settings__set` hands a numeric value to the facade as a
    /// number. Nothing in forge coerces it - `forge-sdk` passes a call's
    /// `arguments` through verbatim, and the quoted value in the reported
    /// failure came from the model's own `tool_use` input. So this pins
    /// only that the tool stays out of the way; whether a model picks the
    /// schema's number branch is provable only by a live call after release.
    #[tokio::test]
    async fn a_numeric_value_is_not_coerced_by_the_tool() {
        let mock = Arc::new(MockSettingsFacade::new());
        *mock.write_result.lock() = Some(Ok(SettingsWriteOutcome::Applied {
            effects: vec![forge_primitives::EffectClass::Live],
            removed: false,
        }));
        let facade: Arc<dyn SettingsFacade> = mock.clone();
        let tools = tools(facade);

        let (text, is_error) = call(
            &tools,
            "settings__set",
            serde_json::json!({
                "edits": [
                    { "key": "orgs.Personal.projects.playground.max_threads", "value": 8 },
                ],
            }),
        )
        .await;

        assert!(!is_error, "{text}");
        let calls = mock.set_calls.lock();
        assert_eq!(calls.len(), 1, "the batch reached the facade once");
        assert_eq!(
            calls[0].1[0].value,
            serde_json::json!(8),
            "the tool hands the number through as a number, not a string",
        );
    }

    #[tokio::test]
    async fn a_declined_write_says_nothing_was_written() {
        let mock = Arc::new(MockSettingsFacade::new());
        let facade: Arc<dyn SettingsFacade> = mock.clone();
        let tools = tools(facade);

        let (text, is_error) =
            call(&tools, "settings__unset", serde_json::json!({ "key": "client.theme" })).await;

        assert!(!is_error, "{text}");
        assert!(text.contains("the reader declined"), "{text}");
        assert!(text.contains("nothing was written"), "{text}");
        let calls = mock.unset_calls.lock();
        assert_eq!(calls.len(), 1, "the tool handed the clear through once");
        assert_eq!(calls[0].1, "client.theme");
    }
}
