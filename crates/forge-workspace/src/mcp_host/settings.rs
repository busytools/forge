//! The settings family's production facade: the seam between the moved
//! tools and the workspace's config machinery. It reads the settings
//! document and routes every write through the workspace's held-write
//! registry. The tools and their seam live in `forge_tools::settings`; the
//! mock and the pure tool tests live there too.

use std::sync::{Arc, Weak};

use forge_primitives::settings::{
    MASKED_VALUE, SettingsEditOp, SettingsWriteAsk, SettingsWriteChange, SettingsWriteEnding,
};
use forge_primitives::{EffectClass, SettingsEditRequest};
use forge_tools::settings::facade::{
    SettingsError, SettingsFacade, SettingsSetItem, SettingsValue, SettingsWriteOutcome,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::SessionSlot;
use crate::workspace::Workspace;

/// Settles the held write as abandoned if the awaiting future is dropped
/// before the write is settled - the calling session died mid-wait, or its
/// connection went. The registry's own teardown sweep covers a session that
/// goes without running this drop; this covers a cancelled call on a live
/// session. Settling twice is a no-op in the registry.
struct ResolveOnDrop {
    workspace: Arc<Workspace>,
    id: Uuid,
    caller: SessionSlot,
}

impl Drop for ResolveOnDrop {
    fn drop(&mut self) {
        self.workspace.settle_settings_write(self.id, &self.caller, SettingsWriteEnding::Abandoned);
    }
}

/// The accounts a set batch creates, or the refusal naming what the write is
/// missing.
///
/// An account path the config does not declare is addressable only when the
/// same batch declares it: `accounts.<name>.display_name` with the value
/// exactly equal to the path's name segment, plus `provider`, `token` and
/// `models` together. The checks run before any key is resolved, so the
/// caller gets one precise sentence and no prompt is minted for a write the
/// loader would refuse.
fn created_accounts(
    config: &crate::config::LoadedConfig,
    items: &[SettingsSetItem],
) -> Result<Vec<String>, SettingsError> {
    let declared = |name: &str| config.accounts.iter().any(|held| held.display_name == name);
    let mut created: Vec<String> = Vec::new();
    for item in items {
        let Some(names) =
            crate::settings_write::match_pattern("accounts[].display_name", &item.key)
        else {
            continue;
        };
        let Some(name) = names.first() else { continue };
        if declared(name) {
            continue;
        }
        if item.value.as_str() != Some(name.as_str()) {
            return Err(SettingsError::Wanted(format!(
                "`{}` names a new account; its display_name must be a string equal to the \
                 account's name segment (`{name}`)",
                item.key,
            )));
        }
        if !created.contains(name) {
            created.push(name.clone());
        }
    }
    // **The names this batch leaves**, not the names it found: a rename
    // applied in the same save moves an account, and the collision below is
    // about the config the save lands. The simulation is ordered and
    // first-match, like the writer's: a rename replaces the first table
    // carrying its source name, so a swap batch leaves both names in place
    // rather than exchanging them, and a later rename reads the rewritten
    // name.
    let mut resulting: Vec<String> =
        config.accounts.iter().map(|held| held.display_name.clone()).collect();
    for item in items {
        let Some(names) =
            crate::settings_write::match_pattern("accounts[].display_name", &item.key)
        else {
            continue;
        };
        let Some(from) = names.first() else { continue };
        let Some(to) = item.value.as_str().filter(|to| to != from) else { continue };
        let Some(at) = resulting.iter().position(|held| held == from) else { continue };
        to.clone_into(&mut resulting[at]);
    }
    resulting.extend(created.iter().cloned());

    // **A new name may not extend another account's.** `accounts.X.env.token`
    // is both a creation key for account `X.env` and an env key on account
    // `X`; the card would show five env-looking rows while the save writes a
    // new account, so a batch that reads either way is refused before it is
    // shown. A dotted name the batch leaves free stays creatable.
    for name in &created {
        let display = format!("accounts.{name}.display_name");
        if let Some(collision) = crate::settings::account_names(&display)
            .into_iter()
            .filter(|reading| reading != name)
            .find(|reading| resulting.iter().any(|held| held == reading))
        {
            return Err(SettingsError::Wanted(format!(
                "`{display}` names a new account `{name}`, but it also reads as a key of \
                 account `{collision}`; a new account's name may not extend another \
                 account's, so pick a name that does not start with `{collision}.`"
            )));
        }
    }
    for item in items {
        let names = crate::settings::account_names(&item.key);
        if names.iter().any(|name| declared(name) || created.contains(name)) {
            continue;
        }
        let Some(name) = names.first() else { continue };
        // A path that reads as more than one account names all of them: the
        // first reading is the narrowest pattern's, not necessarily the one
        // the caller meant, and naming only that one can instruct a creation
        // of the wrong account.
        let mut readings: Vec<&String> = Vec::new();
        for reading in &names {
            if !readings.contains(&reading) {
                readings.push(reading);
            }
        }
        if readings.len() > 1 {
            let list = readings
                .iter()
                .map(|reading| format!("`{reading}`"))
                .collect::<Vec<_>>()
                .join(" or ");
            return Err(SettingsError::Wanted(format!(
                "`{}` could name account {list}; this config declares none of them. Check the \
                 spelling, or to create an account send `accounts.<name>.display_name` (the \
                 value `<name>`), `provider`, `token` and `models` together in this one write",
                item.key,
            )));
        }
        return Err(SettingsError::Wanted(format!(
            "`{}` names account `{name}`, which this config does not declare; to create it, \
             send `accounts.{name}.display_name` (the value `{name}`), `provider`, `token` and \
             `models` together in this one write",
            item.key,
        )));
    }
    for name in &created {
        let missing: Vec<String> = ["provider", "token", "models"]
            .into_iter()
            .filter(|field| {
                !items.iter().any(|item| item.key == format!("accounts.{name}.{field}"))
            })
            .map(|field| format!("`{field}`"))
            .collect();
        if !missing.is_empty() {
            return Err(SettingsError::Wanted(format!(
                "`accounts.{name}` is a new account; a creation write carries its \
                 `display_name`, `provider`, `token` and `models` in one call, and this one is \
                 missing {}",
                missing.join(", "),
            )));
        }
    }
    Ok(created)
}

/// The declared account a key removes when it names the account's whole
/// entry: `accounts.<display_name>` against the config's own names, exact
/// (a display name may contain dots).
fn declared_account_entry<'a>(
    config: &'a crate::config::LoadedConfig,
    key: &str,
) -> Option<&'a str> {
    let name = key.strip_prefix("accounts.")?;
    config
        .accounts
        .iter()
        .find(|held| held.display_name == name)
        .map(|held| held.display_name.as_str())
}

/// The file's own `[[accounts]]` record for `name`, as the removal card
/// draws its current value. `token` and the three gateway credential env
/// keys (`ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`,
/// `ANTHROPIC_API_KEY`) are masked, so this removal record's credentials
/// never ride the ask.
fn account_entry_summary(config: &crate::config::LoadedConfig, name: &str) -> Value {
    let table = toml::from_str::<toml::Value>(&config.raw_toml).ok().and_then(|file| {
        file.get("accounts").and_then(toml::Value::as_array).and_then(|accounts| {
            accounts
                .iter()
                .find(|entry| entry.get("display_name").and_then(toml::Value::as_str) == Some(name))
                .and_then(toml::Value::as_table)
                .cloned()
        })
    });
    if let Some(table) = table {
        let mut record = serde_json::Map::new();
        for field in [
            "display_name",
            "provider",
            "base_url",
            "token",
            "models",
            "model_slugs",
            "model_aliases",
        ] {
            let Some(value) = table.get(field) else { continue };
            let drawn = if field == "token" {
                json!(MASKED_VALUE)
            } else {
                serde_json::to_value(value).unwrap_or(Value::Null)
            };
            record.insert(field.to_owned(), drawn);
        }
        if let Some(env) = table.get("env") {
            let mut drawn = serde_json::Map::new();
            if let Some(env) = env.as_table() {
                for (key, value) in env {
                    let drawn_value = if forge_gateway::binding::CREDENTIAL_ENV_VARIABLES
                        .contains(&key.as_str())
                    {
                        json!(MASKED_VALUE)
                    } else {
                        serde_json::to_value(value).unwrap_or(Value::Null)
                    };
                    drawn.insert(key.clone(), drawn_value);
                }
            }
            record.insert("env".to_owned(), Value::Object(drawn));
        }
        return Value::Object(record);
    }
    // The file table could not be read: draw the fields the loaded account
    // knows. The load merges the global env and the credential into its env
    // map, so `env` is omitted rather than showing values the file's own
    // table did not hold.
    let Some(account) = config.accounts.iter().find(|held| held.display_name == name) else {
        return Value::Object(serde_json::Map::new());
    };
    let mut record = serde_json::Map::new();
    record.insert("display_name".to_owned(), json!(account.display_name));
    record.insert(
        "provider".to_owned(),
        serde_json::to_value(account.provider).unwrap_or(Value::Null),
    );
    if let Some(base_url) = &account.base_url {
        record.insert("base_url".to_owned(), json!(base_url));
    }
    record.insert("token".to_owned(), json!(MASKED_VALUE));
    record.insert("models".to_owned(), json!(account.models));
    record.insert(
        "model_slugs".to_owned(),
        serde_json::to_value(&account.model_slugs).unwrap_or(Value::Null),
    );
    record.insert(
        "model_aliases".to_owned(),
        serde_json::to_value(&account.model_aliases).unwrap_or(Value::Null),
    );
    Value::Object(record)
}

/// The change as the approval card may carry it. **No catalogue-secret
/// credential reaches the reader's dock**: both values are replaced with a
/// placeholder for a key the catalogue marks secret (the flat account
/// `token`), and the save still writes the raw value from the edits built
/// earlier. The marker is the catalogue's, not the path's, so
/// `accounts.X.env.token` and `accounts.X.model_slugs.token` draw their
/// values while `accounts.X.token` does not. The removal record's extra
/// masking of the three gateway credential env keys is applied in
/// `account_entry_summary`; a leaf `accounts.<name>.env.<KEY>` set or
/// unset draws its value verbatim per the catalogue.
fn masked_change(change: &SettingsWriteChange, secret: bool) -> SettingsWriteChange {
    let hide = |value: &Value| {
        if value.is_null() { Value::Null } else { Value::String(MASKED_VALUE.to_owned()) }
    };
    SettingsWriteChange {
        key: change.key.clone(),
        current: if secret { hide(&change.current) } else { change.current.clone() },
        proposed: if secret { hide(&change.proposed) } else { change.proposed.clone() },
        unset: change.unset,
        removed: change.removed,
    }
}

pub(crate) struct ProdSettingsFacade {
    workspace: Weak<Workspace>,
}

impl ProdSettingsFacade {
    pub(crate) fn from_arc(workspace: &Arc<Workspace>) -> Arc<dyn SettingsFacade> {
        Arc::new(Self { workspace: Arc::downgrade(workspace) })
    }

    fn workspace(&self) -> Result<Arc<Workspace>, SettingsError> {
        self.workspace.upgrade().ok_or_else(|| {
            SettingsError::Refused("the forge server is no longer running".to_owned())
        })
    }

    /// One write, from the catalogue check through the reader's decision to
    /// the validated writer. **The whole batch is checked before anything is
    /// asked**: an unknown key, a wrong type, or a batch the loader would
    /// refuse - a section whose keys are mutually required, say - is refused
    /// by name with no prompt minted.
    async fn write(
        &self,
        caller: &SessionSlot,
        items: Vec<SettingsSetItem>,
        unset: bool,
    ) -> Result<SettingsWriteOutcome, SettingsError> {
        if items.is_empty() {
            return Err(SettingsError::Wanted(
                "a write needs at least one edit; nothing was written".to_owned(),
            ));
        }
        let ws = self.workspace()?;
        // **The write path cannot depend on the watch.** A watch that never
        // armed, or that has gone deaf, leaves the loaded config behind the
        // file, and every write would be refused as stale with no recovery.
        // Adopt the file through the loader first, so the fingerprint this
        // write carries is the file's; a file the loader refuses is named as
        // itself, in the loader's own words.
        ws.adopt_config_change()
            .map_err(|error| SettingsError::Wanted(crate::workspace::on_disk_unloadable(&error)))?;
        let config = ws.config_arc();
        let document = crate::Workspace::settings_document_for(&config);
        let presence = crate::settings::FilePresence::new(&config);

        let mut edits = Vec::with_capacity(items.len());
        let mut changes = Vec::with_capacity(items.len());
        let mut secrets = Vec::with_capacity(items.len());
        let mut effects: Vec<EffectClass> = Vec::new();

        // **An account's whole entry is removed by the same held write.** One
        // unset naming a declared account's entry removes its table and drops
        // the name from every org list that carries it, so the removal and
        // the detach ride one card and one save.
        let mut account_removed = false;
        // settings__unset passes one key (ProdSettingsFacade::unset builds a
        // one-item batch), so an entry removal is always a single-item unset.
        if unset
            && let [item] = items.as_slice()
            && let Some(name) = declared_account_entry(&config, &item.key)
        {
            // The path must not also be a catalogue key of a declared
            // account: `accounts.X.token` names X's token leaf while a
            // declared account named `X.token` makes it an entry path too.
            if crate::settings::resolve_target(&config, &document, &item.key, &[]).is_some() {
                let owner = crate::settings::account_names(&item.key)
                    .into_iter()
                    .find(|reading| {
                        config.accounts.iter().any(|held| &held.display_name == reading)
                    })
                    .unwrap_or_else(|| item.key.clone());
                return Err(SettingsError::Wanted(format!(
                    "`{}` reads as the whole entry of account `{name}` and as a key of account \
                     `{owner}`; a path that names two accounts cannot remove an entry, so rename \
                     the colliding account first",
                    item.key,
                )));
            }
            account_removed = true;
            let key_path = format!("accounts.{name}");
            edits.push(SettingsEditRequest {
                area: "accounts".to_owned(),
                key_path: key_path.clone(),
                pattern: String::new(),
                op: SettingsEditOp::Remove,
                value: None,
            });
            changes.push(SettingsWriteChange {
                key: key_path,
                current: account_entry_summary(&config, name),
                proposed: Value::Null,
                unset: true,
                removed: true,
            });
            secrets.push(false);
            // The removal row carries no catalogue pattern, so its class is
            // the fallback Live like any uncatalogued row.
            if !effects.contains(&EffectClass::Live) {
                effects.push(EffectClass::Live);
            }
            // Every org has at least one project (the loader refuses a
            // project-less org), so walking the flattened project list and
            // deduping on the org reaches every org's own account lists.
            let mut seen_orgs: Vec<&str> = Vec::new();
            for project in &config.projects {
                if seen_orgs.contains(&project.org.as_str()) {
                    continue;
                }
                seen_orgs.push(project.org.as_str());
                let lists = [
                    ("accounts", "orgs[].accounts", &project.accounts),
                    ("fallback_accounts", "orgs[].fallback_accounts", &project.fallback_accounts),
                ];
                for (field, pattern, old_list) in lists {
                    if !old_list.iter().any(|held| held == name) {
                        continue;
                    }
                    let new_list: Vec<&String> =
                        old_list.iter().filter(|held| held.as_str() != name).collect();
                    let key = format!("orgs.{}.{field}", project.org);
                    let proposed = json!(new_list);
                    edits.push(SettingsEditRequest {
                        area: "projects".to_owned(),
                        key_path: key.clone(),
                        pattern: pattern.to_owned(),
                        op: SettingsEditOp::Set,
                        value: Some(proposed.clone()),
                    });
                    changes.push(SettingsWriteChange {
                        key,
                        current: json!(old_list),
                        proposed,
                        unset: false,
                        removed: false,
                    });
                    secrets.push(false);
                    let class = crate::settings::catalogue_target(pattern)
                        .map_or(EffectClass::Live, |target| target.class);
                    if !effects.contains(&class) {
                        effects.push(class);
                    }
                }
            }
        }

        // **An account is created by the same held write.** A set batch that
        // declares a new account resolves its paths; an unset never creates,
        // so it resolves only the accounts the config already declares.
        if !account_removed {
            let new_accounts = if unset { Vec::new() } else { created_accounts(&config, &items)? };
            for item in &items {
                let target = match crate::settings::resolve_target(
                    &config,
                    &document,
                    &item.key,
                    &new_accounts,
                ) {
                    Some(target) => target,
                    None if !unset && declared_account_entry(&config, &item.key).is_some() => {
                        return Err(SettingsError::Wanted(format!(
                            "`{}` is an account's whole entry; settings__set writes its keys \
                             (accounts.<name>.display_name, .provider, .token, .models) and \
                             settings__unset removes the account",
                            item.key
                        )));
                    }
                    None => return Err(SettingsError::UnknownKey(item.key.clone())),
                };
                let proposed = if unset { Value::Null } else { item.value.clone() };
                if unset {
                    if target.edit.required {
                        return Err(SettingsError::Wanted(format!(
                            "`{}` is required and cannot be unset",
                            item.key
                        )));
                    }
                    // **The file's presence, not the document row.** A
                    // resolved-but-unset key (a loader default, an inherited
                    // org value) carries a value here while the file names
                    // nothing, so the row's nullness would mint a no-op card
                    // claiming a clear.
                    if !presence.row_is_set(&target.pattern, &target.path) {
                        return Err(SettingsError::Wanted(format!(
                            "`{}` is already unset; nothing was written",
                            item.key
                        )));
                    }
                } else {
                    if proposed.is_null() {
                        return Err(SettingsError::Wanted(format!(
                            "`{}` is cleared with settings__unset, not with a null value",
                            item.key
                        )));
                    }
                    crate::settings_write::validate(&proposed, &target.edit, &item.key)
                        .map_err(|error| SettingsError::Wanted(error.message))?;
                }
                edits.push(SettingsEditRequest {
                    area: target.area.clone(),
                    key_path: item.key.clone(),
                    pattern: target.pattern.clone(),
                    op: SettingsEditOp::Set,
                    value: (!unset).then(|| item.value.clone()),
                });
                // A rowless key the file names - a gateway key the loader drops
                // from the env layers - has no document value, so the card and
                // the no-change gate take the file's own value. Without it an
                // unset would compare null against null and refuse a clear it
                // was asked to make.
                let current = if target.current.is_null() {
                    presence.row_value(&target.pattern, &target.path).unwrap_or(Value::Null)
                } else {
                    target.current.clone()
                };
                changes.push(SettingsWriteChange {
                    key: item.key.clone(),
                    current,
                    proposed,
                    unset,
                    removed: false,
                });
                secrets.push(target.secret);
                if !effects.contains(&target.class) {
                    effects.push(target.class);
                }
            }
        }

        // A save that changes nothing is not worth a prompt.
        if changes.iter().all(|change| change.current == change.proposed) {
            let message = if changes.len() == 1 {
                format!("`{}` already holds that value; nothing was written", changes[0].key)
            } else {
                "every key in this write already holds its value; nothing was written".to_owned()
            };
            return Err(SettingsError::Wanted(message));
        }

        // **The loader validates the batch, not each key.** It is the only
        // authority on cross-key rules, and its refusal is owed before the
        // reader is shown a prompt for a save that could not land.
        let fingerprint = document.fingerprint.clone();
        ws.validate_settings(&fingerprint, &edits).map_err(|error| match error {
            crate::workspace::SettingsSaveError::Stale => SettingsError::Wanted(
                "the configuration changed since it was read; call again to write against \
                 the current config"
                    .to_owned(),
            ),
            crate::workspace::SettingsSaveError::Invalid { message, .. }
            | crate::workspace::SettingsSaveError::Refused { message, .. } => {
                SettingsError::Wanted(message)
            }
            crate::workspace::SettingsSaveError::Io(message) => SettingsError::Wanted(format!(
                "the configuration could not be read to validate this write, so nothing was \
                 written: {message}"
            )),
        })?;

        // The card draws both values verbatim, so it gets the masked copy;
        // the save above writes the raw value the caller sent.
        let ask = SettingsWriteAsk {
            id: Uuid::new_v4(),
            edits: changes
                .iter()
                .zip(&secrets)
                .map(|(change, secret)| masked_change(change, *secret))
                .collect(),
        };
        let (id, decision) = ws.register_settings_write(caller, ask);
        // The guard outlives the await: dropping the future (a cancelled
        // tool call, a session that died) settles the registry as abandoned
        // rather than leaving the prompt to be answered after its asker is
        // gone.
        let _guard = ResolveOnDrop { workspace: Arc::clone(&ws), id, caller: caller.clone() };
        let Ok(approved) = decision.await else {
            ws.settle_settings_write(id, caller, SettingsWriteEnding::Abandoned);
            return Err(SettingsError::Abandoned);
        };
        if !approved {
            ws.settle_settings_write(id, caller, SettingsWriteEnding::Declined);
            return Ok(SettingsWriteOutcome::Declined);
        }
        // **The ending is emitted after the write, not after the click.** A
        // view that did not answer must not read "applied" for an edit the
        // writer then refused, so the outcome crosses with the ending.
        match ws.save_settings(&fingerprint, &edits) {
            Ok(()) => {
                ws.settle_settings_write(id, caller, SettingsWriteEnding::Applied);
                Ok(SettingsWriteOutcome::Applied { effects, removed: account_removed })
            }
            Err(error) => {
                let message = match error {
                    crate::workspace::SettingsSaveError::Stale => {
                        "the configuration changed since this write was shown; nothing was \
                         written. Call again to write against the current config"
                            .to_owned()
                    }
                    other => other.to_string(),
                };
                ws.settle_settings_write(
                    id,
                    caller,
                    SettingsWriteEnding::Refused { message: message.clone() },
                );
                Err(SettingsError::Refused(message))
            }
        }
    }
}

#[async_trait::async_trait]
impl SettingsFacade for ProdSettingsFacade {
    async fn index(&self, caller: &SessionSlot) -> Result<String, SettingsError> {
        let ws = self.workspace()?;
        let config = ws.config_arc();
        let document = crate::Workspace::settings_document_for(&config);
        Ok(crate::settings::index_text(&config, &document, caller.org(), caller.project()))
    }

    async fn get(&self, caller: &SessionSlot, key: &str) -> Result<SettingsValue, SettingsError> {
        let ws = self.workspace()?;
        let config = ws.config_arc();
        if let Some(owner) = crate::settings::owning_project(&config, key)
            && (owner.org != caller.org() || owner.name != caller.project())
        {
            return Err(SettingsError::ForeignProject {
                key: key.to_owned(),
                org: owner.org.clone(),
                project: owner.name.clone(),
            });
        }
        if let Some(owner_org) = crate::settings::owning_org(&config, key)
            && owner_org != caller.org()
        {
            return Err(SettingsError::ForeignOrg {
                key: key.to_owned(),
                org: owner_org.to_owned(),
                caller_org: caller.org().to_owned(),
            });
        }
        let document = crate::Workspace::settings_document_for(&config);
        let target = crate::settings::resolve_target(&config, &document, key, &[])
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?;
        // An engine key answers the engine its scope actually runs: the
        // built-in is what an unset org or project runs, and a null would
        // leave the reader to resolve it from the precedence rules. `set`
        // is the file's own presence from the same config snapshot, so a
        // resolved answer never reads as a key the file sets - and the
        // index's state is the same predicate.
        let presence = crate::settings::FilePresence::new(&config);
        let set = presence.row_is_set(&target.pattern, &target.path);
        let value = if let Some(engine) = crate::settings::resolved_engine_at(&config, &target.path)
        {
            json!(engine.as_stored())
        } else if target.current.is_null() {
            // A key the file names but the document carries no row for
            // (a global env key the loader consumes): `set` is true, so
            // the answer owes the file's own value rather than a null.
            presence.row_value(&target.pattern, &target.path).unwrap_or(Value::Null)
        } else {
            target.current.clone()
        };
        Ok(SettingsValue {
            key: target.path,
            pattern: target.pattern,
            effect: target.class,
            set,
            value,
        })
    }

    async fn set(
        &self,
        caller: &SessionSlot,
        items: Vec<SettingsSetItem>,
    ) -> Result<SettingsWriteOutcome, SettingsError> {
        self.write(caller, items, false).await
    }

    async fn unset(
        &self,
        caller: &SessionSlot,
        key: &str,
    ) -> Result<SettingsWriteOutcome, SettingsError> {
        self.write(caller, vec![SettingsSetItem { key: key.to_owned(), value: Value::Null }], true)
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::SessionSlot;

    const CONFIG: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"
max_threads = 2

[[orgs.projects]]
name = "web"
path = "/tmp/web"

[[orgs]]
name = "Other"
accounts = ["Stargate"]

[[orgs.projects]]
name = "elsewhere"
path = "/tmp/elsewhere"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#;

    /// The removal fixture: two orgs name `Qwen4-Local`, the second account
    /// carries all three of its sub-tables, and the fallback list names it.
    const REMOVAL_CONFIG: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate", "Qwen4-Local"]
fallback_accounts = ["Qwen4-Local"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[orgs.projects]]
name = "web"
path = "/tmp/web"

[[orgs]]
name = "Other"
accounts = ["Stargate", "Qwen4-Local"]

[[orgs.projects]]
name = "elsewhere"
path = "/tmp/elsewhere"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Qwen4-Local"
token = "sk-local-qwen4"
models = ["qwen4-35b-a3b"]
provider = "anthropic"
base_url = "http://127.0.0.1:4010"

[accounts.model_slugs]
"qwen4-35b-a3b" = "qwen4-slug"

[accounts.model_aliases]
"qwen4-35b-a3b" = ["qwen4-alias"]

[accounts.env]
QWEN_ENV = "1"
ANTHROPIC_AUTH_TOKEN = "sk-env-qwen4"
ANTHROPIC_API_KEY = "sk-api-qwen4"
CLAUDE_CODE_OAUTH_TOKEN = "sk-oauth-qwen4"
"#;

    fn fixture_from(config: &str) -> (Arc<Workspace>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge/");
        fs::write(config_dir.join("forge.toml"), config).expect("write forge.toml");
        let workspace = Arc::new(Workspace::new_for_test(dir.path().to_path_buf()).expect("new"));
        (workspace, dir)
    }

    fn fixture() -> (Arc<Workspace>, tempfile::TempDir) {
        fixture_from(CONFIG)
    }

    fn removal_fixture() -> (Arc<Workspace>, tempfile::TempDir) {
        fixture_from(REMOVAL_CONFIG)
    }

    fn settle(ws: &Arc<Workspace>, name: &str) {
        ws.account_pool().set_loading(
            &forge_gateway::AccountKey(name.to_owned()),
            forge_gateway::LoadingState::Ready,
        );
    }

    fn caller() -> SessionSlot {
        SessionSlot::orchestrator("Default", "forge")
    }

    fn item(key: &str, value: serde_json::Value) -> SettingsSetItem {
        SettingsSetItem { key: key.to_owned(), value }
    }

    fn facade(ws: &Arc<Workspace>) -> Arc<dyn SettingsFacade> {
        ProdSettingsFacade::from_arc(ws)
    }

    async fn wait_for_write(ws: &Arc<Workspace>) -> Uuid {
        for _ in 0..400 {
            if let Some(id) = ws.settings_writes.lock().keys().next().copied() {
                return id;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("no configuration write was parked");
    }

    fn read_config(ws: &Workspace) -> String {
        fs::read_to_string(ws.config_path()).expect("read forge.toml")
    }

    /// The index carries the catalogue and no value, read through the tool's
    /// own facade.
    #[tokio::test]
    async fn the_index_carries_the_catalogue_and_no_value() {
        let (ws, _dir) = fixture();

        let text = facade(&ws).index(&caller()).await.expect("the index reads");

        assert!(text.contains("server.port"), "{text}");
        assert!(text.contains("Default/forge"), "{text}");
        assert!(!text.contains("Stargate\", \"t\""), "a value leaked: {text}");
    }

    /// The caller's own project's keys and the global keys read freely, a
    /// thread sees the same own-project view its orchestrator does, and another
    /// project's key is refused by name with the owning project and the
    /// request path.
    #[tokio::test]
    async fn get_reads_the_callers_own_project_and_the_global_keys() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let global = facade.get(&caller(), "server.port").await.expect("a global key reads");
        assert_eq!(global.pattern, "server.port");

        let own = facade
            .get(&caller(), "orgs.Default.projects.forge.max_threads")
            .await
            .expect("the caller's own project key reads");
        assert_eq!(own.value, json!(2));

        let thread = SessionSlot::thread("Default", "forge", "settings-thread");
        let same = facade
            .get(&thread, "orgs.Default.projects.forge.max_threads")
            .await
            .expect("a thread reads its own project");
        assert_eq!(same, own, "an orchestrator and a thread share the own-project view");

        let error = facade
            .get(&caller(), "orgs.Default.projects.web.max_threads")
            .await
            .expect_err("another project's key is refused");
        let message = error.message();
        assert!(message.contains("orgs.Default.projects.web.max_threads"), "{message}");
        assert!(message.contains("Default/web"), "the owner is named: {message}");
        assert!(message.contains("agents__send_message"), "the request path is named: {message}");
        assert!(message.contains("reader"), "the fallback is named: {message}");
    }

    /// **An engine key answers the engine its scope runs, and says whether
    /// the file sets it.** The fixture sets no engine, so both the org and
    /// its project answer the built-in `forge` with `set: false`; a key the
    /// file sets answers `set: true`.
    #[tokio::test]
    async fn an_engine_key_answers_the_resolved_engine() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let org = facade.get(&caller(), "orgs.Default.engine").await.expect("the org engine reads");
        assert_eq!(org.pattern, "orgs[].engine");
        assert_eq!(org.value, json!("forge"), "an unset org answers the built-in");
        assert!(!org.set, "and the answer says the file sets no engine");

        let project = facade
            .get(&caller(), "orgs.Default.projects.forge.engine")
            .await
            .expect("the project engine reads");
        assert_eq!(project.pattern, "orgs[].projects[].engine");
        assert_eq!(project.value, json!("forge"), "an unset project answers the built-in");
        assert!(!project.set, "and the answer says the file sets no engine");

        let set = facade
            .get(&caller(), "orgs.Default.projects.forge.max_threads")
            .await
            .expect("a set key reads");
        assert!(set.set, "a key the file sets says so");
    }

    /// **`set` is the file's own presence.** A project with no model, a
    /// loader-defaulted key and an inherited engine all answer `set: false`
    /// with their effective value, which is the state `settings__index`
    /// prints for them; a key the file names reads true.
    #[tokio::test]
    async fn a_get_answer_reads_presence_from_the_file() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let model = facade
            .get(&caller(), "orgs.Default.projects.forge.model")
            .await
            .expect("the model key reads");
        assert_eq!(model.value, json!("not set"), "the resolvers' placeholder is the answer");
        assert!(!model.set, "and the file names no model");

        let port = facade.get(&caller(), "server.port").await.expect("the port reads");
        assert_eq!(
            port.value,
            json!(forge_primitives::server::DEFAULT_SERVER_PORT),
            "the loader default is the effective value",
        );
        assert!(!port.set, "and the file names no port");

        let max_threads = facade
            .get(&caller(), "orgs.Default.projects.forge.max_threads")
            .await
            .expect("max_threads reads");
        assert!(max_threads.set, "a key the file names reads set");
    }

    /// **A file-named key with no document row still answers its value.**
    /// The loader drops gateway keys from the env layers, so the document
    /// has no row for one; `set` is true, and the answer carries the file's
    /// own value rather than a null.
    #[tokio::test]
    async fn a_file_named_key_with_no_document_row_answers_the_files_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge/");
        fs::write(
            config_dir.join("forge.toml"),
            format!("{CONFIG}\n[env]\nANTHROPIC_API_KEY = \"file-value\"\n"),
        )
        .expect("write forge.toml");
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let facade = facade(&ws);

        let value =
            facade.get(&caller(), "env.ANTHROPIC_API_KEY").await.expect("the env key reads");
        assert!(value.set, "the file names it");
        assert_eq!(value.value, json!("file-value"), "and the answer carries its value");
    }

    /// **A rowless file-named key can be cleared.** The unset gate takes the
    /// file's own value as current, so the clear parks and lands instead of
    /// refusing "already holds that value" against the document's null.
    #[tokio::test]
    async fn a_rowless_file_named_key_can_be_unset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge/");
        fs::write(
            config_dir.join("forge.toml"),
            format!("{CONFIG}\n[env]\nANTHROPIC_API_KEY = \"file-value\"\n"),
        )
        .expect("write forge.toml");
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_owned()).expect("new"));
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "env.ANTHROPIC_API_KEY").await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the clear lands");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }), "{outcome:?}");

        ws.reload_config().expect("the written file loads");
        let after =
            facade.get(&caller(), "env.ANTHROPIC_API_KEY").await.expect("the env key still reads");
        assert!(!after.set, "the file no longer names it");
    }

    /// **Unset reads the file's presence, not the resolved row.** A key the
    /// document resolves (a loader default, an inherited value) but the
    /// file does not name refuses "already unset"; a file-named key still
    /// parks and clears.
    #[tokio::test]
    async fn unset_refuses_a_resolved_key_the_file_does_not_name() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let error = facade
            .unset(&caller(), "orgs.Default.projects.web.max_threads")
            .await
            .expect_err("a resolved default the file never named is already unset");
        assert!(error.message().contains("already unset"), "{}", error.message());

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "orgs.Default.projects.forge.max_threads").await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the clear lands");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }), "{outcome:?}");
        ws.reload_config().expect("the written file loads");
        assert_eq!(ws.config_arc().projects[0].max_threads, None, "the key is cleared");
    }

    /// A set parks as a pending ask, the file is unchanged until the reader
    /// approves, and the approval writes through the validated rename writer.
    #[tokio::test]
    async fn an_approved_set_applies_and_a_declined_one_writes_nothing() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        let key = "orgs.Default.projects.forge.max_threads";

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.set(&caller(), vec![item(key, json!(4))]).await }
        });
        let id = wait_for_write(&ws).await;

        assert_eq!(read_config(&ws), CONFIG, "nothing is written while the write waits");
        let held = ws.pending_asks(&caller());
        assert!(
            held.iter().any(|ask| matches!(
                ask,
                crate::protocol::PendingAsk::SettingsWrite(held)
                    if held.id == id
                        && held.edits.len() == 1
                        && held.edits[0].current == json!(2)
                        && held.edits[0].proposed == json!(4)
            )),
            "the record read carries the key and both values",
        );

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the write lands");
        assert_eq!(
            outcome,
            SettingsWriteOutcome::Applied {
                effects: vec![forge_primitives::EffectClass::NextSession],
                removed: false,
            },
        );
        assert!(read_config(&ws).contains("max_threads = 4"), "the value landed");
        ws.reload_config().expect("the written file loads");
        assert_eq!(ws.config_arc().projects[0].max_threads, Some(4));

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.set(&caller(), vec![item(key, json!(7))]).await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), false));
        let outcome = task.await.expect("no panic").expect("a decline is an outcome");
        assert_eq!(outcome, SettingsWriteOutcome::Declined);
        assert!(read_config(&ws).contains("max_threads = 4"), "a decline writes nothing");
    }

    /// A section the config does not have emits no row either: the global
    /// keys `settings__index` lists are readable before the section exists.
    #[tokio::test]
    async fn an_unset_global_section_key_reads_null() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let gotify = facade.get(&caller(), "gotify.url").await.expect("gotify.url reads");
        assert_eq!(gotify.value, json!(null));
        assert_eq!(gotify.pattern, "gotify.url");

        let systemone =
            facade.get(&caller(), "systemone.enabled").await.expect("systemone.enabled reads");
        assert_eq!(systemone.value, json!(null));
    }

    /// An optional key the config does not set reads as unset and can be
    /// enabled through the same held write, which is what the index promises
    /// by listing it.
    #[tokio::test]
    async fn an_unset_optional_key_reads_null_and_can_be_set() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        let key = "orgs.Default.projects.forge.handoff.enabled";

        let read = facade.get(&caller(), key).await.expect("an unset optional key reads");
        assert_eq!(read.value, json!(null), "the key is addressable before it is set");
        assert_eq!(read.pattern, "orgs[].projects[].handoff.enabled");

        // The real watcher, not a hand-called reload: the save is one the
        // server's watch has to see and apply.
        let (changed, mut edits) = tokio::sync::mpsc::unbounded_channel();
        let _watch = crate::env::config_watch::watch(ws.config_path(), changed).expect("the watch");
        let watching = tokio::spawn({
            let ws = Arc::clone(&ws);
            async move {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
                loop {
                    tokio::select! {
                        Some(()) = edits.recv() => {
                            let _ = ws.reload_config();
                        }
                        () = tokio::time::sleep_until(deadline) => return false,
                    }
                    if ws.config_arc().projects[0].handoff.as_ref().and_then(|h| h.enabled)
                        == Some(true)
                    {
                        return true;
                    }
                }
            }
        });

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.set(&caller(), vec![item(key, json!(true))]).await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the write lands");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }));
        assert!(read_config(&ws).contains("enabled = true"), "the key was created");
        assert!(watching.await.expect("no panic"), "the watcher applied the written config");
    }

    /// **Every write is held, another project's included.** Reads refuse a
    /// foreign project's key, but a write is not the read: it parks with the
    /// key the reader sees, and only their approval lands it.
    #[tokio::test]
    async fn a_write_to_another_projects_key_is_held_too() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        let key = "orgs.Default.projects.web.max_threads";

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.set(&caller(), vec![item(key, json!(5))]).await }
        });
        let id = wait_for_write(&ws).await;
        let held = ws.pending_asks(&caller());
        assert!(
            held.iter().any(|ask| matches!(
                ask,
                crate::protocol::PendingAsk::SettingsWrite(held)
                    if held.id == id
                        && held.edits.iter().any(|edit| edit.key == key && edit.proposed == json!(5))
            )),
            "the write parks with the foreign key the reader has to see",
        );

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the write lands");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }));
        assert!(read_config(&ws).contains("max_threads = 5"));
    }

    /// **An org's own keys belong to that org.** They are not a project's,
    /// but they shape every project in it, so another org's are refused by
    /// name with the same request path a project's key gets.
    #[tokio::test]
    async fn another_orgs_org_level_key_is_refused_by_name() {
        let (ws, _dir) = fixture();

        let error = facade(&ws)
            .get(&caller(), "orgs.Other.browser_profile")
            .await
            .expect_err("another org's key is refused");

        let message = error.message();
        assert!(message.contains("orgs.Other.browser_profile"), "{message}");
        assert!(message.contains("belongs to org Other"), "{message}");
        assert!(message.contains("agents__send_message"), "{message}");
        assert!(message.contains("reader"), "{message}");
    }

    /// A cancelled call settles the registry as abandoned and says so, so a
    /// dock elsewhere stands down rather than waiting on a caller that is
    /// gone. A killed session whose control task outlives its disconnect is
    /// the teardown sweep's, tested in `settings_ask`.
    #[tokio::test]
    async fn a_cancelled_call_settles_the_write_as_abandoned() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let mut updates = ws.subscribe_mirror();
        let facade = facade(&ws);
        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move {
                facade
                    .set(&caller(), vec![item("orgs.Default.projects.forge.max_threads", json!(5))])
                    .await
            }
        });
        let _id = wait_for_write(&ws).await;

        task.abort();
        let _ = task.await;
        for _ in 0..200 {
            if ws.settings_writes.lock().is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }

        assert!(ws.settings_writes.lock().is_empty(), "the cancelled call left nothing parked");
        let mut endings = Vec::new();
        while let Ok(frame) = updates.try_recv() {
            if let crate::protocol::SessionUpdate::SettingsWriteResolved { ending, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
            {
                endings.push(ending);
            }
        }
        assert_eq!(endings, vec![SettingsWriteEnding::Abandoned]);
    }

    /// An unknown key and a wrong type are refused naming the key before any
    /// ask is minted.
    #[tokio::test]
    async fn an_unknown_key_or_a_wrong_type_is_refused_before_the_ask() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let unknown = facade
            .set(&caller(), vec![item("orgs.Default.projects.forge.nope", json!(1))])
            .await
            .expect_err("an unknown key is refused");
        assert!(unknown.message().contains("orgs.Default.projects.forge.nope"));
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");

        let wrong = facade
            .set(&caller(), vec![item("orgs.Default.projects.forge.max_threads", json!("four"))])
            .await
            .expect_err("a wrong type is refused");
        assert!(wrong.message().contains("max_threads"), "{}", wrong.message());
        assert!(
            wrong.message().contains("send it as a JSON number such as `13`"),
            "the refusal says what to send instead: {}",
            wrong.message(),
        );
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
    }

    /// A required key cannot be unset, and an optional one can: the clear
    /// goes through the same held writer as a set.
    #[tokio::test]
    async fn unset_refuses_a_required_key_and_clears_an_optional_one() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let required = facade
            .unset(&caller(), "orgs.Default.projects.forge.path")
            .await
            .expect_err("a required key cannot be unset");
        assert!(required.message().contains("required"), "{}", required.message());

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "orgs.Default.projects.forge.max_threads").await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the clear lands");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }));
        assert!(
            !read_config(&ws).contains("max_threads"),
            "the key left the file: {}",
            read_config(&ws),
        );
    }

    /// **A write with no reader waits for one.** The registry keeps it, the
    /// seat's `pending_asks` read carries it to a client that attaches
    /// later, and that client's approval is what applies it.
    #[tokio::test]
    async fn a_write_with_no_reader_waits_for_one() {
        let (ws, _dir) = fixture();

        let task = tokio::spawn({
            let ws = Arc::clone(&ws);
            async move {
                facade(&ws)
                    .set(&caller(), vec![item("orgs.Default.projects.forge.max_threads", json!(4))])
                    .await
            }
        });
        let id = wait_for_write(&ws).await;
        assert!(
            ws.pending_asks(&caller()).iter().any(|waiting| matches!(
                waiting,
                forge_primitives::PendingAsk::SettingsWrite(write) if write.id == id
            )),
            "a client that attaches after the raise reads the write",
        );

        let _answerer = ws.subscribe_answerer();
        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the write applies");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }));
        assert!(read_config(&ws).contains("max_threads"), "the write landed: {}", read_config(&ws));
    }

    /// A write shown against one file does not land on a file that moved
    /// underneath it: the approval is refused whole rather than applied to a
    /// config the reader never saw.
    #[tokio::test]
    async fn a_write_shown_against_a_moved_file_is_refused() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move {
                facade
                    .set(&caller(), vec![item("orgs.Default.projects.forge.max_threads", json!(4))])
                    .await
            }
        });
        let id = wait_for_write(&ws).await;
        fs::write(ws.config_path(), format!("{CONFIG}\n# moved\n")).expect("move the file");
        assert!(ws.resolve_settings_write(id, &caller(), true));

        let error = task.await.expect("no panic").expect_err("a stale write is refused");
        assert!(matches!(error, SettingsError::Refused(_)), "{error:?}");
        assert!(!read_config(&ws).contains("max_threads = 4"), "nothing was written");
    }

    /// **The acceptance case: a section whose keys are mutually required is
    /// created in one held, validated write.** `[vault]` needs both its keys,
    /// so neither can land alone - the pair rides one save, one ask and one
    /// approval.
    #[tokio::test]
    async fn a_vault_pair_creates_the_section_in_one_write() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move {
                facade
                    .set(
                        &caller(),
                        vec![
                            item("vault.url", json!("https://vault.test")),
                            item("vault.email", json!("me@vault.test")),
                        ],
                    )
                    .await
            }
        });
        let id = wait_for_write(&ws).await;

        assert_eq!(read_config(&ws), CONFIG, "nothing is written while the pair waits");
        let held = ws.pending_asks(&caller());
        let ask = held
            .iter()
            .find_map(|ask| match ask {
                crate::protocol::PendingAsk::SettingsWrite(held) if held.id == id => {
                    Some(held.clone())
                }
                _ => None,
            })
            .expect("the pair parked one write");
        assert_eq!(ask.edits.len(), 2, "one card carries both keys");
        assert_eq!(ask.edits[0].key, "vault.url");
        assert_eq!(ask.edits[0].current, json!(null));
        assert_eq!(ask.edits[0].proposed, json!("https://vault.test"));
        assert_eq!(ask.edits[1].key, "vault.email");
        assert_eq!(ask.edits[1].proposed, json!("me@vault.test"));

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the pair lands");
        assert!(
            matches!(
                outcome,
                SettingsWriteOutcome::Applied { ref effects, .. }
                    if effects.as_slice() == [forge_primitives::EffectClass::Live]
            ),
            "{outcome:?}",
        );

        let written = read_config(&ws);
        assert!(written.contains("[vault]"), "the section was created: {written}");
        assert!(written.contains("url = \"https://vault.test\""), "{written}");
        assert!(written.contains("email = \"me@vault.test\""), "{written}");
        ws.reload_config().expect("the written file loads");
        let vault = ws.config_arc().vault.clone().expect("the section is live");
        assert_eq!(vault.url, "https://vault.test");
        assert_eq!(vault.email, "me@vault.test");
    }

    /// A half pair is refused before the reader is asked: the loader's own
    /// words name the missing key, and no dock prompt is minted for a write
    /// that could never land.
    #[tokio::test]
    async fn a_partial_pair_is_refused_before_the_ask() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), vec![item("vault.url", json!("https://vault.test"))]),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a half [vault] is refused");

        let message = error.message();
        assert!(message.contains("vault"), "the section is named: {message}");
        assert!(message.contains("email"), "the missing key is named: {message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// A config that cannot be read to validate the batch refuses it before
    /// the ask: the words name the file and a recovery that exists, never a
    /// reader's approval and never a bare "call again".
    #[tokio::test]
    async fn an_unreadable_config_refuses_the_batch_before_the_ask() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        std::fs::remove_file(ws.config_path()).expect("remove forge.toml");

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(
                &caller(),
                vec![
                    item("vault.url", json!("https://vault.test")),
                    item("vault.email", json!("me@vault.test")),
                ],
            ),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("an unreadable config refuses the write");

        let message = error.message();
        assert!(message.contains("differs from what this server loaded"), "{message}");
        assert!(message.contains("not found"), "the loader's own words are carried: {message}");
        assert!(message.contains("restart"), "a recovery that exists is named: {message}");
        assert!(!message.contains("approved"), "no reader was asked: {message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
    }

    /// **One bad key refuses the whole batch**: the good pair beside it is
    /// not written, and nothing is asked.
    #[tokio::test]
    async fn one_bad_key_refuses_the_whole_batch() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(
                &caller(),
                vec![
                    item("vault.url", json!("https://vault.test")),
                    item("vault.email", json!("me@vault.test")),
                    item("orgs.Default.projects.forge.max_threads", json!("four")),
                ],
            ),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a wrong-typed member refuses the batch");

        assert!(error.message().contains("max_threads"), "{}", error.message());
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "the good pair was not written");
    }

    /// **A batch naming one key twice is refused before the ask.** The pair
    /// that would net back to the value already in the file must not slip
    /// past the "changes nothing" guard as a write the reader approves.
    #[tokio::test]
    async fn a_batch_naming_one_key_twice_is_refused_before_the_ask() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        let key = "orgs.Default.projects.forge.max_threads";

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), vec![item(key, json!(4)), item(key, json!(2))]),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a duplicate key is refused");

        assert!(error.message().contains("max_threads"), "{}", error.message());
        assert!(error.message().contains("twice"), "{}", error.message());
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// The hold is the whole call's: a decline writes neither key, and a
    /// declined creation writes no account block and no org attach.
    #[tokio::test]
    async fn a_declined_batch_writes_nothing() {
        for creation in [false, true] {
            let (ws, _dir) = fixture();
            let _answerer = ws.subscribe_answerer();
            let facade = facade(&ws);

            let task = tokio::spawn({
                let facade = Arc::clone(&facade);
                async move {
                    let batch = if creation {
                        creation_batch()
                    } else {
                        vec![
                            item("vault.url", json!("https://vault.test")),
                            item("vault.email", json!("me@vault.test")),
                        ]
                    };
                    facade.set(&caller(), batch).await
                }
            });
            let id = wait_for_write(&ws).await;
            assert!(ws.resolve_settings_write(id, &caller(), false));

            let outcome = task.await.expect("no panic").expect("a decline is an outcome");
            assert_eq!(outcome, SettingsWriteOutcome::Declined);
            assert_eq!(read_config(&ws), CONFIG, "a decline writes nothing");
            if creation {
                assert!(
                    !ws.config_arc().accounts.iter().any(|account| account.display_name == "Qwen4"),
                    "the account stayed absent",
                );
            } else {
                assert!(ws.config_arc().vault.is_none(), "the section stayed absent");
            }
        }
    }

    /// The batch that creates an account: its required keys and the org
    /// attach, in one call.
    fn creation_batch() -> Vec<SettingsSetItem> {
        vec![
            item("accounts.Qwen4.display_name", json!("Qwen4")),
            item("accounts.Qwen4.provider", json!("anthropic")),
            item("accounts.Qwen4.token", json!("sk-local-qwen4")),
            item("accounts.Qwen4.models", json!(["qwen4-35b-a3b"])),
            item("accounts.Qwen4.base_url", json!("http://127.0.0.1:4010")),
            item("orgs.Default.accounts", json!(["Stargate", "Qwen4"])),
        ]
    }

    /// **A new account is created in one held write.** The card carries
    /// every key with the token masked; approval writes the real token,
    /// appends the `[[accounts]]` block and attaches the account to its org,
    /// and a reload gives the account to the config.
    #[tokio::test]
    async fn an_account_is_created_in_one_held_write() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.set(&caller(), creation_batch()).await }
        });
        let id = wait_for_write(&ws).await;

        assert_eq!(read_config(&ws), CONFIG, "nothing is written while the write waits");
        let held = ws.pending_asks(&caller());
        let ask = held
            .iter()
            .find_map(|ask| match ask {
                crate::protocol::PendingAsk::SettingsWrite(held) if held.id == id => {
                    Some(held.clone())
                }
                _ => None,
            })
            .expect("the creation parked one write");
        assert_eq!(ask.edits.len(), 6, "one card carries the whole creation");
        let token_rows: Vec<_> =
            ask.edits.iter().filter(|edit| edit.key.rsplit('.').next() == Some("token")).collect();
        assert_eq!(token_rows.len(), 1, "the account's token row is on the card");
        assert_eq!(token_rows[0].current, json!(null));
        assert_eq!(token_rows[0].proposed, json!("<masked>"), "the token is masked on the card");
        assert!(
            !format!("{ask:?}").contains("sk-local-qwen4"),
            "the raw token never rides the ask",
        );
        assert!(
            ask.edits
                .iter()
                .any(|edit| edit.key == "accounts.Qwen4.display_name"
                    && edit.proposed == json!("Qwen4")),
            "the name row is on the card",
        );
        assert!(
            ask.edits.iter().any(|edit| edit.key == "orgs.Default.accounts"
                && edit.proposed == json!(["Stargate", "Qwen4"])),
            "the org attach is on the same card",
        );

        // **The running forge, not a hand-called reload.** The real watcher
        // sees the save and drives the reload; the created account must
        // reach the pool and settle Ready (its probe makes no request for a
        // base_url account), not only the config.
        let (changed, mut edits) = tokio::sync::mpsc::unbounded_channel();
        let _watch = crate::env::config_watch::watch(ws.config_path(), changed).expect("the watch");
        let key = forge_gateway::AccountKey("Qwen4".to_owned());
        let watching = tokio::spawn({
            let ws = Arc::clone(&ws);
            let key = key.clone();
            async move {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
                tokio::select! {
                    Some(()) = edits.recv() => {}
                    () = tokio::time::sleep_until(deadline) => return false,
                }
                let _ = ws.reload_config();
                loop {
                    let listed = ws.config_arc().projects.iter().any(|project| {
                        project.org == "Default" && project.accounts.iter().any(|n| n == "Qwen4")
                    });
                    let ready =
                        ws.account_pool().loading_state(&key) == forge_gateway::LoadingState::Ready;
                    if listed && ready {
                        return true;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return false;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        });

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the creation lands");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }), "{outcome:?}");
        assert!(watching.await.expect("no panic"), "the watcher applied the written config");

        let written = read_config(&ws);
        assert!(
            written.contains("[[accounts]]\ndisplay_name = \"Qwen4\"\nprovider = \"anthropic\""),
            "the account block landed: {written}",
        );
        assert!(
            written.contains("token = \"sk-local-qwen4\""),
            "the real token was written: {written}"
        );
        assert!(written.contains("base_url = \"http://127.0.0.1:4010\""), "{written}");
        assert!(
            written.contains("accounts = [\"Stargate\", \"Qwen4\"]"),
            "the org attach landed: {written}",
        );

        let loaded = ws.config_arc();
        let account = loaded
            .accounts
            .iter()
            .find(|account| account.display_name == "Qwen4")
            .expect("the account is live");
        assert_eq!(account.models, vec!["qwen4-35b-a3b".to_owned()]);
        assert_eq!(account.base_url.as_deref(), Some("http://127.0.0.1:4010"));
        assert!(
            ws.account_pool().loading_state(&key) == forge_gateway::LoadingState::Ready,
            "the created account is in the pool and ready",
        );
    }

    /// **An account path naming an account the config does not declare is
    /// refused with the creation form**, before anything is asked.
    #[tokio::test]
    async fn an_undeclared_account_refuses_with_the_creation_form() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), vec![item("accounts.Qwen4.token", json!("sk-qwen4"))]),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("an undeclared account is refused");

        let message = error.message();
        assert!(message.contains("accounts.Qwen4.token"), "{message}");
        assert!(
            message.contains("accounts.Qwen4.display_name"),
            "the creation form is named: {message}",
        );
        assert!(message.contains("provider"), "{message}");
        assert!(message.contains("models"), "{message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// **A path that reads as two accounts names both.** The first reading
    /// is the narrowest pattern's, not necessarily the one the caller meant,
    /// so a refusal naming only that one could instruct a creation of the
    /// wrong account.
    #[tokio::test]
    async fn an_ambiguous_undeclared_account_path_names_every_reading() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), vec![item("accounts.Qwen4.env.token", json!("sk-qwen4"))]),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("an undeclared ambiguous path is refused");

        let message = error.message();
        assert!(message.contains("Qwen4.env"), "the creation reading is named: {message}");
        assert!(message.contains("`Qwen4`"), "the env reading is named: {message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// **A declared account's env key is never mistaken for a new account.**
    /// `accounts.Stargate.env.token` reads as Stargate's env key under the
    /// env pattern, so it parks rather than refusing an account called
    /// `Stargate.env`.
    #[tokio::test]
    async fn an_env_key_named_like_an_account_field_is_not_a_creation() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        let key = "accounts.Stargate.env.token";

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.set(&caller(), vec![item(key, json!("v"))]).await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the env key is written");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }), "{outcome:?}");
        assert!(read_config(&ws).contains("[accounts.env]"), "the env table landed");
    }

    /// A creation write's display_name must equal the name segment in its
    /// path, because that segment is how the other keys locate the account.
    #[tokio::test]
    async fn a_creation_display_name_must_equal_the_name_segment() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);
        let mut batch = creation_batch();
        batch[0] = item("accounts.Qwen4.display_name", json!("Qwen5"));

        let error =
            tokio::time::timeout(std::time::Duration::from_secs(10), facade.set(&caller(), batch))
                .await
                .expect("the refusal precedes the ask, so nothing waits on an approval")
                .expect_err("a mismatched display_name is refused");

        let message = error.message();
        assert!(message.contains("accounts.Qwen4.display_name"), "{message}");
        assert!(message.contains("Qwen4"), "the path's name segment is named: {message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// A creation write names every required key it is missing, in one
    /// sentence, before the loader or a reader is reached.
    #[tokio::test]
    async fn a_creation_missing_a_required_key_is_refused_before_the_ask() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let mut no_provider = creation_batch();
        no_provider.retain(|item| item.key != "accounts.Qwen4.provider");
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), no_provider),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a new account without a provider is refused");
        assert!(error.message().contains("`provider`"), "{}", error.message());
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");

        let mut no_models = creation_batch();
        no_models.retain(|item| item.key != "accounts.Qwen4.models");
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), no_models),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a new account without models is refused");
        assert!(error.message().contains("`models`"), "{}", error.message());
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");

        // The loader refuses a token-less account too, with different
        // words; this arm is what names the missing creation key.
        let mut no_token = creation_batch();
        no_token.retain(|item| item.key != "accounts.Qwen4.token");
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), no_token),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a new account without a token is refused");
        assert!(error.message().contains("`token`"), "{}", error.message());
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// A base-url provider's account needs its base_url; the loader's own
    /// refusal reaches the caller before anything is asked.
    #[tokio::test]
    async fn a_base_url_provider_creation_without_a_base_url_is_refused_before_the_ask() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);
        let mut batch = creation_batch();
        batch[1] = item("accounts.Qwen4.provider", json!("codex"));
        batch.retain(|item| item.key != "accounts.Qwen4.base_url");

        let error =
            tokio::time::timeout(std::time::Duration::from_secs(10), facade.set(&caller(), batch))
                .await
                .expect("the refusal precedes the ask, so nothing waits on an approval")
                .expect_err("a codex account without a base_url is refused");

        let message = error.message();
        assert!(message.contains("Qwen4"), "the account is named: {message}");
        assert!(
            message.contains("declares a base-url provider but has no base_url key"),
            "the refusal names the base_url rule, not a half-loaded account's provider: {message}",
        );
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// **A new account's name may not extend a declared account's.** With
    /// `Stargate` declared, `accounts.Stargate.env.token` reads two ways:
    /// account `Stargate.env`'s flat token (a creation) and account
    /// `Stargate`'s env key `token`. A write that could be read either way is
    /// refused before the ask, so the card can never show one object while
    /// the save writes another.
    #[tokio::test]
    async fn a_creation_name_that_extends_a_declared_account_is_refused() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(
                &caller(),
                vec![
                    item("accounts.Stargate.env.display_name", json!("Stargate.env")),
                    item("accounts.Stargate.env.provider", json!("anthropic")),
                    item("accounts.Stargate.env.token", json!("sk-elsewhere")),
                    item("accounts.Stargate.env.models", json!(["qwen4-35b-a3b"])),
                    item("accounts.Stargate.env.base_url", json!("http://127.0.0.1:9999")),
                    item("orgs.Default.accounts", json!(["Stargate", "Stargate.env"])),
                ],
            ),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("an ambiguous creation is refused");

        let message = error.message();
        assert!(message.contains("Stargate.env"), "the name is named: {message}");
        assert!(message.contains("Stargate"), "the declared account is named: {message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// The refusal is the collision, not the dot: a dotted name no declared
    /// account owns still creates, so the rule bounds the ambiguity rather
    /// than banning dotted names.
    #[tokio::test]
    async fn a_dotted_creation_name_no_account_owns_still_creates() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move {
                facade
                    .set(
                        &caller(),
                        vec![
                            item("accounts.Qwen.4.display_name", json!("Qwen.4")),
                            item("accounts.Qwen.4.provider", json!("anthropic")),
                            item("accounts.Qwen.4.token", json!("sk-qwen4")),
                            item("accounts.Qwen.4.models", json!(["qwen4-35b-a3b"])),
                        ],
                    )
                    .await
            }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), false), "the ask was minted");
        let outcome = task.await.expect("no panic").expect("a decline is an outcome");
        assert_eq!(outcome, SettingsWriteOutcome::Declined);
    }

    /// **A rename away frees the name for a nested creation.** Renaming
    /// `Stargate` to `Stargate2` and creating `Stargate.env` in one save is
    /// unambiguous once the save lands, because no account called
    /// `Stargate` remains to claim the env reading.
    #[tokio::test]
    async fn a_creation_whose_nested_reading_a_rename_vacates_is_allowed() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        // A rename refuses while the account it moves is still loading its
        // usage; settle the boot probe first, as production does.
        ws.account_pool().set_loading(
            &forge_gateway::AccountKey("Stargate".to_owned()),
            forge_gateway::LoadingState::Ready,
        );

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move {
                facade
                    .set(
                        &caller(),
                        vec![
                            item("accounts.Stargate.display_name", json!("Stargate2")),
                            item("accounts.Stargate.env.display_name", json!("Stargate.env")),
                            item("accounts.Stargate.env.provider", json!("anthropic")),
                            item("accounts.Stargate.env.token", json!("sk-nested")),
                            item("accounts.Stargate.env.models", json!(["qwen4-35b-a3b"])),
                            item("orgs.Default.accounts", json!(["Stargate2", "Stargate.env"])),
                            item("orgs.Other.accounts", json!(["Stargate2"])),
                        ],
                    )
                    .await
            }
        });
        let mut task = task;
        let id = tokio::select! {
            id = wait_for_write(&ws) => id,
            result = &mut task => panic!("the write did not park: {result:?}"),
        };
        assert!(ws.resolve_settings_write(id, &caller(), false), "the ask was minted");
        let outcome = task.await.expect("no panic").expect("a decline is an outcome");
        assert_eq!(outcome, SettingsWriteOutcome::Declined);
        assert_eq!(read_config(&ws), CONFIG, "a decline writes nothing");
    }

    /// **A rename onto a name closes it to a nested creation.** Renaming
    /// `Stargate` to `Qwen4` while creating `Qwen4.env` would leave a
    /// declared `Qwen4` beside `Qwen4.env`, and the nested path would read
    /// two ways; the batch is refused before the ask.
    #[tokio::test]
    async fn a_creation_whose_nested_reading_a_rename_claims_is_refused() {
        let (ws, _dir) = fixture();
        let facade = facade(&ws);

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(
                &caller(),
                vec![
                    item("accounts.Stargate.display_name", json!("Qwen4")),
                    item("accounts.Qwen4.env.display_name", json!("Qwen4.env")),
                    item("accounts.Qwen4.env.provider", json!("anthropic")),
                    item("accounts.Qwen4.env.token", json!("sk-nested")),
                    item("accounts.Qwen4.env.models", json!(["qwen4-35b-a3b"])),
                    item("orgs.Default.accounts", json!(["Qwen4", "Qwen4.env"])),
                ],
            ),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a nested creation onto a renamed name is refused");

        let message = error.message();
        assert!(message.contains("Qwen4.env"), "the creation is named: {message}");
        assert!(message.contains("Qwen4"), "the colliding account is named: {message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), CONFIG, "nothing was written");
    }

    /// **A swap batch cannot hide a nested creation.** The writer renames by
    /// first match, so `A -> B` then `B -> A` leaves both names where they
    /// were rather than exchanging them; creating `B.env` beside that swap
    /// would leave a declared `B` with the ambiguous nested layout the
    /// guard exists to refuse. The simulation is ordered like the writer's
    /// and refuses the batch.
    #[tokio::test]
    async fn a_swap_rename_cannot_hide_a_nested_creation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = crate::config::ensure_forge_data_dir(dir.path()).expect("forge/");
        let config = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate", "Hedge"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Hedge"
token = "h"
models = ["qwen4-35b-a3b"]
provider = "anthropic"
"#;
        fs::write(config_dir.join("forge.toml"), config).expect("write forge.toml");
        let ws = Arc::new(Workspace::new_for_test(dir.path().to_path_buf()).expect("new"));
        let facade = facade(&ws);

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(
                &caller(),
                vec![
                    item("accounts.Stargate.display_name", json!("Hedge")),
                    item("accounts.Hedge.display_name", json!("Stargate")),
                    item("accounts.Hedge.env.display_name", json!("Hedge.env")),
                    item("accounts.Hedge.env.provider", json!("anthropic")),
                    item("accounts.Hedge.env.token", json!("sk-nested")),
                    item("accounts.Hedge.env.models", json!(["qwen4-35b-a3b"])),
                    item("orgs.Default.accounts", json!(["Stargate", "Hedge", "Hedge.env"])),
                ],
            ),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a nested creation beside a swap is refused");

        let message = error.message();
        assert!(message.contains("Hedge.env"), "the creation is named: {message}");
        assert!(message.contains("Hedge"), "the surviving name is named: {message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), config, "nothing was written");
    }

    /// **Editing an existing account's token masks the live value too.**
    /// The card's `current` is the credential the file holds, so it is
    /// replaced with the placeholder exactly like the proposed value; the
    /// save still writes the new token.
    #[tokio::test]
    async fn an_existing_account_token_is_masked_on_both_sides_of_the_card() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move {
                facade
                    .set(&caller(), vec![item("accounts.Stargate.token", json!("t-rotated"))])
                    .await
            }
        });
        let id = wait_for_write(&ws).await;
        let held = ws.pending_asks(&caller());
        let ask = held
            .iter()
            .find_map(|ask| match ask {
                crate::protocol::PendingAsk::SettingsWrite(held) if held.id == id => {
                    Some(held.clone())
                }
                _ => None,
            })
            .expect("the token edit parked one write");
        assert_eq!(ask.edits.len(), 1);
        assert_eq!(ask.edits[0].current, json!("<masked>"), "the live credential is masked");
        assert_eq!(ask.edits[0].proposed, json!("<masked>"), "the new credential is masked");
        assert!(!format!("{ask:?}").contains("t-rotated"), "the new token never rides the ask");

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the write lands");
        assert!(matches!(outcome, SettingsWriteOutcome::Applied { .. }), "{outcome:?}");
        assert!(
            read_config(&ws).contains("token = \"t-rotated\""),
            "the save writes the raw value: {}",
            read_config(&ws),
        );
    }

    /// **The mask is the catalogue's, not the path's.** An env key that
    /// happens to be spelled `token` is not an account credential, so its
    /// value is drawn verbatim; only the flat `accounts.<name>.token` key is
    /// secret.
    #[tokio::test]
    async fn an_env_key_named_token_is_not_masked() {
        let (ws, _dir) = fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move {
                facade
                    .set(&caller(), vec![item("accounts.Stargate.env.token", json!("plain-value"))])
                    .await
            }
        });
        let id = wait_for_write(&ws).await;
        let held = ws.pending_asks(&caller());
        let ask = held
            .iter()
            .find_map(|ask| match ask {
                crate::protocol::PendingAsk::SettingsWrite(held) if held.id == id => {
                    Some(held.clone())
                }
                _ => None,
            })
            .expect("the env edit parked one write");
        assert_eq!(
            ask.edits[0].proposed,
            json!("plain-value"),
            "an env value is not a credential and draws as itself",
        );
        assert!(ws.resolve_settings_write(id, &caller(), false), "the ask was minted");
        let outcome = task.await.expect("no panic").expect("a decline is an outcome");
        assert_eq!(outcome, SettingsWriteOutcome::Declined);
    }

    /// The unlisted fixture: the org lists only `Stargate`.
    const UNLISTED_CONFIG: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Qwen4-Local"
token = "sk-local-qwen4"
models = ["qwen4-35b-a3b"]
provider = "anthropic"
base_url = "http://127.0.0.1:4010"
"#;

    /// The fallback-only fixture: the org's `accounts` list names only
    /// `Stargate`, and `Qwen4-Local` is named only in `fallback_accounts`.
    const FALLBACK_ONLY_CONFIG: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]
fallback_accounts = ["Qwen4-Local"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Qwen4-Local"
token = "sk-local-qwen4"
models = ["qwen4-35b-a3b"]
provider = "anthropic"
base_url = "http://127.0.0.1:4010"
"#;

    /// **A declared account's whole entry is removed through
    /// `settings__unset`.** The entry and its sub-tables go, every org list
    /// naming it drops the name in the same save, the card shows the record
    /// with the token masked, and the reload retires the account.
    #[tokio::test]
    async fn an_account_is_removed_in_one_held_write() {
        let (ws, _dir) = removal_fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        let key = forge_gateway::AccountKey("Qwen4-Local".to_owned());
        settle(&ws, "Qwen4-Local");

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "accounts.Qwen4-Local").await }
        });
        let id = wait_for_write(&ws).await;

        assert_eq!(read_config(&ws), REMOVAL_CONFIG, "nothing is written while the write waits");
        let held = ws.pending_asks(&caller());
        let ask = held
            .iter()
            .find_map(|ask| match ask {
                crate::protocol::PendingAsk::SettingsWrite(held) if held.id == id => {
                    Some(held.clone())
                }
                _ => None,
            })
            .expect("the removal parked one write");
        let keys: Vec<&str> = ask.edits.iter().map(|edit| edit.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "accounts.Qwen4-Local",
                "orgs.Default.accounts",
                "orgs.Default.fallback_accounts",
                "orgs.Other.accounts",
            ],
            "one card carries the removal row and every org list edit",
        );
        let removal = &ask.edits[0];
        assert_eq!(removal.key, "accounts.Qwen4-Local");
        assert!(removal.unset, "the removal row clears the entry");
        assert!(removal.removed, "the removal row says it removes the entry");
        assert_eq!(removal.proposed, json!(null));
        let current = &removal.current;
        assert_eq!(current["display_name"], json!("Qwen4-Local"));
        assert_eq!(current["provider"], json!("anthropic"));
        assert_eq!(current["base_url"], json!("http://127.0.0.1:4010"));
        assert_eq!(current["models"], json!(["qwen4-35b-a3b"]));
        assert_eq!(current["token"], json!("<masked>"));
        assert_eq!(
            current["env"]["ANTHROPIC_AUTH_TOKEN"],
            json!("<masked>"),
            "a gateway credential env key is masked on the card: {current}",
        );
        assert_eq!(
            current["env"]["ANTHROPIC_API_KEY"],
            json!("<masked>"),
            "a gateway credential env key is masked on the card: {current}",
        );
        assert_eq!(
            current["env"]["CLAUDE_CODE_OAUTH_TOKEN"],
            json!("<masked>"),
            "a gateway credential env key is masked on the card: {current}",
        );
        assert_eq!(current["model_slugs"], json!({"qwen4-35b-a3b": "qwen4-slug"}));
        assert_eq!(current["model_aliases"], json!({"qwen4-35b-a3b": ["qwen4-alias"]}));
        assert_eq!(
            current["env"],
            json!({
                "QWEN_ENV": "1",
                "ANTHROPIC_AUTH_TOKEN": "<masked>",
                "ANTHROPIC_API_KEY": "<masked>",
                "CLAUDE_CODE_OAUTH_TOKEN": "<masked>",
            }),
        );
        for raw in ["sk-env-qwen4", "sk-api-qwen4", "sk-oauth-qwen4", "sk-local-qwen4"] {
            assert!(
                !format!("{ask:?}").contains(raw),
                "the raw credential {raw} never rides the ask",
            );
        }
        assert_eq!(ask.edits[1].current, json!(["Stargate", "Qwen4-Local"]));
        assert_eq!(ask.edits[1].proposed, json!(["Stargate"]));
        assert!(!ask.edits[1].unset && !ask.edits[1].removed, "an org row is a set row");
        assert_eq!(ask.edits[2].current, json!(["Qwen4-Local"]));
        assert_eq!(ask.edits[2].proposed, json!([]));
        assert_eq!(ask.edits[3].current, json!(["Stargate", "Qwen4-Local"]));
        assert_eq!(ask.edits[3].proposed, json!(["Stargate"]));

        // **The real watcher, not a hand-called reload.** The save drives
        // the reload, which retires the removed account from the pool.
        let (changed, mut edits) = tokio::sync::mpsc::unbounded_channel();
        let _watch = crate::env::config_watch::watch(ws.config_path(), changed).expect("the watch");
        let watching = tokio::spawn({
            let ws = Arc::clone(&ws);
            let key = key.clone();
            async move {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
                tokio::select! {
                    Some(()) = edits.recv() => {}
                    () = tokio::time::sleep_until(deadline) => return false,
                }
                let _ = ws.reload_config();
                loop {
                    let removed = !ws
                        .config_arc()
                        .accounts
                        .iter()
                        .any(|held| held.display_name == "Qwen4-Local");
                    let still_resolves = ws.account_pool().provider_and_env(&key).is_some();
                    if removed && still_resolves {
                        return true;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return false;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        });

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the removal lands");
        assert_eq!(
            outcome,
            SettingsWriteOutcome::Applied {
                effects: vec![forge_primitives::EffectClass::Live],
                removed: true,
            },
        );
        assert!(watching.await.expect("no panic"), "the watcher applied the written config");

        let written = read_config(&ws);
        assert!(!written.contains("Qwen4-Local"), "the entry left the file: {written}");
        assert!(!written.contains("qwen4-slug"), "its slug left the file: {written}");
        assert!(!written.contains("qwen4-alias"), "its alias left the file: {written}");
        assert!(!written.contains("QWEN_ENV"), "its env left the file: {written}");
        assert!(written.contains("display_name = \"Stargate\""), "the sibling stayed: {written}");
        let loaded = ws.config_arc();
        let accounts: Vec<&str> =
            loaded.accounts.iter().map(|account| account.display_name.as_str()).collect();
        assert_eq!(accounts, vec!["Stargate"], "the reloaded config declares Stargate alone");
        assert!(
            loaded.projects.iter().all(|project| !project
                .accounts
                .iter()
                .any(|name| name == "Qwen4-Local")
                && !project.fallback_accounts.iter().any(|name| name == "Qwen4-Local")),
            "no org list names the removed account",
        );
        let (provider, env) = ws
            .account_pool()
            .provider_and_env(&key)
            .expect("the retired account still resolves for bound sessions");
        assert_eq!(provider, forge_primitives::account::Provider::Anthropic);
        assert_eq!(env.get("QWEN_ENV").map(String::as_str), Some("1"));
        assert!(
            !ws.account_pool().ordered_account_keys().contains(&key),
            "the retired account is no longer selectable",
        );
        let document = crate::settings::document(&loaded);
        let mut instances: Vec<String> = document
            .areas
            .iter()
            .filter(|area| area.id == "accounts")
            .flat_map(|area| &area.keys)
            .filter_map(|key| key.group.first().cloned())
            .collect();
        instances.sort_unstable();
        instances.dedup();
        assert_eq!(instances, vec!["Stargate".to_owned()], "the document lists Stargate only");
    }

    /// **An account no org lists is removed with the removal row alone.**
    /// No org list names it, so the card carries no org rows and the org's
    /// own list stays untouched.
    #[tokio::test]
    async fn an_unlisted_account_is_removed_with_no_org_rows() {
        let (ws, _dir) = fixture_from(UNLISTED_CONFIG);
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        settle(&ws, "Qwen4-Local");

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "accounts.Qwen4-Local").await }
        });
        let id = wait_for_write(&ws).await;

        let held = ws.pending_asks(&caller());
        let ask = held
            .iter()
            .find_map(|ask| match ask {
                crate::protocol::PendingAsk::SettingsWrite(held) if held.id == id => {
                    Some(held.clone())
                }
                _ => None,
            })
            .expect("the removal parked one write");
        assert_eq!(ask.edits.len(), 1, "the removal row rides alone");
        assert_eq!(ask.edits[0].key, "accounts.Qwen4-Local");
        assert!(ask.edits[0].removed);
        assert_eq!(
            ask.edits[0].current,
            json!({
                "display_name": "Qwen4-Local",
                "provider": "anthropic",
                "base_url": "http://127.0.0.1:4010",
                "token": "<masked>",
                "models": ["qwen4-35b-a3b"],
            }),
            "the current record is exactly the fixture's account fields, no env or sub-tables",
        );

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the removal lands");
        assert_eq!(
            outcome,
            SettingsWriteOutcome::Applied {
                effects: vec![forge_primitives::EffectClass::Live],
                removed: true,
            },
        );
        let written = read_config(&ws);
        assert!(!written.contains("Qwen4-Local"), "the entry left the file: {written}");
        assert!(written.contains("accounts = [\"Stargate\"]"), "the org list stayed: {written}");
    }

    /// **An account named only in a fallback list is detached there.** The
    /// removal row rides with the `fallback_accounts` row alone; the org's
    /// `accounts` list names nothing to drop and gets no row.
    #[tokio::test]
    async fn an_account_named_only_in_a_fallback_list_is_detached_there() {
        let (ws, _dir) = fixture_from(FALLBACK_ONLY_CONFIG);
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        settle(&ws, "Qwen4-Local");

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "accounts.Qwen4-Local").await }
        });
        let id = wait_for_write(&ws).await;

        let held = ws.pending_asks(&caller());
        let ask = held
            .iter()
            .find_map(|ask| match ask {
                crate::protocol::PendingAsk::SettingsWrite(held) if held.id == id => {
                    Some(held.clone())
                }
                _ => None,
            })
            .expect("the removal parked one write");
        let keys: Vec<&str> = ask.edits.iter().map(|edit| edit.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["accounts.Qwen4-Local", "orgs.Default.fallback_accounts"],
            "the removal row rides with the fallback list edit alone",
        );
        let fallback = &ask.edits[1];
        assert_eq!(fallback.current, json!(["Qwen4-Local"]));
        assert_eq!(fallback.proposed, json!([]));
        assert!(
            ask.edits.iter().all(|edit| edit.key != "orgs.Default.accounts"),
            "the accounts list does not name the removed account and gets no row",
        );

        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the removal lands");
        assert_eq!(
            outcome,
            SettingsWriteOutcome::Applied {
                effects: vec![forge_primitives::EffectClass::Live],
                removed: true,
            },
        );
        let written = read_config(&ws);
        assert!(!written.contains("Qwen4-Local"), "the entry left the file: {written}");
        assert!(
            written.contains("accounts = [\"Stargate\"]"),
            "the org's accounts list stayed: {written}",
        );
        let loaded =
            crate::config::load_from_text(std::path::PathBuf::from("/tmp/forge.toml"), &written)
                .expect("the written config reloads");
        let project = loaded
            .projects
            .iter()
            .find(|project| project.org == "Default" && project.name == "forge")
            .expect("Default/forge stays");
        assert!(
            project.fallback_accounts.is_empty(),
            "the fallback list no longer names the removed account: {:?}",
            project.fallback_accounts,
        );
        assert_eq!(
            project.accounts,
            vec!["Stargate".to_owned()],
            "the org's accounts list is unchanged",
        );
    }

    /// **A declined account removal writes nothing.** The entry and every
    /// org list stay as they were.
    #[tokio::test]
    async fn a_declined_account_removal_writes_nothing() {
        let (ws, _dir) = removal_fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        settle(&ws, "Qwen4-Local");

        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "accounts.Qwen4-Local").await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), false));

        let outcome = task.await.expect("no panic").expect("a decline is an outcome");
        assert_eq!(outcome, SettingsWriteOutcome::Declined);
        assert_eq!(read_config(&ws), REMOVAL_CONFIG, "a decline writes nothing");
    }

    /// **Every removal refusal lands before the card.** The loader's own
    /// rules, the departure guard and the catalogue check refuse before any
    /// ask is minted, and none of them touches the file.
    #[tokio::test]
    async fn an_account_removal_refuses_before_the_card() {
        const SINGLE_ACCOUNT: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#;
        const ONLY_LISTED: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Qwen4-Local"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Qwen4-Local"
token = "sk-local-qwen4"
models = ["qwen4-35b-a3b"]
provider = "anthropic"
base_url = "http://127.0.0.1:4010"
"#;
        const MODEL_SERVED_ONLY_BY_REMOVED: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate", "Qwen4-Local"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"
model = "qwen4-35b-a3b"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Qwen4-Local"
token = "sk-local-qwen4"
models = ["qwen4-35b-a3b"]
provider = "anthropic"
base_url = "http://127.0.0.1:4010"
"#;
        struct Case {
            label: &'static str,
            config: &'static str,
            ready: Option<&'static str>,
            key: &'static str,
            expected: &'static [&'static str],
        }
        let cases = [
            Case {
                label: "last account",
                config: SINGLE_ACCOUNT,
                ready: Some("Stargate"),
                key: "accounts.Stargate",
                expected: &["no [[accounts]] entries"],
            },
            Case {
                label: "emptied org list",
                config: ONLY_LISTED,
                ready: Some("Qwen4-Local"),
                key: "accounts.Qwen4-Local",
                expected: &["empty `accounts = []`", "Default"],
            },
            Case {
                label: "unserved project model",
                config: MODEL_SERVED_ONLY_BY_REMOVED,
                ready: Some("Qwen4-Local"),
                key: "accounts.Qwen4-Local",
                expected: &["forge", "qwen4-35b-a3b"],
            },
            Case {
                label: "loading probe",
                config: REMOVAL_CONFIG,
                ready: None,
                key: "accounts.Qwen4-Local",
                expected: &["Qwen4-Local", "loading"],
            },
            Case {
                label: "undeclared entry",
                config: REMOVAL_CONFIG,
                ready: Some("Qwen4-Local"),
                key: "accounts.NoSuch",
                expected: &["not a key in this config"],
            },
            Case {
                label: "required leaf",
                config: REMOVAL_CONFIG,
                ready: Some("Qwen4-Local"),
                key: "accounts.Qwen4-Local.models",
                expected: &["required and cannot be unset"],
            },
        ];
        for Case { label, config, ready, key, expected } in cases {
            let (ws, _dir) = fixture_from(config);
            let _answerer = ws.subscribe_answerer();
            if let Some(name) = ready {
                settle(&ws, name);
            }
            let error = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                facade(&ws).unset(&caller(), key),
            )
            .await
            .unwrap_or_else(|_| panic!("{label}: the refusal precedes the ask"))
            .expect_err(label);
            let message = error.message();
            for needle in expected {
                assert!(message.contains(needle), "{label}: missing {needle:?}: {message}");
            }
            assert!(ws.settings_writes.lock().is_empty(), "{label}: no ask was minted");
            assert_eq!(read_config(&ws), config, "{label}: nothing was written");
        }
    }

    /// **`settings__set` on an account's whole entry points at the unset
    /// form.** The entry path writes no key, so the refusal names what to do
    /// instead before anything is asked.
    #[tokio::test]
    async fn a_set_on_an_account_entry_names_the_unset_form() {
        let (ws, _dir) = removal_fixture();
        let _answerer = ws.subscribe_answerer();
        let facade = facade(&ws);
        settle(&ws, "Qwen4-Local");

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade.set(&caller(), vec![item("accounts.Qwen4-Local", json!("x"))]),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("an account entry is not a set target");

        let message = error.message();
        assert!(message.contains("settings__unset"), "{message}");
        assert!(message.contains("accounts.Qwen4-Local"), "{message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), REMOVAL_CONFIG, "nothing was written");
    }

    /// **A path that names two accounts cannot remove an entry.** With both
    /// `Qwen4` and `Qwen4.token` declared, `accounts.Qwen4.token` is both
    /// the whole entry of the second account and the token leaf of the
    /// first; the removal refuses before any card is minted and names both
    /// readings. A colliding name with no `Qwen4` declared still removes.
    #[tokio::test]
    async fn an_ambiguous_account_entry_path_is_refused() {
        const COLLIDING: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Qwen4", "Qwen4.token"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[accounts]]
display_name = "Qwen4"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Qwen4.token"
token = "t2"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#;
        const DOTTED_ONLY: &str = r#"
[[orgs]]
name = "Default"
accounts = ["Stargate", "Qwen4.token"]

[[orgs.projects]]
name = "forge"
path = "/tmp/forge"

[[accounts]]
display_name = "Stargate"
token = "t"
models = ["claude-sonnet-5"]
provider = "anthropic"

[[accounts]]
display_name = "Qwen4.token"
token = "t2"
models = ["claude-sonnet-5"]
provider = "anthropic"
"#;
        let (ws, _dir) = fixture_from(COLLIDING);
        let _answerer = ws.subscribe_answerer();
        settle(&ws, "Qwen4");
        settle(&ws, "Qwen4.token");

        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            facade(&ws).unset(&caller(), "accounts.Qwen4.token"),
        )
        .await
        .expect("the refusal precedes the ask, so nothing waits on an approval")
        .expect_err("a path naming two accounts is refused");

        let message = error.message();
        assert!(message.contains("accounts.Qwen4.token"), "{message}");
        assert!(message.contains("Qwen4.token"), "{message}");
        assert!(message.contains("Qwen4"), "{message}");
        assert!(message.contains("cannot remove an entry"), "{message}");
        assert!(message.contains("reads as the whole entry of account `Qwen4.token`"), "{message}");
        assert!(message.contains("as a key of account `Qwen4`"), "{message}");
        assert!(ws.settings_writes.lock().is_empty(), "no ask was minted");
        assert_eq!(read_config(&ws), COLLIDING, "nothing was written");

        let (ws, _dir) = fixture_from(DOTTED_ONLY);
        let _answerer = ws.subscribe_answerer();
        settle(&ws, "Qwen4.token");
        let facade = facade(&ws);
        let task = tokio::spawn({
            let facade = Arc::clone(&facade);
            async move { facade.unset(&caller(), "accounts.Qwen4.token").await }
        });
        let id = wait_for_write(&ws).await;
        assert!(ws.resolve_settings_write(id, &caller(), true));
        let outcome = task.await.expect("no panic").expect("the removal lands");
        assert_eq!(
            outcome,
            SettingsWriteOutcome::Applied {
                effects: vec![forge_primitives::EffectClass::Live],
                removed: true,
            },
        );
        let written = read_config(&ws);
        assert!(!written.contains("Qwen4.token"), "the entry left the file: {written}");
        assert!(written.contains("display_name = \"Stargate\""), "the sibling stayed: {written}");
    }

    /// **An unreadable file table falls back to the loaded account.** The
    /// summary draws what the loaded account knows and omits `env`, which
    /// the load merges into its own stamps.
    #[test]
    fn an_unreadable_file_table_falls_back_to_the_loaded_account() {
        let mut config = crate::config::load_from_text(
            std::path::PathBuf::from("/tmp/forge.toml"),
            REMOVAL_CONFIG,
        )
        .expect("loads");
        config.raw_toml.clear();
        let summary = account_entry_summary(&config, "Qwen4-Local");
        assert_eq!(summary["display_name"], json!("Qwen4-Local"));
        assert_eq!(summary["provider"], json!("anthropic"));
        assert_eq!(summary["token"], json!("<masked>"));
        assert_eq!(summary["models"], json!(["qwen4-35b-a3b"]));
        assert_eq!(summary["model_slugs"], json!({"qwen4-35b-a3b": "qwen4-slug"}));
        assert_eq!(summary["model_aliases"], json!({"qwen4-35b-a3b": ["qwen4-alias"]}));
        assert_eq!(summary["base_url"], json!("http://127.0.0.1:4010"));
        assert!(summary.get("env").is_none(), "env is omitted: {summary}");
    }
}
