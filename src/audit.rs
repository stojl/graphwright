//! Dependency-aware comparison across executions and structural revisions.

use crate::{
    ModuleId, NodeId, Result,
    engine::{Outcome, Snapshot},
    graph::{GraphRevision, NodeDescription},
    query,
    value::{Policy, ValueComparison, serde_compare},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Equal,
    WithinTolerance,
    Changed,
    Added,
    Removed,
    Incompatible,
    Failed,
    Unavailable,
}

/// Align by lineage, or explicitly compare relative stable keys within one
/// model definition across independent lineages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Alignment {
    #[default]
    Lineage,
    StableKeys,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeDifference {
    pub status: Status,
    pub baseline_path: Option<String>,
    pub candidate_path: Option<String>,
    pub baseline_outcome: Option<Outcome>,
    pub candidate_outcome: Option<Outcome>,
    pub metadata_changed: bool,
    pub input_changed: bool,
    pub structure_changed: bool,
    pub implementation_changed: bool,
    pub outcome_changed: bool,
    pub diagnostics_changed: bool,
    pub unexplained_divergence: bool,
    pub detail: Option<Json>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub baseline_graph: GraphRevision,
    pub candidate_graph: GraphRevision,
    pub settings_changed: bool,
    pub alignment: Alignment,
    pub module: Option<ModuleId>,
    pub modules_changed: BTreeSet<ModuleId>,
    pub nodes: BTreeMap<NodeId, NodeDifference>,
    pub baseline_first_divergences: BTreeSet<NodeId>,
    pub baseline_evidence_gaps: BTreeSet<NodeId>,
    pub candidate_evidence_gaps: BTreeSet<NodeId>,
    pub external_dependencies: BTreeSet<NodeId>,
    first: BTreeSet<NodeId>,
}

impl Report {
    /// Value equivalence under the recorded policies. Structural and settings
    /// differences remain available independently in the report.
    pub fn matches(&self) -> bool {
        self.nodes
            .values()
            .all(|node| matches!(node.status, Status::Equal | Status::WithinTolerance))
    }

    pub fn first_divergences(&self) -> &BTreeSet<NodeId> {
        &self.first
    }
}

pub(crate) fn compare(
    a: &Snapshot,
    b: &Snapshot,
    scope: Option<&ModuleId>,
    alignment: Alignment,
    policy: Option<Policy>,
    compare_live: impl Fn(&NodeId, Policy, bool) -> Option<Result<ValueComparison>>,
) -> Result<Report> {
    a.check_format()?;
    b.check_format()?;
    if policy.is_some_and(|policy| !policy.valid()) {
        return Err(query("invalid comparison tolerances"));
    }
    if a.lineage != b.lineage {
        let definition = |snapshot: &Snapshot| {
            snapshot
                .graph
                .modules
                .get(&snapshot.graph.root)
                .map(|module| module.definition.clone())
        };
        if alignment != Alignment::StableKeys || definition(a) != definition(b) {
            return Err(query(
                "executions belong to different model lineages; explicit stable-key alignment requires the same model definition",
            ));
        }
    }
    if let Some(module) = scope
        && !a.graph.modules.contains_key(module)
        && !b.graph.modules.contains_key(module)
    {
        return Err(query(format!("unknown module {module}")));
    }
    let ids: BTreeSet<_> = a.graph.nodes.keys().chain(b.graph.nodes.keys()).collect();
    let mut nodes = BTreeMap::new();
    for id in ids {
        if let Some(scope) = scope
            && !a.graph.contains_node(scope, id)
            && !b.graph.contains_node(scope, id)
        {
            continue;
        }
        let old = a.graph.nodes.get(id);
        let new = b.graph.nodes.get(id);
        let old_record = a.records.get(id);
        let new_record = b.records.get(id);

        let (status, detail) = match (old, new) {
            (None, _) => (Status::Added, None),
            (_, None) => (Status::Removed, None),
            (Some(old), Some(new)) if incompatible(old, new) => (Status::Incompatible, None),
            (_, Some(new)) => {
                use Outcome::{Blocked, Failed, MissingInput, Skipped};
                match (old_record, new_record) {
                    (Some(a), Some(b)) if [a.outcome, b.outcome].contains(&Failed) => (
                        Status::Failed,
                        Some(serde_json::json!({ "baseline": a.error, "candidate": b.error })),
                    ),
                    (Some(a), Some(b))
                        if ![a.outcome, b.outcome]
                            .iter()
                            .any(|s| matches!(s, Blocked | MissingInput | Skipped)) =>
                    {
                        let policy = policy.unwrap_or(new.policy);
                        let compared =
                            if let Some(result) = compare_live(id, policy, new.schema.is_none()) {
                                Some(result?)
                            } else {
                                a.value
                                    .as_ref()
                                    .zip(b.value.as_ref())
                                    .map(|(a, b)| compare_saved(a, b, new, policy))
                                    .transpose()?
                            };
                        match compared {
                            Some(ValueComparison::Equal) => (Status::Equal, None),
                            Some(ValueComparison::WithinTolerance(detail)) => {
                                (Status::WithinTolerance, Some(detail))
                            }
                            Some(ValueComparison::Different(detail)) => {
                                (Status::Changed, Some(detail))
                            }
                            None => (Status::Unavailable, None),
                        }
                    }
                    _ => (Status::Unavailable, None),
                }
            }
        };
        let structure_changed = old.zip(new).is_none_or(|(a, b)| {
            a.arguments != b.arguments || a.incoming != b.incoming || a.conditional != b.conditional
        });
        let implementation_changed = old.zip(new).is_some_and(|(old, new)| {
            a.graph.build != b.graph.build
                || old.implementation != new.implementation
                || old.callable != new.callable
                || old.configuration.as_ref().map(ToString::to_string)
                    != new.configuration.as_ref().map(ToString::to_string)
                || old.fallible != new.fallible
        });
        let unexplained_divergence = status == Status::Changed
            && !structure_changed
            && !implementation_changed
            && a.settings == b.settings
            && old.is_some_and(|node| node.input.is_none() && !node.constant)
            && old_record.zip(new_record).is_some_and(|(before, after)| {
                before.selected_branch == after.selected_branch
                    && before
                        .provenance
                        .as_ref()
                        .zip(after.provenance.as_ref())
                        .is_some_and(|(a, b)| a.dependencies == b.dependencies)
            });
        nodes.insert(
            id.clone(),
            NodeDifference {
                status,
                baseline_path: old.map(|node| node.path.clone()),
                candidate_path: new.map(|node| node.path.clone()),
                baseline_outcome: old_record.map(|record| record.outcome),
                candidate_outcome: new_record.map(|record| record.outcome),
                metadata_changed: old != new,
                input_changed: (old.is_some_and(|node| node.input.is_some())
                    || new.is_some_and(|node| node.input.is_some()))
                    && (matches!(
                        status,
                        Status::Changed
                            | Status::WithinTolerance
                            | Status::Added
                            | Status::Removed
                            | Status::Incompatible
                    ) || old_record
                        .zip(new_record)
                        .is_some_and(|(a, b)| normalize(a.outcome) != normalize(b.outcome))),
                structure_changed,
                implementation_changed,
                outcome_changed: old_record.map(|record| normalize(record.outcome))
                    != new_record.map(|record| normalize(record.outcome)),
                diagnostics_changed: old_record.zip(new_record).is_some_and(|(a, b)| {
                    a.diagnostics != b.diagnostics
                        || a.error != b.error
                        || a.error_details != b.error_details
                        || a.blocked_by != b.blocked_by
                }),
                unexplained_divergence,
                detail,
            },
        );
    }

    let divergent: BTreeSet<_> = nodes
        .iter()
        .filter_map(|(id, node)| (node.status == Status::Changed).then_some(id.clone()))
        .collect();
    let (baseline_first_divergences, baseline_evidence_gaps) = frontier(a, &divergent, &nodes);
    let (first, candidate_evidence_gaps) = frontier(b, &divergent, &nodes);
    let external_dependencies = if scope.is_some() {
        [a, b]
            .into_iter()
            .flat_map(|snapshot| {
                nodes
                    .keys()
                    .flat_map(move |id| actual_dependencies(snapshot, id))
            })
            .filter(|id| !nodes.contains_key(*id))
            .cloned()
            .collect()
    } else {
        BTreeSet::new()
    };
    let modules_changed = a
        .graph
        .modules
        .keys()
        .chain(b.graph.modules.keys())
        .filter(|id| {
            scope.is_none_or(|scope| {
                a.graph.contains_module(scope, id) || b.graph.contains_module(scope, id)
            }) && a.graph.modules.get(*id) != b.graph.modules.get(*id)
        })
        .cloned()
        .collect();
    Ok(Report {
        baseline_graph: a.graph.revision.clone(),
        candidate_graph: b.graph.revision.clone(),
        settings_changed: a.settings != b.settings,
        alignment,
        module: scope.cloned(),
        modules_changed,
        nodes,
        baseline_first_divergences,
        baseline_evidence_gaps,
        candidate_evidence_gaps,
        external_dependencies,
        first,
    })
}

fn incompatible(old: &NodeDescription, new: &NodeDescription) -> bool {
    old.schema != new.schema
        || (old.schema.is_none() && old.rust_type != new.rust_type)
        || old.input.is_some() != new.input.is_some()
        || old.constant != new.constant
}

fn compare_saved(
    a: &Json,
    b: &Json,
    descriptor: &NodeDescription,
    policy: Policy,
) -> Result<ValueComparison> {
    if matches!(descriptor.schema.as_deref(), Some("f64@1" | "f32@1")) {
        let decode = |json: &Json| -> Result<f64> {
            if let Some(number) = json.as_f64() {
                return Ok(number);
            }
            let bits = json
                .as_str()
                .ok_or_else(|| query("invalid persisted floating-point value"))?;
            match descriptor.schema.as_deref() {
                Some("f32@1") => {
                    u32::from_str_radix(bits, 16).map(|bits| f64::from(f32::from_bits(bits)))
                }
                _ => u64::from_str_radix(bits, 16).map(f64::from_bits),
            }
            .map_err(|error| query(format!("invalid persisted floating-point value: {error}")))
        };
        return Ok(policy.compare_f64(decode(a)?, decode(b)?));
    }
    Ok(serde_compare(a, b, policy))
}

fn normalize(outcome: Outcome) -> Outcome {
    if outcome == Outcome::Reused {
        Outcome::Evaluated
    } else {
        outcome
    }
}

fn actual_dependencies<'a>(snapshot: &'a Snapshot, id: &NodeId) -> &'a [NodeId] {
    let Some(record) = snapshot.records.get(id) else {
        return &[];
    };
    if snapshot.format_version == 0
        && record.outcome != Outcome::Skipped
        && let Some(node) = snapshot.graph.nodes.get(id)
        && !node.conditional
    {
        return &node.dependencies;
    }
    &record.actual_dependencies
}

fn frontier(
    snapshot: &Snapshot,
    divergent: &BTreeSet<NodeId>,
    differences: &BTreeMap<NodeId, NodeDifference>,
) -> (BTreeSet<NodeId>, BTreeSet<NodeId>) {
    let mut first = BTreeSet::new();
    let mut gaps = BTreeSet::new();
    for id in divergent {
        let mut stack: Vec<_> = actual_dependencies(snapshot, id).iter().collect();
        let mut seen = BTreeSet::from([id]);
        let mut upstream_differs = false;
        while let Some(upstream) = stack.pop() {
            if seen.insert(upstream) {
                upstream_differs |= divergent.contains(upstream);
                if differences.get(upstream).is_none_or(|difference| {
                    !matches!(
                        difference.status,
                        Status::Equal | Status::WithinTolerance | Status::Changed
                    )
                }) {
                    gaps.insert(upstream.clone());
                }
                stack.extend(actual_dependencies(snapshot, upstream));
            }
        }
        if !upstream_differs {
            first.insert(id.clone());
        }
    }
    (first, gaps)
}
