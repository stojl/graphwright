//! Results kept with a saved model, and what an upgrade would do to them.

use super::{
    Engine, Execution, ExecutionSettings, MigrationRegistry, ModelDefinition, Outcome, Retention,
    Scenario, ScenarioArtifact, Snapshot, execution::RunRequest,
};
use crate::{
    NodeId, Result,
    audit::{RunComparison, ValueComparison, Verdict},
    graph::Description,
    persistence::ParamRecordState,
    query,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{collections::BTreeMap, fmt};

/// Results by identity. They take far less space than a complete run, but do
/// not explain how they were calculated.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SavedResults(pub BTreeMap<NodeId, SavedResult>);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedResult {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub state: SavedResultState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum SavedResultState {
    Present(Json),
    /// Why there was no value to save.
    Unavailable(String),
}

impl SavedResults {
    /// The requested results of a run.
    pub fn of(run: &Snapshot) -> Self {
        let results = run.requested.iter();
        Self(
            results
                .filter_map(|id| Some((id.clone(), SavedResult::of(run, id)?)))
                .collect(),
        )
    }
}

impl SavedResult {
    /// One result of a run, or `None` if the model does not have it.
    pub fn of(run: &Snapshot, id: &NodeId) -> Option<Self> {
        let node = run.graph.nodes.get(id)?;
        let value = || run.records.get(id)?.value.clone();
        let state = match problem(run, id) {
            Some((_, reason)) => SavedResultState::Unavailable(reason),
            None => match value() {
                Some(value) => SavedResultState::Present(value),
                None => SavedResultState::Unavailable("its value could not be saved".into()),
            },
        };
        Some(Self {
            path: node.path.clone(),
            schema: node.schema.clone(),
            state,
        })
    }
}

/// What an upgrade does to one saved model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UpgradeCheck {
    /// The most severe verdict among the results. A model which cannot be
    /// upgraded has failed, and one without an earlier run is incomparable.
    pub verdict: Verdict,
    /// Why the model could not be upgraded or compared at all.
    pub error: Option<String>,
    /// Params which have no value in the upgraded model.
    pub unanswered: Vec<String>,
    /// The results of the earlier run.
    pub results: Vec<ResultCheck>,
}

/// One result of the earlier run, calculated again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResultCheck {
    pub path: String,
    pub verdict: Verdict,
    pub before: Option<Json>,
    pub after: Option<Json>,
    /// Why there is nothing to compare.
    pub reason: Option<String>,
}

impl Engine {
    /// Save a model together with the requested results of a run of it, so that
    /// a later version can be [checked](Self::check_upgrade) against them.
    /// [`save`](Self::save) leaves them out.
    pub fn save_with_results<M: ModelDefinition>(
        &self,
        scenario: &Scenario<M>,
        run: &Execution,
    ) -> Result<ScenarioArtifact>
    where
        M::Config: Serialize,
    {
        if run.scenario_id() != scenario.id() {
            return Err(query("the results belong to another scenario"));
        }
        let mut saved = self.save(scenario)?;
        saved.results = Some(SavedResults::of(run.archive()));
        Ok(saved)
    }

    /// Upgrade a saved model, calculate its earlier results again and compare
    /// them. Nothing is modified.
    ///
    /// The earlier results are those of the given run, or else the ones
    /// [saved with the model](Self::save_with_results). Without any, this only
    /// checks that the model upgrades. Collect the checks of many models in
    /// [`UpgradeChecks`].
    pub fn check_upgrade<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        earlier: Option<&Snapshot>,
        migrations: &MigrationRegistry,
        policy: RunComparison<'_>,
    ) -> UpgradeCheck
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let check = self.compare_upgrade::<M>(saved, earlier, migrations, policy);
        check.unwrap_or_else(|error| UpgradeCheck {
            verdict: Verdict::Failed,
            error: Some(error.to_string()),
            unanswered: Vec::new(),
            results: Vec::new(),
        })
    }

    fn compare_upgrade<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        earlier: Option<&Snapshot>,
        migrations: &MigrationRegistry,
        policy: RunComparison<'_>,
    ) -> Result<UpgradeCheck>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let earlier = match earlier {
            Some(run) => {
                run.check_format()?;
                let source = run.saved_model.as_ref().map(|run| &run.source_revision);
                if source != Some(&saved.revision()?) {
                    return Err(query("the earlier run is of another saved model"));
                }
                SavedResults::of(run)
            }
            None => saved.results.clone().unwrap_or_default(),
        };
        let upgrade = self.upgrade::<M>(saved, migrations)?;
        let model = self.restore::<M>(&upgrade.scenario)?;
        let graph = model.graph().description();
        let current = |id| match upgrade.report.mappings.get(id) {
            Some(moved) if !graph.nodes.contains_key(id) => moved,
            _ => id,
        };
        let request = earlier.0.iter().filter(|(id, result)| {
            let node = graph.nodes.get(current(id));
            node.is_some_and(|node| node.schema == result.schema)
        });
        let run = self.execute(
            &model,
            RunRequest::Nodes(request.map(|(id, _)| current(id).clone()).collect()),
            ExecutionSettings::default(),
            Retention::Targets,
        )?;
        let results: Vec<_> = earlier
            .0
            .iter()
            .map(|(id, result)| ResultCheck::new(result, run.archive(), current(id), policy))
            .collect::<Result<_>>()?;
        let verdicts = results.iter().map(|result| result.verdict);
        Ok(UpgradeCheck {
            verdict: verdicts.max().unwrap_or(Verdict::Incomparable),
            error: None,
            unanswered: unanswered(&upgrade.scenario, graph),
            results,
        })
    }
}

fn unanswered(model: &ScenarioArtifact, graph: &Description) -> Vec<String> {
    let missing = |state: &ParamRecordState| matches!(state, ParamRecordState::Missing);
    let params = model.params.iter().filter(|param| missing(&param.state));
    params
        .map(|param| graph.nodes[&param.id].path.clone())
        .collect()
}

impl ResultCheck {
    fn new(
        earlier: &SavedResult,
        run: &Snapshot,
        id: &NodeId,
        policy: RunComparison<'_>,
    ) -> Result<Self> {
        let mut check = Self {
            path: earlier.path.clone(),
            verdict: Verdict::Incomparable,
            before: None,
            after: run.records.get(id).and_then(|record| record.value.clone()),
            reason: None,
        };
        let before = match &earlier.state {
            SavedResultState::Present(value) => value,
            SavedResultState::Unavailable(reason) => {
                // The upgrade is not to blame for this.
                check.reason = Some(format!("had no result before, {reason}"));
                return Ok(check);
            }
        };
        check.before = Some(before.clone());
        let node = run.graph.nodes.get(id);
        if node.is_none_or(|node| node.schema != earlier.schema) {
            let gone = "is no longer in the model";
            let reason = node.map_or(gone, |_| "has another type now");
            check.reason = Some(reason.into());
        } else if let Some((verdict, reason)) = problem(run, id) {
            check.verdict = verdict;
            check.reason = Some(format!("has no result now, {reason}"));
        } else if let Some(after) = &check.after {
            check.verdict = match policy.compare(earlier.schema.as_deref(), before, after)? {
                ValueComparison::Different(_) => Verdict::Changed,
                _ => Verdict::Unchanged,
            };
        } else {
            check.reason = Some("has no saved value to compare".into());
        }
        Ok(check)
    }
}

/// Why a run has no value for a node, traced to where it started.
fn problem<'a>(run: &'a Snapshot, mut id: &'a NodeId) -> Option<(Verdict, String)> {
    let path = |id: &NodeId| match run.graph.nodes.get(id) {
        Some(node) => node.path.clone(),
        None => id.to_string(),
    };
    // Blocked nodes lead to a cause upstream, and the graph has no cycles.
    while let Some(record) = run.records.get(id) {
        id = match (record.outcome, record.blocked_by.first()) {
            (Outcome::Blocked, Some(cause)) => cause,
            (Outcome::Blocked, None) => {
                return Some((Verdict::Failed, format!("{} is blocked", path(id))));
            }
            // Someone has to answer it, which is no fault in the model.
            (Outcome::MissingParam, _) => {
                return Some((Verdict::Incomparable, format!("{} has no value", path(id))));
            }
            (Outcome::Failed, _) => {
                let error = record.error.as_deref().unwrap_or("unknown error");
                return Some((Verdict::Failed, format!("{} failed: {error}", path(id))));
            }
            _ => return None,
        };
    }
    None
}

/// Checks of many saved models by name, displayed as a list of what to look at.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UpgradeChecks(pub BTreeMap<String, UpgradeCheck>);

impl UpgradeChecks {
    /// The names of the models with this verdict.
    pub fn with(&self, verdict: Verdict) -> impl Iterator<Item = &str> {
        let checks = self.0.iter();
        checks.filter_map(move |(name, check)| (check.verdict == verdict).then_some(name.as_str()))
    }
}

impl<N: Into<String>> FromIterator<(N, UpgradeCheck)> for UpgradeChecks {
    fn from_iter<I: IntoIterator<Item = (N, UpgradeCheck)>>(checks: I) -> Self {
        let checks = checks.into_iter();
        Self(checks.map(|(name, check)| (name.into(), check)).collect())
    }
}

impl fmt::Display for UpgradeChecks {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} saved models", self.0.len())?;
        for (verdict, title) in [
            (Verdict::Failed, "Failed"),
            (Verdict::Changed, "Changed"),
            (Verdict::Incomparable, "Not compared"),
            (Verdict::Unchanged, "Unchanged"),
        ] {
            let count = self.with(verdict).count();
            if count == 0 {
                continue;
            }
            write!(out, "\n\n{title}: {count}")?;
            for (name, check) in self.0.iter().filter(|(_, c)| c.verdict == verdict) {
                // Nobody needs to look at the others.
                if verdict != Verdict::Unchanged || !check.unanswered.is_empty() {
                    write!(out, "\n  {name}: {check}")?;
                }
            }
        }
        Ok(())
    }
}

impl fmt::Display for UpgradeCheck {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<_> = self.error.iter().cloned().collect();
        let results = self.results.iter();
        let differing = results.filter(|result| result.verdict != Verdict::Unchanged);
        parts.extend(differing.map(ToString::to_string));
        if self.error.is_none() && self.results.is_empty() {
            parts.push("no earlier results".into());
        }
        if !self.unanswered.is_empty() {
            parts.push(format!("needs {}", self.unanswered.join(", ")));
        }
        if parts.is_empty() {
            parts.push("same results".into());
        }
        out.write_str(&parts.join("; "))
    }
}

impl fmt::Display for ResultCheck {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} ", self.path)?;
        if let Some(reason) = &self.reason {
            return out.write_str(reason);
        }
        let brief = |value: &Option<Json>| match value {
            Some(value) if !value.is_array() && !value.is_object() => Some(value.to_string()),
            _ => None,
        };
        match (self.verdict, brief(&self.before), brief(&self.after)) {
            (Verdict::Unchanged, ..) => out.write_str("is unchanged"),
            (_, Some(before), Some(after)) => {
                write!(out, "{before} → {after}")?;
                let number = |value: &Option<Json>| value.as_ref()?.as_f64();
                match number(&self.before).zip(number(&self.after)) {
                    Some((before, after)) if before != 0.0 => {
                        let percent = (after - before) / before.abs() * 100.0;
                        write!(out, " ({percent:+.2}%)")
                    }
                    _ => Ok(()),
                }
            }
            _ => out.write_str("changed"),
        }
    }
}
