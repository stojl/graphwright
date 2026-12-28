//! Dependency-aware comparison across executions and structural revisions.

use crate::{
    ModuleId, NodeId, Result, Value,
    engine::{NodeRecord, Outcome, SNAPSHOT_FORMAT, Snapshot, history::compatible_value},
    graph::{BuildCompatibility, GraphRevision, NodeDescription},
    query,
    value::{Erased, ErasedCodec, downcast},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    sync::LazyLock,
};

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
    /// The node exists, but an execution did not observe it.
    NotRecorded,
}

/// The overall result of a comparison, ordered by severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Unchanged,
    Changed,
    /// At least one value has no counterpart or no usable evidence.
    Incomparable,
    Failed,
}

impl From<Status> for Verdict {
    fn from(status: Status) -> Self {
        match status {
            Status::Equal | Status::WithinTolerance => Self::Unchanged,
            Status::Changed => Self::Changed,
            Status::Added
            | Status::Removed
            | Status::Incompatible
            | Status::Unavailable
            | Status::NotRecorded => Self::Incomparable,
            Status::Failed => Self::Failed,
        }
    }
}

/// Align by lineage, or explicitly compare relative stable keys within one
/// model definition across independent lineages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Alignment {
    #[default]
    Lineage,
    StableKeys,
}

/// The outcome of comparing two values, with details for the report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ValueComparison {
    Equal,
    WithinTolerance(Json),
    Different(Json),
}

impl ValueComparison {
    /// Compare canonical encodings of a type without its own comparator.
    pub(crate) fn of_encoded(baseline: &Json, candidate: &Json) -> Self {
        if baseline == candidate {
            Self::Equal
        } else {
            Self::Different(serde_json::json!({ "baseline": baseline, "candidate": candidate }))
        }
    }
}

type Compare = dyn Fn(&Erased, &Erased) -> Result<ValueComparison> + Send + Sync;

struct Comparator {
    codec: Option<ErasedCodec>,
    compare: Box<Compare>,
}

/// How to compare values of particular types. Other types use exact equality
/// for primitives and equality of their encodings otherwise.
///
/// Saved values are matched by schema, so comparing them needs no graph.
///
/// ```
/// use graphwright::audit::{Comparators, Comparison, ValueComparison};
///
/// let comparators = Comparators::new().with(|before: &f64, after: &f64| {
///     let change = after - before;
///     if change == 0.0 {
///         ValueComparison::Equal
///     } else if change.abs() < 0.01 {
///         ValueComparison::WithinTolerance(change.into())
///     } else {
///         ValueComparison::Different(change.into())
///     }
/// });
/// let options = Comparison {
///     comparators: Some(&comparators),
///     ..Comparison::default()
/// };
/// ```
#[derive(Default)]
pub struct Comparators(HashMap<TypeId, Comparator>);

impl fmt::Debug for Comparators {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Comparators")
            .field("types", &self.0.len())
            .finish()
    }
}

static PRIMITIVES: LazyLock<Comparators> = LazyLock::new(Comparators::primitives);

pub(crate) fn primitive_codecs() -> impl Iterator<Item = (TypeId, ErasedCodec)> {
    PRIMITIVES
        .0
        .iter()
        .filter_map(|(id, known)| Some((*id, known.codec.clone()?)))
}

impl Comparators {
    pub fn new() -> Self {
        Self::default()
    }

    /// Compare values of type `T` with this function, replacing any earlier one.
    pub fn with<T: Value>(
        mut self,
        compare: impl Fn(&T, &T) -> ValueComparison + Send + Sync + 'static,
    ) -> Self {
        self.insert(move |a, b| Ok(compare(a, b)));
        self
    }

    fn insert<T: Value>(
        &mut self,
        compare: impl Fn(&T, &T) -> Result<ValueComparison> + Send + Sync + 'static,
    ) {
        self.0.insert(
            TypeId::of::<T>(),
            Comparator {
                codec: T::codec().map(ErasedCodec::new),
                compare: Box::new(move |a, b| compare(downcast(a)?, downcast(b)?)),
            },
        );
    }

    fn primitives() -> Self {
        let mut known = Self::new();
        macro_rules! exact {
            ($($ty:ty),+ $(,)?) => {$(known.primitive::<$ty>(PartialEq::eq);)+};
        }
        exact!((), bool, String, char, Json);
        exact!(
            u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize
        );
        known.primitive::<f32>(|a, b| a == b || (a.is_nan() && b.is_nan()));
        known.primitive::<f64>(|a, b| a == b || (a.is_nan() && b.is_nan()));
        known
    }

    fn primitive<T: Value>(&mut self, equal: fn(&T, &T) -> bool) {
        let codec = T::codec().expect("primitives are persistent");
        self.insert(move |a: &T, b: &T| {
            if equal(a, b) {
                return Ok(ValueComparison::Equal);
            }
            Ok(ValueComparison::Different(serde_json::json!({
                "baseline": codec.encode(a)?,
                "candidate": codec.encode(b)?,
            })))
        });
    }

    /// The application's comparator for a type, or the one for a primitive.
    pub(crate) fn for_type(custom: Option<&Self>, id: TypeId) -> Option<&Compare> {
        let known = custom.and_then(|custom| custom.0.get(&id));
        let known = known.or_else(|| PRIMITIVES.0.get(&id))?;
        Some(known.compare.as_ref())
    }

    /// As [`Self::for_type`], for values known only by their schema.
    pub(crate) fn for_schema<'a>(
        custom: Option<&'a Self>,
        schema: &str,
    ) -> Option<(&'a ErasedCodec, &'a Compare)> {
        let find = |known: &'a Self| {
            known.0.values().find_map(|known| {
                let codec = known.codec.as_ref()?;
                (codec.schema == schema).then_some((codec, known.compare.as_ref()))
            })
        };
        custom.and_then(find).or_else(|| find(&PRIMITIVES))
    }
}

/// Scope, alignment and value policy of a comparison. Defaults to exact
/// comparison of whole graphs of one lineage.
#[derive(Clone, Copy, Debug, Default)]
pub struct Comparison<'a> {
    pub module: Option<&'a ModuleId>,
    pub alignment: Alignment,
    pub comparators: Option<&'a Comparators>,
}

/// Comparison policy for a saved run. Defaults to exact comparison.
#[derive(Clone, Copy, Debug, Default)]
pub struct RunComparison<'a> {
    pub comparators: Option<&'a Comparators>,
    pub float_tolerance: Option<FloatTolerance>,
}

/// Absolute or relative tolerance for finite floating-point values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatTolerance {
    absolute: f64,
    relative: f64,
}

impl FloatTolerance {
    pub fn new(absolute: f64, relative: f64) -> Result<Self> {
        if [absolute, relative]
            .into_iter()
            .any(|v| !v.is_finite() || v < 0.0)
        {
            return Err(query("float tolerances must be finite and nonnegative"));
        }
        Ok(Self { absolute, relative })
    }

    pub(crate) fn matches(self, a: f64, b: f64) -> bool {
        if !a.is_finite() || !b.is_finite() {
            return false;
        }
        let delta = (a - b).abs();
        let scale = a.abs().max(b.abs());
        let relative = if delta.is_finite() {
            delta / scale
        } else {
            (a / scale - b / scale).abs()
        };
        delta <= self.absolute || relative <= self.relative
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeDifference {
    pub status: Status,
    pub baseline_path: Option<String>,
    pub candidate_path: Option<String>,
    pub baseline_outcome: Option<Outcome>,
    pub candidate_outcome: Option<Outcome>,
    pub metadata_changed: bool,
    pub param_changed: bool,
    /// Committed occurrence change when both sides observed the slot within
    /// one lineage, independently of any retained content comparison.
    #[serde(default)]
    pub param_occurrence_changed: Option<bool>,
    pub structure_changed: bool,
    #[serde(default)]
    pub invalidation_changed: bool,
    #[serde(default)]
    pub schema_changed: bool,
    pub implementation_changed: bool,
    #[serde(default)]
    pub implementation_unverified: bool,
    pub outcome_changed: bool,
    pub diagnostics_changed: bool,
    pub unexplained_divergence: bool,
    pub detail: Option<Json>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub baseline_value: Option<Json>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::persistence::optional_json"
    )]
    pub candidate_value: Option<Json>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub baseline_graph: GraphRevision,
    pub candidate_graph: GraphRevision,
    pub settings_changed: bool,
    #[serde(default)]
    pub resource_context_changed: bool,
    #[serde(default)]
    pub implementation: BuildCompatibility,
    pub alignment: Alignment,
    pub module: Option<ModuleId>,
    pub modules_changed: BTreeSet<ModuleId>,
    pub nodes: BTreeMap<NodeId, NodeDifference>,
    /// Comparison of the explicitly selected historical targets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub targets: BTreeMap<NodeId, Status>,
    pub baseline_first_divergences: BTreeSet<NodeId>,
    #[serde(default)]
    pub source_changes: BTreeSet<NodeId>,
    #[serde(default)]
    pub baseline_computed_frontier: BTreeSet<NodeId>,
    #[serde(default)]
    pub candidate_computed_frontier: BTreeSet<NodeId>,
    pub baseline_evidence_gaps: BTreeSet<NodeId>,
    pub candidate_evidence_gaps: BTreeSet<NodeId>,
    pub external_dependencies: BTreeSet<NodeId>,
    #[serde(default)]
    pub baseline_external_links: BTreeMap<NodeId, BTreeSet<NodeId>>,
    #[serde(default)]
    pub candidate_external_links: BTreeMap<NodeId, BTreeSet<NodeId>>,
    first: BTreeSet<NodeId>,
}

impl Report {
    /// Value equivalence under the recorded policies. Structural and settings
    /// differences remain available independently in the report.
    pub fn matches(&self) -> bool {
        self.verdict() == Verdict::Unchanged
    }

    /// The most severe status among the selected targets, or among all nodes
    /// when the comparison selected none.
    pub fn verdict(&self) -> Verdict {
        let worst = |statuses: &mut dyn Iterator<Item = Status>| {
            statuses
                .map(Verdict::from)
                .max()
                .unwrap_or(Verdict::Unchanged)
        };
        if self.targets.is_empty() {
            worst(&mut self.nodes.values().map(|node| node.status))
        } else {
            worst(&mut self.targets.values().copied())
        }
    }

    pub fn first_divergences(&self) -> &BTreeSet<NodeId> {
        &self.first
    }
}

pub(crate) fn compare(
    a: &Snapshot,
    b: &Snapshot,
    options: Comparison<'_>,
    compare_values: impl Fn(&NodeId, &NodeId) -> Result<Option<ValueComparison>>,
) -> Result<Report> {
    compare_inner(a, b, options, None, compare_values)
}

pub(crate) struct Selected<'a> {
    pub targets: BTreeSet<NodeId>,
    pub mappings: &'a BTreeMap<NodeId, NodeId>,
}

pub(crate) fn compare_run(
    a: &Snapshot,
    b: &Snapshot,
    selected: Selected<'_>,
    compare_values: impl Fn(&NodeId, &NodeId) -> Result<Option<ValueComparison>>,
) -> Result<Report> {
    compare_inner(a, b, Comparison::default(), Some(selected), compare_values)
}

fn compare_inner(
    a: &Snapshot,
    b: &Snapshot,
    Comparison {
        module: scope,
        alignment,
        comparators: _,
    }: Comparison<'_>,
    selected: Option<Selected<'_>>,
    compare_values: impl Fn(&NodeId, &NodeId) -> Result<Option<ValueComparison>>,
) -> Result<Report> {
    a.check_format()?;
    b.check_format()?;
    if a.format_version != SNAPSHOT_FORMAT || b.format_version != SNAPSHOT_FORMAT {
        return Err(query(format!(
            "execution comparison requires evidence format {SNAPSHOT_FORMAT} (baseline {}, candidate {})",
            a.format_version, b.format_version,
        )));
    }
    if a.lineage.is_none() || a.lineage != b.lineage {
        let definition = |snapshot: &Snapshot| {
            snapshot
                .graph
                .modules
                .get(&snapshot.graph.root)
                .map(|module| module.definition.clone())
        };
        let baseline = definition(a);
        if alignment != Alignment::StableKeys || baseline.is_none() || baseline != definition(b) {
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
    let mappings = selected.as_ref().map(|selection| selection.mappings);
    let reverse: BTreeMap<_, _> = mappings
        .into_iter()
        .flatten()
        .map(|(old, new)| (new, old))
        .collect();
    let baseline_id = |id| reverse.get(id).copied().unwrap_or(id);
    let candidate_id = |id| mappings.and_then(|m| m.get(id)).unwrap_or(id);
    let ids: BTreeSet<_> = match &selected {
        Some(selection) => {
            let before = dependencies_of(a, selection.targets.iter());
            let after = dependencies_of(b, selection.targets.iter().map(candidate_id));
            before
                .into_iter()
                .chain(after.into_iter().map(baseline_id))
                .collect()
        }
        None => a.graph.nodes.keys().chain(b.graph.nodes.keys()).collect(),
    };
    let implementation = BuildCompatibility::compare(
        &a.graph.build,
        a.graph.build_identity.as_deref(),
        &b.graph.build,
        b.graph.build_identity.as_deref(),
    );
    let same_compilation =
        a.graph_revision_id != Default::default() && a.graph_revision_id == b.graph_revision_id;
    let mut nodes = BTreeMap::new();
    for id in ids {
        if let Some(scope) = scope
            && !a.graph.contains_node(scope, id)
            && !b.graph.contains_node(scope, id)
        {
            continue;
        }
        let next = candidate_id(id);
        let old = a.graph.nodes.get(id);
        let new = b.graph.nodes.get(next);
        let old_record = a.records.get(id);
        let new_record = b.records.get(next);

        let schema_changed = old.zip(new).is_some_and(|(old, new)| {
            if selected.is_some() {
                !compatible_value(old, new)
            } else {
                !b.graph.compatible_node(&a.graph, id)
            }
        });
        let (status, detail) = match (old, new) {
            (None, _) => (Status::Added, None),
            (_, None) => (Status::Removed, None),
            _ if schema_changed => (Status::Incompatible, None),
            (_, Some(_)) => {
                use Outcome::{Blocked, Failed, MissingParam, Skipped};
                match (old_record, new_record) {
                    (Some(a), Some(b)) if [a.outcome, b.outcome].contains(&Failed) => (
                        Status::Failed,
                        Some(serde_json::json!({ "baseline": a.error, "candidate": b.error })),
                    ),
                    (Some(a), Some(b))
                        if ![a.outcome, b.outcome]
                            .iter()
                            .any(|s| matches!(s, Blocked | MissingParam | Skipped)) =>
                    {
                        match compare_values(id, next)? {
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
                    _ if selected.is_some() => {
                        let before = failed_dependencies(a, old_record);
                        let after = failed_dependencies(b, new_record);
                        if !before.is_empty() || !after.is_empty() {
                            (
                                Status::Failed,
                                Some(serde_json::json!({
                                    "baseline_dependencies": before,
                                    "candidate_dependencies": after,
                                })),
                            )
                        } else if [old_record, new_record]
                            .into_iter()
                            .any(|r| r.is_none_or(|r| r.outcome == Skipped))
                        {
                            (Status::NotRecorded, None)
                        } else {
                            (Status::Unavailable, None)
                        }
                    }
                    _ => (Status::Unavailable, None),
                }
            }
        };
        let structure_changed = old.zip(new).is_none_or(|(a, b)| {
            a.arguments != b.arguments || a.incoming != b.incoming || a.conditional != b.conditional
        }) || old.zip(new).is_some_and(|(node, _)| {
            !crate::graph::same_bindings(&a.graph, &b.graph, &node.incoming)
        });
        let computation = |node: &NodeDescription| node.param.is_none() && !node.constant;
        let operations = old
            .filter(|node| computation(node))
            .zip(new.filter(|node| computation(node)));
        let implementation_changed = operations.is_some_and(|(old, new)| {
            implementation == BuildCompatibility::Changed
                || old.implementation != new.implementation
                || old.callable != new.callable
                || old.binding != new.binding
                || old.configuration.as_ref().map(ToString::to_string)
                    != new.configuration.as_ref().map(ToString::to_string)
                || old.fallible != new.fallible
        });
        let implementation_unverified = !implementation_changed
            && !same_compilation
            && operations.is_some_and(|(old, new)| {
                implementation == BuildCompatibility::Unverified
                    || old.local_binding
                    || new.local_binding
            });
        let param_occurrence_changed = if a.lineage.is_some()
            && a.lineage == b.lineage
            && old
                .zip(new)
                .is_some_and(|(old, new)| old.param.is_some() && new.param.is_some())
        {
            observed_param(old_record)
                .zip(observed_param(new_record))
                .map(|(old, new)| old != new)
        } else {
            None
        };
        let invalidation_changed = a.lineage.is_some()
            && a.lineage == b.lineage
            && old_record
                .and_then(|record| record.invalidation_generation)
                .zip(new_record.and_then(|record| record.invalidation_generation))
                .is_some_and(|(before, after)| before != after);
        let unexplained_divergence = status == Status::Changed
            && !structure_changed
            && !implementation_changed
            && !implementation_unverified
            && !invalidation_changed
            && a.graph.resource_context == b.graph.resource_context
            && a.settings == b.settings
            && old.is_some_and(|node| node.param.is_none() && !node.constant)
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
                metadata_changed: old
                    .zip(new)
                    .is_some_and(|(old, new)| metadata_changed(old, new)),
                param_changed: (old.is_some_and(|node| node.param.is_some())
                    || new.is_some_and(|node| node.param.is_some()))
                    && (param_occurrence_changed == Some(true)
                        || matches!(
                            status,
                            Status::Changed
                                | Status::WithinTolerance
                                | Status::Added
                                | Status::Removed
                                | Status::Incompatible
                        )
                        || old_record.zip(new_record).is_some_and(|(a, b)| {
                            matches!(
                                (a.outcome, b.outcome),
                                (Outcome::Param, Outcome::MissingParam)
                                    | (Outcome::MissingParam, Outcome::Param)
                            )
                        })),
                param_occurrence_changed,
                structure_changed,
                invalidation_changed,
                schema_changed,
                implementation_changed,
                implementation_unverified,
                outcome_changed: old_record.map(|record| normalize(record.outcome))
                    != new_record.map(|record| normalize(record.outcome)),
                diagnostics_changed: old_record.zip(new_record).is_some_and(|(a, b)| {
                    a.diagnostics != b.diagnostics
                        || a.error != b.error
                        || a.error_sources != b.error_sources
                        || a.error_details != b.error_details
                        || a.error_encoding_error != b.error_encoding_error
                        || a.blocked_by != b.blocked_by
                }),
                unexplained_divergence,
                detail,
                baseline_value: raw_difference(a, id, status, selected.is_some())?,
                candidate_value: raw_difference(b, next, status, selected.is_some())?,
            },
        );
    }

    let targets: BTreeMap<_, _> = selected
        .iter()
        .flat_map(|selection| &selection.targets)
        .map(|id| {
            let status = nodes[id].status;
            let status = if !matches!(
                status,
                Status::Removed | Status::Added | Status::Incompatible
            ) && (!a.requested.contains(id)
                || !b.requested.contains(candidate_id(id)))
            {
                Status::NotRecorded
            } else {
                status
            };
            (id.clone(), status)
        })
        .collect();
    let mut divergent: BTreeSet<_> = nodes
        .iter()
        .filter_map(|(id, node)| (node.status == Status::Changed).then_some(id.clone()))
        .collect();
    if selected.is_some() {
        let changed = targets
            .iter()
            .filter_map(|(id, status)| (*status == Status::Changed).then_some(id));
        let relevant: BTreeSet<_> = dependencies_of(a, changed.clone())
            .into_iter()
            .chain(
                dependencies_of(b, changed.map(candidate_id))
                    .into_iter()
                    .map(baseline_id),
            )
            .collect();
        divergent.retain(|id| relevant.contains(id));
    }
    let (baseline_first_divergences, baseline_evidence_gaps) =
        frontier(a, &divergent, &nodes, None, &BTreeMap::new());
    let (first, candidate_evidence_gaps) = frontier(b, &divergent, &nodes, mappings, &reverse);
    let source = |id: &NodeId| {
        a.graph
            .nodes
            .get(id)
            .into_iter()
            .chain(
                b.graph
                    .nodes
                    .get(mappings.and_then(|m| m.get(id)).unwrap_or(id)),
            )
            .any(|node| node.param.is_some() || node.constant)
    };
    let source_changes = nodes
        .iter()
        .filter(|(id, row)| {
            source(id)
                && (row.param_changed
                    || row.outcome_changed
                    || row.schema_changed
                    || matches!(
                        row.status,
                        Status::Changed | Status::Added | Status::Removed
                    ))
        })
        .map(|(id, _)| id.clone())
        .collect();
    let computed: BTreeSet<_> = divergent.iter().filter(|id| !source(id)).cloned().collect();
    let (baseline_computed_frontier, _) = frontier(a, &computed, &nodes, None, &BTreeMap::new());
    let (candidate_computed_frontier, _) = frontier(b, &computed, &nodes, mappings, &reverse);
    let baseline_external_links = scope.map_or_else(BTreeMap::new, |_| external_links(a, &nodes));
    let candidate_external_links = scope.map_or_else(BTreeMap::new, |_| external_links(b, &nodes));
    let external_dependencies = baseline_external_links
        .values()
        .chain(candidate_external_links.values())
        .flatten()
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
        resource_context_changed: a.graph.resource_context != b.graph.resource_context,
        implementation,
        alignment,
        module: scope.cloned(),
        modules_changed,
        nodes,
        targets,
        baseline_first_divergences,
        source_changes,
        baseline_computed_frontier,
        candidate_computed_frontier,
        baseline_evidence_gaps,
        candidate_evidence_gaps,
        external_dependencies,
        baseline_external_links,
        candidate_external_links,
        first,
    })
}

fn raw_difference(
    snapshot: &Snapshot,
    id: &NodeId,
    status: Status,
    historical: bool,
) -> Result<Option<Json>> {
    if historical && status != Status::Equal && snapshot.records.contains_key(id) {
        return Ok(snapshot.verified_value(id)?.cloned());
    }
    Ok(None)
}

fn failed_dependencies<'a>(
    snapshot: &'a Snapshot,
    record: Option<&'a NodeRecord>,
) -> BTreeMap<&'a NodeId, Option<&'a str>> {
    record
        .into_iter()
        .flat_map(|record| &record.blocked_by)
        .filter_map(|id| {
            let failure = snapshot
                .records
                .get(id)
                .filter(|row| row.outcome == Outcome::Failed)?;
            Some((id, failure.error.as_deref()))
        })
        .collect()
}

fn dependencies_of<'a>(
    snapshot: &'a Snapshot,
    roots: impl IntoIterator<Item = &'a NodeId>,
) -> BTreeSet<&'a NodeId> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<_> = roots.into_iter().collect();
    while let Some(id) = stack.pop() {
        if seen.insert(id) {
            stack.extend(actual_dependencies(snapshot, id));
        }
    }
    seen
}

fn observed_param(record: Option<&NodeRecord>) -> Option<Option<uuid::Uuid>> {
    let record = record?;
    match record.outcome {
        Outcome::Param => Some(Some(record.provenance.as_ref()?.value_revision)),
        Outcome::MissingParam => Some(None),
        _ => None,
    }
}

fn metadata_changed(old: &NodeDescription, new: &NodeDescription) -> bool {
    old.path != new.path
        || old.name != new.name
        || old.label != new.label
        || old.description != new.description
        || old.public != new.public
        || old.published_shape != new.published_shape
        || old
            .param
            .as_ref()
            .zip(new.param.as_ref())
            .is_some_and(|(old, new)| old.label != new.label || old.description != new.description)
}

fn external_links(
    snapshot: &Snapshot,
    scope: &BTreeMap<NodeId, NodeDifference>,
) -> BTreeMap<NodeId, BTreeSet<NodeId>> {
    scope
        .keys()
        .filter_map(|id| {
            let mut stack: Vec<_> = actual_dependencies(snapshot, id).iter().collect();
            let mut seen = BTreeSet::from([id]);
            let mut external = BTreeSet::new();
            while let Some(upstream) = stack.pop() {
                if seen.insert(upstream) {
                    if !scope.contains_key(upstream) {
                        external.insert(upstream.clone());
                    }
                    stack.extend(actual_dependencies(snapshot, upstream));
                }
            }
            (!external.is_empty()).then(|| (id.clone(), external))
        })
        .collect()
}

fn normalize(outcome: Outcome) -> Outcome {
    if outcome == Outcome::Reused {
        Outcome::Evaluated
    } else {
        outcome
    }
}

fn actual_dependencies<'a>(snapshot: &'a Snapshot, id: &NodeId) -> &'a [NodeId] {
    snapshot
        .records
        .get(id)
        .map_or(&[], |record| record.actual_dependencies.as_slice())
}

fn frontier(
    snapshot: &Snapshot,
    divergent: &BTreeSet<NodeId>,
    differences: &BTreeMap<NodeId, NodeDifference>,
    mappings: Option<&BTreeMap<NodeId, NodeId>>,
    reverse: &BTreeMap<&NodeId, &NodeId>,
) -> (BTreeSet<NodeId>, BTreeSet<NodeId>) {
    let mut first = BTreeSet::new();
    let mut gaps = BTreeSet::new();
    for id in divergent {
        let actual = mappings.and_then(|m| m.get(id)).unwrap_or(id);
        let mut stack: Vec<_> = actual_dependencies(snapshot, actual).iter().collect();
        let mut seen = BTreeSet::from([actual]);
        let mut upstream_differs = false;
        while let Some(upstream) = stack.pop() {
            if seen.insert(upstream) {
                let logical = reverse.get(upstream).copied().unwrap_or(upstream);
                upstream_differs |= divergent.contains(logical);
                if differences.get(logical).is_none_or(|difference| {
                    !matches!(
                        difference.status,
                        Status::Equal | Status::WithinTolerance | Status::Changed
                    )
                }) {
                    gaps.insert(logical.clone());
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
