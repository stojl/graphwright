use super::{
    Engine, Execution, ExecutionSettings, MigrationRegistry, ModelDefinition, Retention, Scenario,
    ScenarioArtifact, Snapshot, Targets, UpgradeReport, execution::RunRequest,
};
use crate::{NodeId, Result, graph::NodeDescription, query};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Recorded evaluation of a particular saved model revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedRun {
    /// The original saved model supplied to this workflow.
    pub source_revision: String,
    /// The saved state as evaluated, after any migration.
    pub evaluated_revision: String,
    pub mode: RunMode,
    /// Baseline chosen explicitly for a rerun.
    pub baseline: Option<Uuid>,
    /// Logical target identities in the baseline's namespace, including
    /// targets unavailable in this evaluation.
    pub targets: BTreeSet<NodeId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_mappings: BTreeMap<NodeId, NodeId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub migrated_params: BTreeSet<NodeId>,
    #[serde(default)]
    pub configuration_changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunMode {
    /// Evaluate with the compiled implementation and its resource bindings.
    /// Observations may be live or reused under the ordinary cache contract.
    Live,
}

/// Optional policies for a current evaluation of a saved model.
#[derive(Default)]
pub struct RerunOptions<'a> {
    pub migrations: Option<&'a MigrationRegistry>,
    /// Defaults to the baseline's requested outputs. A selection can include
    /// additional identities from the current model.
    pub targets: Option<&'a BTreeSet<NodeId>>,
    /// Explicit one-to-one mappings for renamed or moved nodes. Stable keys
    /// need no mapping. Ambiguous split and merge migrations are incomparable.
    pub node_mappings: BTreeMap<NodeId, NodeId>,
    pub settings: ExecutionSettings,
}

/// Current evaluation and its exact, independently persistable model state.
pub struct Rerun {
    pub model: ScenarioArtifact,
    pub execution: Execution,
    pub migration: Option<UpgradeReport>,
}

impl Engine {
    /// Save the exact model and run a typed selection against it. Persist the
    /// returned model and `execution.archive()` as separate artifacts.
    pub fn record_run<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        targets: impl Into<Targets>,
        retention: Retention,
    ) -> Result<(ScenarioArtifact, Execution)>
    where
        M::Config: Serialize,
    {
        let saved = self.save(scenario)?;
        let revision = saved.revision()?;
        let ids = targets.into().resolve(scenario.graph())?;
        let mut run = self.execute(
            scenario,
            RunRequest::Nodes(ids.clone()),
            ExecutionSettings::default(),
            retention,
        )?;
        run.set_saved_model(SavedRun {
            evaluated_revision: revision.clone(),
            source_revision: revision,
            baseline: None,
            mode: RunMode::Live,
            targets: ids.into_iter().collect(),
            node_mappings: BTreeMap::new(),
            migrated_params: BTreeSet::new(),
            configuration_changed: false,
        });
        Ok((saved, run))
    }

    /// Restore the original saved revision and evaluate it with current code.
    /// Missing and incompatible targets are left unevaluated and reported by
    /// `Snapshot::compare_run`. Neither input artifact is modified.
    pub fn rerun<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        baseline: &Snapshot,
        options: RerunOptions<'_>,
    ) -> Result<Rerun>
    where
        M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    {
        baseline.check_format()?;
        let source_revision = saved.revision()?;
        if baseline.lineage != Some(saved.lineage)
            || baseline
                .saved_model
                .as_ref()
                .map(|run| &run.source_revision)
                != Some(&source_revision)
        {
            return Err(query(
                "baseline does not reference the supplied saved model revision",
            ));
        }
        let upgraded = options
            .migrations
            .map(|registry| self.upgrade::<M>(saved, registry))
            .transpose()?;
        let input = upgraded.as_ref().map_or(saved, |upgrade| &upgrade.scenario);
        let scenario = self.restore::<M>(input)?;
        let evaluated = self.save(&scenario)?;
        let description = scenario.graph().description();
        let mut mappings = options.node_mappings;
        if let Some(upgrade) = &upgraded {
            let mut origins = BTreeMap::<_, usize>::new();
            for destination in upgrade.report.identities.params.values().flatten() {
                *origins.entry(destination).or_default() += 1;
            }
            for (old, new) in &upgrade.report.mappings {
                if origins.get(new) == Some(&1)
                    && baseline.graph.nodes.contains_key(old)
                    && !baseline.graph.nodes.contains_key(new)
                    && !description.nodes.contains_key(old)
                    && !mappings.values().any(|id| id == new)
                {
                    mappings.entry(old.clone()).or_insert_with(|| new.clone());
                }
            }
        }
        validate_mappings(&baseline.graph.nodes, &description.nodes, &mappings)?;
        let target_ids = options
            .targets
            .cloned()
            .unwrap_or_else(|| baseline.requested.iter().cloned().collect());
        validate_targets(
            &baseline.graph.nodes,
            &description.nodes,
            &mappings,
            &target_ids,
        )?;
        let mut request = Vec::new();
        for id in &target_ids {
            let current = mappings.get(id).unwrap_or(id);
            match (baseline.graph.nodes.get(id), description.nodes.get(current)) {
                (Some(old), Some(new)) if compatible_value(old, new) => {
                    request.push(current.clone())
                }
                (None, Some(_)) => request.push(current.clone()),
                _ => {}
            }
        }
        let retained = baseline
            .records
            .iter()
            .filter(|(_, row)| row.value.is_some())
            .map(|(id, _)| mappings.get(id).unwrap_or(id))
            .filter(|id| description.nodes.contains_key(*id))
            .cloned()
            .collect();
        let mut run = self.execute(
            &scenario,
            RunRequest::Nodes(request),
            options.settings,
            Retention::Selected(retained),
        )?;
        let before: BTreeMap<_, _> = saved.params.iter().map(|p| (&p.id, p)).collect();
        let after: BTreeMap<_, _> = evaluated.params.iter().map(|p| (&p.id, p)).collect();
        let migrated_params = before
            .keys()
            .chain(after.keys())
            .filter(|id| before.get(*id) != after.get(*id))
            .map(|id| (*id).clone())
            .collect();
        run.set_saved_model(SavedRun {
            source_revision,
            evaluated_revision: evaluated.revision()?,
            mode: RunMode::Live,
            baseline: Some(baseline.id),
            targets: target_ids,
            node_mappings: mappings,
            migrated_params,
            configuration_changed: saved.configuration != evaluated.configuration
                || saved.configuration_schema != evaluated.configuration_schema,
        });
        Ok(Rerun {
            model: evaluated,
            execution: run,
            migration: upgraded.map(|upgrade| upgrade.report),
        })
    }
}

pub(crate) fn compatible_value(old: &NodeDescription, new: &NodeDescription) -> bool {
    old.schema == new.schema
        && (old.schema.is_some() || old.rust_type == new.rust_type)
        && old.param.is_some() == new.param.is_some()
        && old.constant == new.constant
}

pub(crate) fn validate_mappings(
    baseline: &BTreeMap<NodeId, NodeDescription>,
    candidate: &BTreeMap<NodeId, NodeDescription>,
    mappings: &BTreeMap<NodeId, NodeId>,
) -> Result<()> {
    let mut destinations = BTreeSet::new();
    for (old, new) in mappings {
        if !baseline.contains_key(old) || !candidate.contains_key(new) {
            return Err(query(format!(
                "unknown run node in identity mapping {old} -> {new}"
            )));
        }
        if !destinations.insert(new) || (baseline.contains_key(new) && !mappings.contains_key(new))
        {
            return Err(query(format!("ambiguous run identity mapping to {new}")));
        }
    }
    if let Some(old) = mappings
        .keys()
        .find(|old| candidate.contains_key(*old) && !destinations.contains(*old))
    {
        return Err(query(format!(
            "mapped run identity {old} still exists in the current model"
        )));
    }
    Ok(())
}

pub(crate) fn validate_targets(
    baseline: &BTreeMap<NodeId, NodeDescription>,
    candidate: &BTreeMap<NodeId, NodeDescription>,
    mappings: &BTreeMap<NodeId, NodeId>,
    targets: &BTreeSet<NodeId>,
) -> Result<()> {
    let mut destinations = BTreeSet::new();
    for id in targets {
        let current = mappings.get(id).unwrap_or(id);
        if !baseline.contains_key(id) && !candidate.contains_key(current) {
            return Err(query(format!("unknown run target {id}")));
        }
        if !destinations.insert(current) {
            return Err(query(format!("multiple run targets resolve to {current}")));
        }
    }
    Ok(())
}
