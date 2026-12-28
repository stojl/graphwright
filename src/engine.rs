//! Immutable scenarios and demand-driven execution.

mod cache;
mod check;
mod context;
mod execution;
pub(crate) mod history;
mod reconcile;
mod reuse;
mod run;
mod scenario;
mod scope;
mod snapshots;

pub use check::{
    ResultCheck, SavedResult, SavedResultState, SavedResults, UpgradeCheck, UpgradeChecks,
};
pub use context::ExecutionContext;
pub(crate) use execution::SNAPSHOT_FORMAT;
pub use execution::{
    DependencyRevision, Execution, ExecutionSettings, NodeRecord, Observation, Outcome, Provenance,
    ResultState, Retention, Snapshot,
};
pub use history::{Rerun, RerunOptions, RunMode, SavedRun};
pub use reconcile::{IdChanges, Migration, ParamChange, StructureChange};
#[doc(hidden)]
pub use reuse::{ResultBinding, RetainedCache, ReuseVerifier, VerifiedResult};
pub use scenario::{ParamMigrationKind, ParamMigrationOrigin, SourceKind, SourceOrigin};
#[doc(hidden)]
pub use scope::{EvaluationPool, EvaluationScope, PendingEvaluation, ScopedEvaluation};
pub use snapshots::{
    Conversion, EntryKind, EntryRecord, IdentityMigration, MigrationDraft, MigrationRegistry,
    ModelManifest, ModuleMigration, ModuleRecord, ModuleUpgrade, ParamRecord, ParamRecordState,
    RestorePolicy, SavedValues, ScenarioArtifact, Upgrade, UpgradePolicy, UpgradeReport,
    UpgradeTopology,
};
pub use snapshots::{
    Engine, ExecutionId, InvalidationGeneration, ModelDefinition, ModelLineageId, ParamDifference,
    Readiness, Scenario, ScenarioComparison, ScenarioId, Targets, Transaction, ValueVersionId,
};
pub use snapshots::{SweepCase, SweepEvaluation};
