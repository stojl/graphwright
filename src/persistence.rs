//! Versioned portable artifacts. Reconstruct topology with compatible compiled
//! Rust code and the saved structural configuration.

use crate::Result;
use serde::{Serialize, de::DeserializeOwned};
use std::io::{Read, Write};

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
    Scenario,
    engine::{Commit, Snapshot},
    graph::Description,
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) const CHECKPOINT_FORMAT: u32 = 1;

/// A record of the configuration, graph, and scenario observed at a commit.
#[derive(Serialize, Deserialize)]
pub struct Revision<C> {
    pub structure: Uuid,
    pub topology: Arc<Description>,
    pub configuration: Arc<C>,
    pub scenario: Scenario,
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
}

impl<C> Checkpoint<C> {
    pub fn current(&self) -> Option<&Revision<C>> {
        self.revisions.last()
    }

    pub fn current_snapshot(&self) -> Option<&Arc<Snapshot>> {
        let current = self.current()?;
        self.executions.iter().rev().find(|snapshot| {
            snapshot.published == Some(true)
                && snapshot.structure == Some(current.structure)
                && snapshot.scenario == current.scenario.revision()
                && snapshot.graph.revision == current.topology.revision
        })
    }
}
