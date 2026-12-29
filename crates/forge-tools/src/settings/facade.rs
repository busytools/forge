//! `SettingsFacade` - the seam between the settings host-native tools and the
//! config machinery, with a mock that returns preloaded results so the
//! tool tests can assert argument handling and error surfacing without a
//! config. The production impl lives in the workspace's `mcp_host`: it
//! reads the settings document and routes every write through the
//! workspace's held-write registry.

#[cfg(any(test, feature = "testing"))]
use std::sync::Arc;

use forge_primitives::EffectClass;
use forge_primitives::SessionSlot;
use serde_json::Value;

/// Why a settings read or write did not happen, in the words the tool hands
/// the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    /// The path is no key this config resolves.
    UnknownKey(String),
    /// The key belongs to a project the caller is not in; reads refuse it by
    /// name rather than returning another project's setting.
    ForeignProject { key: String, org: String, project: String },
    /// The key is one of another org's own keys, refused on the same terms.
    ForeignOrg { key: String, org: String, caller_org: String },
    /// The key, value or batch was refused before any reader was asked.
    Wanted(String),
    /// The approval prompt was let go without an answer.
    Abandoned,
    /// The reader approved but the write did not land.
    Refused(String),
}

impl SettingsError {
    /// The sentence a caller reads.
    pub fn message(&self) -> String {
        match self {
            Self::UnknownKey(key) => format!(
                "`{key}` is not a key in this config; call settings__index to see the \
                 catalogue keys and the instances this config declares"
            ),
            Self::ForeignProject { key, org, project } => format!(
                "`{key}` belongs to project {org}/{project}. Ask that project's orchestrator through \
                 the peer channel - agents__send_message to org \"{org}\", project \
                 \"{project}\", label \"orchestrator\" - or, if you have no peer channel, report the \
                 need to your reader instead"
            ),
            Self::ForeignOrg { key, org, caller_org } => format!(
                "`{key}` belongs to org {org}; you are in {caller_org}. Ask one of that org's \
                 project orchestrators through the peer channel - agents__send_message to org \"{org}\" \
                 and one of its projects, label \"orchestrator\" - or, if you have no peer channel, \
                 report the need to your reader instead"
            ),
            Self::Wanted(message) => message.clone(),
            Self::Abandoned => {
                "the session went away before the approval prompt was answered; nothing was written"
                    .to_owned()
            }
            Self::Refused(message) => {
                format!("the write was approved but did not land: {message}")
            }
        }
    }
}

/// One key's effective value, with what a caller needs to act on it.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsValue {
    pub key: String,
    pub pattern: String,
    pub effect: EffectClass,
    /// Whether the file sets this key. Kept beside `value` because a few
    /// keys answer their effective value: an unset `engine` answers the
    /// built-in while `set` stays false. The file's presence is also what
    /// `settings__unset` reads to refuse "already unset"; the document row
    /// is the answer surface, not the guard's.
    pub set: bool,
    pub value: Value,
}

/// One key and its new value, as `settings__set` hands them through.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SettingsSetItem {
    pub key: String,
    pub value: Value,
}

/// What a write did, which is what the agent's result says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsWriteOutcome {
    /// The reader approved and the write landed. Each key's effect class is
    /// carried once, in the order the batch first names one. `removed` is
    /// true when the write removed a whole entry (an account) rather than
    /// setting or clearing keys.
    Applied { effects: Vec<EffectClass>, removed: bool },
    /// The reader declined; nothing was written.
    Declined,
}

/// The settings tools' view of the workspace.
#[async_trait::async_trait]
pub trait SettingsFacade: Send + Sync {
    /// The compact catalogue: keys, types, state and effect class, no values.
    async fn index(&self, caller: &SessionSlot) -> Result<String, SettingsError>;

    /// One key's effective value. The caller's own project's keys and the
    /// global keys read freely; another project's key is refused by name.
    async fn get(&self, caller: &SessionSlot, key: &str) -> Result<SettingsValue, SettingsError>;

    /// Set one or more keys, applied as one validated save and held for the
    /// reader's approval. A batch may also create an account entry: the
    /// required keys for an undeclared `<name>` - `display_name`, `provider`,
    /// `token`, `models` - create it in the same save, and the implementation
    /// refuses an incomplete creation before the ask. A key the catalogue
    /// marks secret is drawn masked on the ask and written with the value the
    /// caller sent.
    async fn set(
        &self,
        caller: &SessionSlot,
        items: Vec<SettingsSetItem>,
    ) -> Result<SettingsWriteOutcome, SettingsError>;

    /// Clear one key, held for the reader's approval. A key naming a declared
    /// account's whole entry (`accounts.<display_name>`) removes that account's
    /// `[[accounts]]` record and drops the name from every org's `accounts`
    /// and `fallback_accounts` list in the same held write; the outcome reports
    /// `removed: true`.
    async fn unset(
        &self,
        caller: &SessionSlot,
        key: &str,
    ) -> Result<SettingsWriteOutcome, SettingsError>;
}

/// Preloaded answers for the tool tests; nothing here touches a config.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct MockSettingsFacade {
    pub index_text: parking_lot::Mutex<String>,
    pub values: parking_lot::Mutex<std::collections::HashMap<String, Value>>,
    /// Keys whose file state is unset while `values` holds their effective
    /// answer, so a test can exercise the `set` split.
    pub unset_keys: parking_lot::Mutex<std::collections::HashSet<String>>,
    pub missing: parking_lot::Mutex<Option<SettingsError>>,
    pub set_calls: parking_lot::Mutex<Vec<(SessionSlot, Vec<SettingsSetItem>)>>,
    pub unset_calls: parking_lot::Mutex<Vec<(SessionSlot, String)>>,
    pub write_result: parking_lot::Mutex<Option<Result<SettingsWriteOutcome, SettingsError>>>,
}

#[cfg(any(test, feature = "testing"))]
impl MockSettingsFacade {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn into_arc(self) -> Arc<dyn SettingsFacade> {
        Arc::new(self)
    }
}

#[cfg(any(test, feature = "testing"))]
#[async_trait::async_trait]
impl SettingsFacade for MockSettingsFacade {
    async fn index(&self, _caller: &SessionSlot) -> Result<String, SettingsError> {
        Ok(self.index_text.lock().clone())
    }

    async fn get(&self, _caller: &SessionSlot, key: &str) -> Result<SettingsValue, SettingsError> {
        if let Some(error) = self.missing.lock().clone() {
            return Err(error);
        }
        let value = self
            .values
            .lock()
            .get(key)
            .cloned()
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?;
        Ok(SettingsValue {
            key: key.to_owned(),
            pattern: key.to_owned(),
            effect: EffectClass::Live,
            set: !self.unset_keys.lock().contains(key) && value != Value::Null,
            value,
        })
    }

    async fn set(
        &self,
        caller: &SessionSlot,
        items: Vec<SettingsSetItem>,
    ) -> Result<SettingsWriteOutcome, SettingsError> {
        self.set_calls.lock().push((caller.clone(), items));
        self.write_result.lock().clone().unwrap_or(Ok(SettingsWriteOutcome::Declined))
    }

    async fn unset(
        &self,
        caller: &SessionSlot,
        key: &str,
    ) -> Result<SettingsWriteOutcome, SettingsError> {
        self.unset_calls.lock().push((caller.clone(), key.to_owned()));
        self.write_result.lock().clone().unwrap_or(Ok(SettingsWriteOutcome::Declined))
    }
}
