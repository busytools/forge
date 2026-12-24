//! What this machine has installed for the speaking role, keyed by variant.

use redb::{ReadableTable, TableDefinition};

use super::Db;

/// One style file the install fetched.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VoiceFile {
    /// The voice id: the file's stem.
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// What one installed variant is made of, as the install recorded it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpeakingInstall {
    pub variant: String,
    /// The Hub revision every file was fetched at, so the set is pinned.
    pub revision: String,
    /// The model's file name under the models directory.
    pub model: String,
    pub model_size: u64,
    pub model_sha256: String,
    /// The style files, by voice id.
    pub voices: Vec<VoiceFile>,
    /// RFC 3339.
    pub at: String,
}

impl SpeakingInstall {
    /// The voice ids this install carried.
    pub fn voice_names(&self) -> Vec<String> {
        self.voices.iter().map(|voice| voice.name.clone()).collect()
    }
}

/// One row per installed variant, keyed by the variant's name.
const INSTALLED: TableDefinition<&str, &[u8]> = TableDefinition::new("speaking_installed");

/// Every speaking install, oldest first.
pub fn installed(db: &Db) -> anyhow::Result<Vec<SpeakingInstall>> {
    let txn = db.database().begin_read()?;
    let table = match txn.open_table(INSTALLED) {
        Ok(table) => table,
        // A store that never installed a speaking model has no table, which
        // is not an error: the boot reads cleanly either way.
        Err(redb::TableError::TableDoesNotExist(_)) => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut rows = Vec::new();
    for entry in table.iter()? {
        let (_, value) = entry?;
        rows.push(serde_json::from_slice(value.value())?);
    }
    rows.sort_by(|a: &SpeakingInstall, b: &SpeakingInstall| a.at.cmp(&b.at));
    Ok(rows)
}

/// Record one installed variant, replacing any row for the same variant.
pub fn record_installed(db: &Db, install: &SpeakingInstall) -> anyhow::Result<()> {
    let txn = db.database().begin_write()?;
    {
        let mut table = txn.open_table(INSTALLED)?;
        table.insert(install.variant.as_str(), serde_json::to_vec(install)?.as_slice())?;
    }
    txn.commit()?;
    Ok(())
}
