//! Versioned portable artifacts. Reconstruct topology with compatible compiled
//! Rust code and the saved structural configuration.

use crate::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::{io::Write, path::Path};

pub(crate) mod checked_json;

pub use crate::engine::{
    Conversion, EntryKind, EntryRecord, IdentityMigration, MigrationDraft, MigrationRegistry,
    ModelManifest, ModuleMigration, ModuleRecord, ModuleUpgrade, ParamRecord, ParamRecordState,
    RestorePolicy, SavedResult, SavedResultState, SavedResults, SavedValues, ScenarioArtifact,
    Upgrade, UpgradePolicy, UpgradeReport, UpgradeTopology,
};

/// Write a portable artifact as JSON.
pub fn write_json(value: &impl Serialize, mut writer: impl Write) -> Result<()> {
    serde_json::to_writer_pretty(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}

/// Read a portable JSON artifact from a file.
pub fn read_json<T: DeserializeOwned>(path: impl AsRef<Path>) -> Result<T> {
    let file = std::fs::File::open(path)?;
    Ok(serde_json::from_reader(std::io::BufReader::new(file))?)
}

/// Write a JSON artifact through a sibling temporary file and atomically
/// replace the destination after the file has been flushed.
pub fn write_json_atomic(value: &impl Serialize, path: impl AsRef<Path>) -> Result<()> {
    publish_json(value, path.as_ref(), |temporary, path| {
        std::fs::rename(temporary, path)
    })
}

/// Atomically publish an immutable artifact. An existing destination is an
/// error, including when another writer publishes the same name concurrently.
pub fn write_json_new(value: &impl Serialize, path: impl AsRef<Path>) -> Result<()> {
    publish_json(value, path.as_ref(), |temporary, path| {
        std::fs::hard_link(temporary, path)
    })
}

fn publish_json(
    value: &impl Serialize,
    path: &Path,
    publish: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    #[cfg(unix)]
    let directory = {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty());
        std::fs::File::open(parent.unwrap_or_else(|| Path::new(".")))?
    };
    let temporary = path.with_file_name(format!(".graphwright-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        write_json(value, &mut file)?;
        file.sync_all()?;
        drop(file);
        publish(&temporary, path)?;
        if let Err(error) = std::fs::remove_file(&temporary)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        #[cfg(unix)]
        directory.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

pub(crate) mod optional_json {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_json::Value;

    pub fn serialize<S: Serializer>(
        value: &Option<Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Value>, D::Error> {
        Value::deserialize(deserializer).map(Some)
    }
}
