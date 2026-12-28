//! Saved models and runs, and what changed between two of them.

use crate::layout::{self, Children};
use graphwright::{
    NodeId, PublishedValue,
    audit::{Alignment, Comparison, NodeDifference, Report, Status},
    engine::{NodeRecord, Outcome, Snapshot},
    graph::{Description, NodeDescription},
    persistence::read_json,
};
use serde_json::Value as Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

const LISTED_DIFFERENCES: usize = 40;

/// A model description, with the evidence of one run if there is any.
pub struct Run {
    pub name: String,
    pub graph: Arc<Description>,
    pub snapshot: Option<Snapshot>,
    consumers: BTreeMap<NodeId, Vec<NodeId>>,
    pub children: Children,
}

/// What is known about a node's value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shown<'a> {
    Value(&'a Json),
    /// The published part of a structured value, or of one that is not saved.
    Published(&'a PublishedValue),
    /// The model's default, in a file that records no run.
    Default(&'a Json),
    Missing(&'static str),
}

impl Run {
    pub fn open(path: &Path) -> Result<Self, String> {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let name = name.to_string_lossy().into_owned();
        let fail = |error: &dyn std::fmt::Display| format!("Could not open {name}. {error}");
        let json: Json = read_json(path).map_err(|error| fail(&error))?;
        if json.get("records").is_some() && json.get("graph").is_some() {
            let snapshot: Snapshot = serde_json::from_value(json).map_err(|error| fail(&error))?;
            snapshot.check_format().map_err(|error| fail(&error))?;
            Ok(Self::new(name, snapshot.graph.clone(), Some(snapshot)))
        } else if json.get("nodes").is_some() && json.get("modules").is_some() {
            let graph: Description = serde_json::from_value(json).map_err(|error| fail(&error))?;
            Ok(Self::new(name, graph.into(), None))
        } else {
            Err(fail(
                &"It is not a saved run (execution.archive()) or a graph description.",
            ))
        }
    }

    pub fn new(name: String, graph: Arc<Description>, snapshot: Option<Snapshot>) -> Self {
        let mut consumers: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (id, node) in &graph.nodes {
            for dependency in node.dependencies.iter().collect::<BTreeSet<_>>() {
                consumers
                    .entry(dependency.clone())
                    .or_default()
                    .push(id.clone());
            }
        }
        Self {
            name,
            children: layout::children(&graph),
            graph,
            snapshot,
            consumers,
        }
    }

    pub fn node(&self, id: &NodeId) -> Option<&NodeDescription> {
        self.graph.nodes.get(id)
    }

    pub fn record(&self, id: &NodeId) -> Option<&NodeRecord> {
        self.snapshot.as_ref()?.records.get(id)
    }

    pub fn consumers(&self, id: &NodeId) -> &[NodeId] {
        self.consumers.get(id).map_or(&[], Vec::as_slice)
    }

    pub fn dependencies(&self, id: &NodeId) -> &[NodeId] {
        self.node(id).map_or(&[], |node| &node.dependencies)
    }

    /// Everything that can influence these nodes, excluding themselves.
    pub fn upstream(&self, from: &BTreeSet<NodeId>) -> BTreeSet<NodeId> {
        reach(from, |id| self.dependencies(id))
    }

    /// Everything these nodes can influence, excluding themselves.
    pub fn downstream(&self, from: &BTreeSet<NodeId>) -> BTreeSet<NodeId> {
        reach(from, |id| self.consumers(id))
    }

    /// Whether the run read this dependency. Unknown without a run.
    pub fn used(&self, dependency: &NodeId, consumer: &NodeId) -> Option<bool> {
        let record = self.record(consumer)?;
        (record.outcome != Outcome::Skipped)
            .then(|| record.actual_dependencies.contains(dependency))
    }

    pub fn value(&self, id: &NodeId) -> Shown<'_> {
        let Some(node) = self.node(id) else {
            return Shown::Missing("not in this model");
        };
        if let Some(value) = &node.constant_value {
            return Shown::Value(value);
        }
        let Some(snapshot) = &self.snapshot else {
            return match node.param.as_ref().and_then(|param| param.default.as_ref()) {
                Some(default) => Shown::Default(default),
                None if node.param.is_some() => Shown::Missing("no default"),
                None => Shown::Missing("not calculated"),
            };
        };
        let Some(record) = snapshot.records.get(id) else {
            return Shown::Missing("not recorded");
        };
        // Published structures keep their keys and labels. Encoded ones may not.
        let plain = record.value.as_ref().is_some_and(is_scalar);
        if let (false, true, Some(value)) = (
            plain,
            node.published_shape.is_some(),
            record.published.as_deref(),
        ) {
            return Shown::Published(value);
        }
        match (&record.value, record.outcome) {
            (Some(value), _) => Shown::Value(value),
            (_, Outcome::MissingParam) => Shown::Missing("not set"),
            (_, Outcome::Failed) => Shown::Missing("failed"),
            (_, Outcome::Blocked) => Shown::Missing("blocked"),
            (_, Outcome::Skipped) => Shown::Missing("not needed"),
            _ if record.publication_error.is_some() => Shown::Missing("could not be published"),
            _ => Shown::Missing("value not saved"),
        }
    }

    /// A one-line rendering of a node's value.
    pub fn text(&self, id: &NodeId) -> String {
        match self.value(id) {
            Shown::Value(value) => brief(value),
            Shown::Published(value) => published_text(value),
            Shown::Default(value) => format!("{} (default)", brief(value)),
            Shown::Missing(reason) => reason.to_owned(),
        }
    }
}

fn reach<'a>(
    from: &'a BTreeSet<NodeId>,
    next: impl Fn(&NodeId) -> &'a [NodeId],
) -> BTreeSet<NodeId> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<_> = from.iter().collect();
    while let Some(id) = stack.pop() {
        for id in next(id) {
            if !from.contains(id) && seen.insert(id.clone()) {
                stack.push(id);
            }
        }
    }
    seen
}

pub fn label(node: &NodeDescription) -> &str {
    let label = node
        .param
        .as_ref()
        .map_or(&node.label, |param| &param.label);
    if label.is_empty() { &node.name } else { label }
}

/// A difference between two runs, as far as their evidence shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    Changed,
    Added,
    Removed,
    Failed,
    Incompatible,
    /// An input failed or was missing in one of the runs.
    Blocked,
    /// A parameter that one of the runs did not have.
    NotSet,
    /// Only one of the runs needed or had this value.
    OneSided,
    /// Recalculated from other inputs, but a value is missing to compare.
    Unknown,
}

impl Change {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Failed => "failed",
            Self::Incompatible => "changed type",
            Self::Blocked => "blocked",
            Self::NotSet => "not set in one run",
            Self::OneSided => "only in one run",
            Self::Unknown => "may have changed",
        }
    }
}

pub struct Difference {
    pub baseline: Run,
    pub report: Report,
    pub changes: BTreeMap<NodeId, Change>,
    /// The runs come from separately created models and match by stable key.
    pub by_key: bool,
}

/// One run, or a candidate run measured against a baseline.
pub struct Document {
    pub run: Run,
    pub difference: Option<Difference>,
}

impl Document {
    pub fn single(run: Run) -> Self {
        Self {
            run,
            difference: None,
        }
    }

    /// Compare two runs, or show the second alone and say why it was not possible.
    pub fn compare(baseline: Run, run: Run) -> (Self, Option<String>) {
        let (Some(before), Some(after)) = (&baseline.snapshot, &run.snapshot) else {
            let message = "Comparing needs two saved runs. A graph description has no results.";
            return (Self::single(run), Some(message.into()));
        };
        let by_key = before.lineage.is_none() || before.lineage != after.lineage;
        let options = Comparison {
            alignment: if by_key {
                Alignment::StableKeys
            } else {
                Alignment::Lineage
            },
            ..Comparison::default()
        };
        let report = match before.compare_with(after, options) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("These runs cannot be compared. {error}");
                return (Self::single(run), Some(message));
            }
        };
        let changes = report
            .nodes
            .iter()
            .filter_map(|(id, row)| Some((id.clone(), change(id, row, &baseline, &run)?)))
            .collect();
        let difference = Some(Difference {
            baseline,
            report,
            changes,
            by_key,
        });
        (Self { run, difference }, None)
    }

    /// The run on display. A single run has no baseline to show instead.
    pub fn shown(&self, baseline: bool) -> &Run {
        match &self.difference {
            Some(difference) if baseline => &difference.baseline,
            _ => &self.run,
        }
    }

    pub fn change(&self, id: &NodeId) -> Option<Change> {
        self.difference.as_ref()?.changes.get(id).copied()
    }

    /// Changed parameters and constants that a node depends on in either run.
    pub fn sources(&self, id: &NodeId) -> BTreeSet<NodeId> {
        let Some(difference) = &self.difference else {
            return BTreeSet::new();
        };
        let from = BTreeSet::from([id.clone()]);
        let mut upstream = self.run.upstream(&from);
        upstream.extend(difference.baseline.upstream(&from));
        upstream.retain(|id| difference.report.source_changes.contains(id));
        upstream
    }

    /// Reasons recorded for a difference, other than changed inputs.
    pub fn reasons(&self, id: &NodeId) -> Vec<&'static str> {
        let Some(row) = self
            .difference
            .as_ref()
            .and_then(|difference| difference.report.nodes.get(id))
        else {
            return Vec::new();
        };
        let both = !matches!(row.status, Status::Added | Status::Removed);
        [
            (row.schema_changed, "Its type changed."),
            (
                both && row.structure_changed,
                "It is connected differently.",
            ),
            (row.implementation_changed, "Its calculation changed."),
            (
                row.invalidation_changed,
                "It was explicitly refreshed between the runs.",
            ),
            (
                row.unexplained_divergence,
                "Its recorded inputs are identical, so nothing in the runs explains this. \
                 It may read data that is not declared as an input.",
            ),
        ]
        .into_iter()
        .filter_map(|(applies, reason)| applies.then_some(reason))
        .collect()
    }
}

fn change(id: &NodeId, row: &NodeDifference, before: &Run, after: &Run) -> Option<Change> {
    match row.status {
        Status::Equal | Status::WithinTolerance => None,
        Status::Changed => Some(Change::Changed),
        Status::Added => Some(Change::Added),
        Status::Removed => Some(Change::Removed),
        Status::Failed => Some(Change::Failed),
        Status::Incompatible => Some(Change::Incompatible),
        Status::Unavailable | Status::NotRecorded => {
            let (a, b) = (before.record(id), after.record(id));
            let has_value = |record: Option<&NodeRecord>| {
                record.is_some_and(|record| {
                    matches!(
                        record.outcome,
                        Outcome::Param | Outcome::Constant | Outcome::Evaluated | Outcome::Reused
                    )
                })
            };
            let either = |outcome| {
                [a, b]
                    .into_iter()
                    .flatten()
                    .any(|record| record.outcome == outcome)
            };
            match (has_value(a), has_value(b)) {
                _ if row.outcome_changed && either(Outcome::Blocked) => Some(Change::Blocked),
                _ if row.outcome_changed && either(Outcome::MissingParam) => Some(Change::NotSet),
                (false, false) if row.outcome_changed => Some(Change::OneSided),
                (false, false) => None,
                (true, true) if published_differs(id, before, after) => Some(Change::Changed),
                (true, true) => {
                    let version = |record: Option<&NodeRecord>| {
                        Some(record?.provenance.as_ref()?.value_revision)
                    };
                    (version(a) != version(b)).then_some(Change::Unknown)
                }
                _ => Some(Change::OneSided),
            }
        }
    }
}

/// Whether both runs describe the same published structure.
pub fn same_shape(before: &Run, after: &Run, id: &NodeId) -> bool {
    let shape = |run: &Run| run.node(id).map(|node| node.published_shape.clone());
    match (shape(before), shape(after)) {
        (Some(before), Some(after)) => before == after,
        _ => true,
    }
}

/// Published values show a difference even if the full values are not saved.
/// Equal ones prove nothing about the parts that are not published.
fn published_differs(id: &NodeId, before: &Run, after: &Run) -> bool {
    let value = |run: &Run| run.record(id)?.published.clone();
    same_shape(before, after, id)
        && value(before)
            .zip(value(after))
            .is_some_and(|(before, after)| !same(&before, &after))
}

/// Equality that ignores the order of keyed entries and accepts NaN.
pub fn same(before: &PublishedValue, after: &PublishedValue) -> bool {
    use PublishedValue::{Collection, Float, Record, Series, Variant};
    match (before, after) {
        (Float(a), Float(b)) => a == b || a.is_nan() && b.is_nan(),
        (Record(a), Record(b)) | (Collection(a), Collection(b)) => {
            let b: BTreeMap<_, _> = b.iter().map(|(key, value)| (key, value)).collect();
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        (Series(a), Series(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Variant(a, x), Variant(b, y)) => a == b && same(x, y),
        (a, b) => a == b,
    }
}

/// A one-line rendering of a published value.
pub fn published_text(value: &PublishedValue) -> String {
    let count = |count: usize, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    match value {
        PublishedValue::Float(value) => float(*value),
        PublishedValue::Signed(value) => grouped(&value.to_string()),
        PublishedValue::Unsigned(value) => grouped(&value.to_string()),
        PublishedValue::Record(fields) => count(fields.len(), "field", "fields"),
        PublishedValue::Series(items) => count(items.len(), "value", "values"),
        PublishedValue::Collection(entries) => count(entries.len(), "entry", "entries"),
        other => other.to_string(),
    }
}

/// A one-line rendering of an encoded value.
pub fn brief(value: &Json) -> String {
    match value {
        Json::Null => "none".into(),
        Json::Bool(value) => value.to_string(),
        Json::Number(value) => number(value),
        Json::String(value) => value.clone(),
        Json::Array(items) if items.len() <= 3 && items.iter().all(is_scalar) => {
            let items: Vec<_> = items.iter().map(brief).collect();
            format!("[{}]", items.join(", "))
        }
        Json::Array(items) => format!("list of {}", items.len()),
        Json::Object(fields) if fields.len() <= 2 && fields.values().all(is_scalar) => {
            let fields: Vec<_> = fields
                .iter()
                .map(|(key, value)| format!("{key} {}", brief(value)))
                .collect();
            fields.join(", ")
        }
        Json::Object(fields) => format!("record of {}", fields.len()),
    }
}

fn is_scalar(value: &Json) -> bool {
    !matches!(value, Json::Array(_) | Json::Object(_))
}

fn number(value: &serde_json::Number) -> String {
    let text = value.to_string();
    if !text.contains(['.', 'e', 'E']) {
        return grouped(&text);
    }
    value.as_f64().map_or(text, float)
}

pub fn float(value: f64) -> String {
    let size = value.abs();
    if size != 0.0 && !(1e-4..1e15).contains(&size) {
        return format!("{value:.4e}");
    }
    let decimals = if size >= 1000.0 {
        2
    } else if size >= 1.0 {
        4
    } else {
        6
    };
    let text = format!("{value:.decimals$}");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        grouped(whole)
    } else {
        format!("{}.{fraction}", grouped(whole))
    }
}

fn grouped(integer: &str) -> String {
    let (sign, digits) = match integer.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", integer),
    };
    let mut text = String::from(sign);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// The signed numeric change, with a percentage where one is meaningful.
pub fn delta(before: &Json, after: &Json) -> Option<String> {
    let (Json::Number(before), Json::Number(after)) = (before, after) else {
        return None;
    };
    change_between(before.as_f64()?, after.as_f64()?)
}

pub fn change_between(before: f64, after: f64) -> Option<String> {
    let change = after - before;
    if change == 0.0 {
        return None;
    }
    let sign = if change > 0.0 { "+" } else { "" };
    let mut text = format!("{sign}{}", float(change));
    if before != 0.0 {
        let percent = change / before.abs() * 100.0;
        if percent.abs() < 0.01 {
            text += " (under 0.01%)";
        } else {
            text += &format!(" ({percent:+.2}%)");
        }
    }
    Some(text)
}

/// The parts of a structured value that differ, and how many there are.
pub fn differences(before: &Json, after: &Json) -> (Vec<(String, String, String)>, usize) {
    let mut found = Vec::new();
    let mut total = 0;
    let mut stack = vec![(String::new(), Some(before), Some(after))];
    while let Some((path, a, b)) = stack.pop() {
        if a == b {
            continue;
        }
        let parts = match (a, b) {
            (Some(Json::Object(a)), Some(Json::Object(b))) => {
                let keys: BTreeSet<_> = a.keys().chain(b.keys()).collect();
                keys.into_iter()
                    .map(|key| (format!("{path}.{key}"), a.get(key), b.get(key)))
                    .collect()
            }
            (Some(Json::Array(a)), Some(Json::Array(b))) => (0..a.len().max(b.len()))
                .map(|index| (format!("{path}[{index}]"), a.get(index), b.get(index)))
                .collect(),
            _ => Vec::new(),
        };
        if parts.is_empty() {
            total += 1;
            if found.len() < LISTED_DIFFERENCES {
                let show = |value: Option<&Json>| value.map_or("absent".into(), brief);
                let path = path.trim_start_matches('.').to_owned();
                found.push((path, show(a), show(b)));
            }
        }
        stack.extend(parts.into_iter().rev());
    }
    (found, total)
}
