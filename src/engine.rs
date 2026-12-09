//! Scenarios, demand-driven execution, and transactional live models.

mod context;
mod execution;
pub(crate) mod history;
mod memory;
mod reconcile;
mod reuse;
mod scenario;
mod scope;
mod session;
mod snapshots;

pub use context::ExecutionContext;
pub(crate) use execution::SNAPSHOT_FORMAT;
pub use execution::{
    DependencyRevision, Execution, ExecutionSettings, NodeRecord, Observation, Outcome, Provenance,
    ResultState, Retention, RunRequest, Snapshot,
};
pub use history::{Rerun, RerunOptions, RunMode, SavedRun};
pub use memory::{EngineMemoryUsage, MemoryUsage};
pub(crate) use reconcile::Retired;
pub use reconcile::{IdChanges, Migration, StructureChange};
pub use reuse::{RetainedCache, ReuseVerifier, VerifiedResult};
pub use scenario::{
    ParamMigrationKind, ParamMigrationOrigin, ParamState, SourceKind, SourceOrigin,
};
pub use scope::{EvaluationPool, EvaluationScope, PendingEvaluation, ScopedEvaluation};
pub use snapshots::{
    Engine, ExecutionId, InvalidationGeneration, ModelDefinition, ModelLineageId, ParamDifference,
    Readiness, Scenario, ScenarioComparison, ScenarioId, Session, Targets, Transaction,
    ValueVersionId,
};
pub use snapshots::{
    EntryKind, EntryRecord, IdentityMigration, MigrationDraft, MigrationRegistry, ModelManifest,
    ModuleMigration, ModuleRecord, ModuleUpgrade, ParamRecord, ParamRecordState, RestorePolicy,
    ScenarioArtifact, Upgrade, UpgradePolicy, UpgradeReport, UpgradeTopology,
};
pub use snapshots::{SweepCase, SweepEvaluation};

use session::param_changes;
pub use session::{
    Change, Commit, CompletedRun, EditContext, Event, EventKind, LiveHistory, LiveRetention,
    LiveTransaction, ParamChange, PendingRun, View,
};
