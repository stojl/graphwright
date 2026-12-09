//! Versioned portable artifacts. Reconstruct topology with compatible compiled
//! Rust code and the saved structural configuration.

use crate::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::{Read, Write},
    path::Path,
};

pub(crate) mod checked_json;

pub use crate::engine::{
    EntryKind, EntryRecord, IdentityMigration, MigrationDraft, MigrationRegistry, ModelManifest,
    ModuleMigration, ModuleRecord, ModuleUpgrade, ParamRecord, ParamRecordState, RestorePolicy,
    ScenarioArtifact, Upgrade, UpgradePolicy, UpgradeReport, UpgradeTopology,
};

/// Write a portable artifact as JSON.
pub fn write_json(value: &impl Serialize, mut writer: impl Write) -> Result<()> {
    serde_json::to_writer_pretty(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}

/// Read a portable JSON artifact.
pub fn read_json<T: DeserializeOwned>(reader: impl Read) -> Result<T> {
    Ok(serde_json::from_reader(reader)?)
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

use crate::{
    ParamState,
    engine::{Commit, Snapshot},
    graph::Description,
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) const CHECKPOINT_FORMAT: u32 = 2;

/// A record of the configuration, graph, and scenario observed at a commit.
#[derive(Serialize, Deserialize)]
#[serde(bound(serialize = "C: Serialize"))]
pub struct Revision<C> {
    pub structure: Uuid,
    pub topology: Arc<Description>,
    #[serde(serialize_with = "serialize_configuration")]
    pub configuration: Arc<C>,
    pub scenario: ParamState,
}

fn serialize_configuration<C: Serialize, S: serde::Serializer>(
    value: &C,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    checked_json::encode(value)
        .map_err(serde::ser::Error::custom)?
        .serialize(serializer)
}

impl<C> Clone for Revision<C> {
    fn clone(&self) -> Self {
        Self {
            structure: self.structure,
            topology: self.topology.clone(),
            configuration: self.configuration.clone(),
            scenario: self.scenario.clone(),
        }
    }
}

/// A portable live-model history. Reopen it with the original configuration
/// type and a compiler that reproduces its most recent graph.
#[derive(Serialize, Deserialize)]
pub struct Checkpoint<C> {
    pub format: u32,
    pub revisions: Vec<Revision<C>>,
    pub commits: Vec<Arc<Commit>>,
    pub executions: Vec<Arc<Snapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) latest: Option<Arc<Snapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retired: Option<crate::engine::Retired>,
}

impl<C> Checkpoint<C> {
    pub fn current(&self) -> Option<&Revision<C>> {
        self.revisions.last()
    }

    pub fn current_snapshot(&self) -> Option<&Arc<Snapshot>> {
        let current = self.current()?;
        self.latest
            .iter()
            .chain(self.executions.iter().rev())
            .find(|snapshot| {
                snapshot.published == Some(true)
                    && snapshot.structure == Some(current.structure)
                    && snapshot.scenario == current.scenario.revision()
                    && snapshot.graph.revision == current.topology.revision
            })
    }
}
