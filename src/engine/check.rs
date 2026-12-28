//! What an upgrade would do to saved models, before anyone relies on it.

use super::{
    Engine, MigrationRegistry, ModelDefinition, Outcome, RerunOptions, ScenarioArtifact, Snapshot,
};
use crate::{
    NodeId, Result,
    audit::{NodeDifference, RunComparison, Status, Verdict},
    persistence::ParamRecordState,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::{collections::BTreeMap, fmt};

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
    /// Upgrade a saved model, calculate the results of its earlier run again
    /// and compare them. Neither artifact is modified.
    ///
    /// Record the earlier run with [`record_run`](Self::record_run) before the
    /// model changes. Without one, this only checks that the model upgrades.
    /// Collect the checks of many models in [`UpgradeChecks`].
    pub fn check_upgrade<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        earlier: Option<&Snapshot>,
        migrations: &MigrationRegistry,
        policy: RunComparison<'_>,
    ) -> UpgradeCheck
    where
        M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let check = match earlier {
            Some(earlier) => self.compare_upgrade::<M>(saved, earlier, migrations, policy),
            None => self.upgrade_only::<M>(saved, migrations),
        };
        check.unwrap_or_else(|error| UpgradeCheck {
            verdict: Verdict::Failed,
            error: Some(error.to_string()),
            unanswered: Vec::new(),
            results: Vec::new(),
        })
    }

    fn upgrade_only<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        migrations: &MigrationRegistry,
    ) -> Result<UpgradeCheck>
    where
        M::Config: DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let upgraded = self.upgrade::<M>(saved, migrations)?.scenario;
        let model = self.restore::<M>(&upgraded)?;
        Ok(UpgradeCheck {
            verdict: Verdict::Incomparable,
            error: None,
            unanswered: unanswered(&upgraded, model.graph().description()),
            results: Vec::new(),
        })
    }

    fn compare_upgrade<M: ModelDefinition>(
        &self,
        saved: &ScenarioArtifact,
        earlier: &Snapshot,
        migrations: &MigrationRegistry,
        policy: RunComparison<'_>,
    ) -> Result<UpgradeCheck>
    where
        M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let options = RerunOptions {
            migrations: Some(migrations),
            ..RerunOptions::default()
        };
        let rerun = self.rerun::<M>(saved, earlier, options)?;
        let current = rerun.execution.archive();
        let report = earlier.compare_run(current, policy)?;
        let mappings = current.saved_model.as_ref().map(|run| &run.node_mappings);
        let results: Vec<_> = report
            .targets
            .keys()
            .map(|id| {
                let new = mappings.and_then(|ids| ids.get(id)).unwrap_or(id);
                ResultCheck::new(&report.nodes[id], (earlier, id), (current, new))
            })
            .collect();
        let verdicts = results.iter().map(|result| result.verdict);
        Ok(UpgradeCheck {
            verdict: verdicts.max().unwrap_or(Verdict::Incomparable),
            error: None,
            unanswered: unanswered(&rerun.model, &current.graph),
            results,
        })
    }
}

fn unanswered(model: &ScenarioArtifact, graph: &crate::graph::Description) -> Vec<String> {
    let missing = |state: &ParamRecordState| matches!(state, ParamRecordState::Missing);
    let params = model.params.iter().filter(|param| missing(&param.state));
    params
        .map(|param| graph.nodes[&param.id].path.clone())
        .collect()
}

impl ResultCheck {
    fn new(row: &NodeDifference, old: (&Snapshot, &NodeId), new: (&Snapshot, &NodeId)) -> Self {
        let value = |(run, id): (&Snapshot, &NodeId)| run.records.get(id)?.value.clone();
        let status = Verdict::from(row.status);
        let (verdict, reason) = if let Some(problem) = problem(old.0, old.1) {
            // The upgrade is not to blame for this.
            let reason = format!("had no result before, {problem}");
            (Verdict::Incomparable, Some(reason))
        } else if row.status == Status::Removed {
            (status, Some("is no longer in the model".into()))
        } else if row.status == Status::Incompatible {
            (status, Some("has another type now".into()))
        } else if let Some(problem) = problem(new.0, new.1) {
            (status, Some(format!("has no result now, {problem}")))
        } else if status == Verdict::Incomparable {
            (status, Some("has no saved value to compare".into()))
        } else {
            (status, None)
        };
        let path = row.baseline_path.as_ref().or(row.candidate_path.as_ref());
        Self {
            path: path.cloned().unwrap_or_else(|| old.1.to_string()),
            verdict,
            before: value(old),
            after: value(new),
            reason,
        }
    }
}

/// Why a run has no value for a node, traced to where it started.
fn problem<'a>(run: &'a Snapshot, mut id: &'a NodeId) -> Option<String> {
    let path = |id: &NodeId| match run.graph.nodes.get(id) {
        Some(node) => node.path.clone(),
        None => id.to_string(),
    };
    // Blocked nodes lead to a cause upstream, and the graph has no cycles.
    while let Some(record) = run.records.get(id) {
        id = match (record.outcome, record.blocked_by.first()) {
            (Outcome::Blocked, Some(cause)) => cause,
            (Outcome::Blocked, None) => return Some(format!("{} is blocked", path(id))),
            (Outcome::MissingParam, _) => return Some(format!("{} has no value", path(id))),
            (Outcome::Failed, _) => {
                let error = record.error.as_deref().unwrap_or("unknown error");
                return Some(format!("{} failed: {error}", path(id)));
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
