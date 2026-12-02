//! Dependency-aware comparison across executions and structural revisions.

use crate::{
    ModuleId, NodeId, Result,
    engine::{Outcome, Snapshot},
    graph::{Description, GraphRevision, NodeDescription},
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeDifference {
    pub status: Status,
    pub baseline_path: Option<String>,
    pub candidate_path: Option<String>,
    pub baseline_outcome: Option<Outcome>,
    pub candidate_outcome: Option<Outcome>,
    pub metadata_changed: bool,
    pub detail: Option<Json>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub baseline_graph: GraphRevision,
    pub candidate_graph: GraphRevision,
    pub settings_changed: bool,
    pub module: Option<ModuleId>,
    pub modules_changed: BTreeSet<ModuleId>,
    pub nodes: BTreeMap<NodeId, NodeDifference>,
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
    compare_live: impl Fn(&NodeId, Policy, bool) -> Option<Result<ValueComparison>>,
) -> Result<Report> {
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
                use Outcome::{Blocked, Failed, Skipped};
                match (old_record, new_record) {
                    (Some(a), Some(b)) if [a.outcome, b.outcome].contains(&Failed) => (
                        Status::Failed,
                        Some(serde_json::json!({ "baseline": a.error, "candidate": b.error })),
                    ),
                    (Some(a), Some(b))
                        if ![a.outcome, b.outcome]
                            .iter()
                            .any(|s| matches!(s, Blocked | Skipped)) =>
                    {
                        let compared = if let Some(result) =
                            compare_live(id, new.policy, new.schema.is_none())
                        {
                            Some(result?)
                        } else {
                            a.value
                                .as_ref()
                                .zip(b.value.as_ref())
                                .map(|(a, b)| compare_saved(a, b, new))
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
        nodes.insert(
            id.clone(),
            NodeDifference {
                status,
                baseline_path: old.map(|node| node.path.clone()),
                candidate_path: new.map(|node| node.path.clone()),
                baseline_outcome: old_record.map(|record| record.outcome),
                candidate_outcome: new_record.map(|record| record.outcome),
                metadata_changed: old != new,
                detail,
            },
        );
    }

    let divergent: BTreeSet<_> = nodes
        .iter()
        .filter_map(|(id, node)| {
            matches!(
                node.status,
                Status::Changed
                    | Status::Added
                    | Status::Removed
                    | Status::Incompatible
                    | Status::Failed
            )
            .then_some(id.clone())
        })
        .collect();
    let first = divergent
        .iter()
        .filter(|id| {
            let graph = if b.graph.nodes.contains_key(*id) {
                &b.graph
            } else {
                &a.graph
            };
            !has_changed_ancestor(graph, id, &divergent)
        })
        .cloned()
        .collect();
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
        module: scope.cloned(),
        modules_changed,
        nodes,
        first,
    })
}

fn incompatible(old: &NodeDescription, new: &NodeDescription) -> bool {
    old.schema != new.schema
        || (old.schema.is_none() && old.rust_type != new.rust_type)
        || old.input.is_some() != new.input.is_some()
}

fn compare_saved(a: &Json, b: &Json, descriptor: &NodeDescription) -> Result<ValueComparison> {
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
        return Ok(descriptor.policy.compare_f64(decode(a)?, decode(b)?));
    }
    Ok(serde_compare(a, b, descriptor.policy))
}

fn has_changed_ancestor(graph: &Description, id: &NodeId, divergent: &BTreeSet<NodeId>) -> bool {
    let mut stack: Vec<_> = graph
        .nodes
        .get(id)
        .into_iter()
        .flat_map(|node| &node.dependencies)
        .collect();
    let mut seen = BTreeSet::from([id]);
    while let Some(upstream) = stack.pop() {
        if seen.insert(upstream) {
            if divergent.contains(upstream) {
                return true;
            }
            stack.extend(
                graph
                    .nodes
                    .get(upstream)
                    .into_iter()
                    .flat_map(|node| &node.dependencies),
            );
        }
    }
    false
}
