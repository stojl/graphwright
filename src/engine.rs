//! Scenarios, demand-driven execution, and transactional live models.

mod execution;
mod reconcile;
mod scenario;
mod session;
mod snapshots;

pub(crate) use execution::SNAPSHOT_FORMAT;
pub use execution::{
    DependencyRevision, Execution, ExecutionSettings, NodeRecord, Observation, Outcome, Provenance,
    ResultState, Retention, RunRequest, Snapshot,
};
pub use reconcile::{Migration, StructureChange};
pub use scenario::{InputState, ValidationViolation};
pub use snapshots::{
    Engine, ExecutionId, InputDifference, ModelDefinition, ModelLineageId, Readiness, Scenario,
    ScenarioComparison, ScenarioId, Session, Targets, Transaction, ValueVersionId,
};
pub use snapshots::{
    ExternalArtifact, InputRecord, InputRecordState, MigrationDraft, MigrationRegistry,
    ModelManifest, ModuleMigration, ModuleRecord, ModuleUpgrade, ScenarioArtifact, Upgrade,
    UpgradeReport,
};
pub use snapshots::{SweepCase, SweepEvaluation};

use session::input_changes;
pub use session::{
    Change, Commit, CompletedRun, EditContext, Event, EventKind, InputChange, LiveHistory,
    LiveTransaction, PendingRun, View,
};
