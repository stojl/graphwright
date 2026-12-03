use super::ModelLineageId;
use crate::identity::occurrence;
use crate::{
    Error, Graph, Input, NodeId, Result, Value,
    graph::{
        CandidateSources, GraphRevision, GraphRevisionId, ValidationRuleId, ValidatorOperation,
    },
    query, state,
    value::{Erased, downcast},
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value as Json;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

const FORMAT: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredInput {
    schema: Option<String>,
    rust_type: String,
    state: Option<StoredValue>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredValue {
    revision: Uuid,
    value: Json,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<SourceOrigin>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredScenario {
    format: u32,
    graph: GraphRevision,
    revision: Uuid,
    #[serde(default)]
    lineage: Option<ModelLineageId>,
    #[serde(default)]
    definition: Option<String>,
    inputs: BTreeMap<NodeId, StoredInput>,
}

#[derive(Clone)]
pub(crate) struct InputValue {
    pub value: Erased,
    pub revision: Uuid,
    pub history: Arc<[SourceOrigin]>,
}

/// One recorded origin or transfer of a source occurrence. Older formats may
/// identify the saved scenario without the original occurrence ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceOrigin {
    pub node: NodeId,
    pub scenario: Option<Uuid>,
    pub value_revision: Option<Uuid>,
    pub kind: SourceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    Default,
    Set,
    Reset,
    Import,
    Migration,
    Restore,
    Historical,
    Constant(GraphRevisionId),
}

impl InputValue {
    pub(super) fn new(
        value: Erased,
        id: &NodeId,
        scenario: Uuid,
        kind: SourceKind,
        history: impl IntoIterator<Item = SourceOrigin>,
    ) -> Self {
        let revision = occurrence();
        let history = history
            .into_iter()
            .chain([SourceOrigin {
                node: id.clone(),
                scenario: Some(scenario),
                value_revision: Some(revision),
                kind,
            }])
            .collect();
        Self {
            value,
            revision,
            history,
        }
    }

    pub(super) fn transfer(&mut self, id: &NodeId, scenario: Uuid) {
        self.history = self
            .history
            .iter()
            .cloned()
            .chain([SourceOrigin {
                node: id.clone(),
                scenario: Some(scenario),
                value_revision: Some(self.revision),
                kind: SourceKind::Migration,
            }])
            .collect();
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationViolation {
    pub rule: ValidationRuleId,
    pub path: String,
    pub message: String,
    pub affected: Vec<NodeId>,
}

#[derive(Clone)]
enum Data {
    Attached {
        graph: Graph,
        values: Arc<BTreeMap<NodeId, InputValue>>,
    },
    Detached(StoredScenario),
}

/// Input values and historical state for a live session.
/// For independent, immutable branches use [super::Scenario].
#[derive(Clone)]
pub struct InputState {
    data: Data,
    revision: Uuid,
    lineage: ModelLineageId,
    pending_validations: Arc<[String]>,
}

impl std::fmt::Debug for InputState {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("InputState")
            .field("graph", self.graph_revision())
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl InputState {
    pub fn with_defaults(graph: &Graph) -> Result<Self> {
        let mut inputs = Self::new(graph.clone());
        inputs.validate(graph)?;
        Ok(inputs)
    }

    pub(crate) fn new(graph: Graph) -> Self {
        let revision = occurrence();
        let values = graph
            .description()
            .nodes
            .keys()
            .filter_map(|id| {
                graph.compiled(id).default.as_ref().map(|value| {
                    (
                        id.clone(),
                        InputValue::new(value.clone(), id, revision, SourceKind::Default, []),
                    )
                })
            })
            .collect();
        Self::attached(graph, values, revision, ModelLineageId::new())
    }

    pub(crate) fn attached(
        graph: Graph,
        values: BTreeMap<NodeId, InputValue>,
        revision: Uuid,
        lineage: ModelLineageId,
    ) -> Self {
        Self {
            data: Data::Attached {
                graph,
                values: Arc::new(values),
            },
            revision,
            lineage,
            pending_validations: Arc::default(),
        }
    }

    pub fn revision(&self) -> Uuid {
        self.revision
    }

    pub fn lineage(&self) -> ModelLineageId {
        self.lineage
    }

    pub(super) fn set_lineage(&mut self, lineage: ModelLineageId) {
        self.lineage = lineage;
    }

    pub(super) fn set_revision(&mut self, revision: Uuid) {
        self.revision = revision;
    }

    pub fn graph_revision(&self) -> &GraphRevision {
        match &self.data {
            Data::Attached { graph, .. } => graph.revision(),
            Data::Detached(saved) => &saved.graph,
        }
    }

    pub fn input_revision<T: Value>(&self, input: Input<T>) -> Result<Option<Uuid>> {
        let (graph, values) = self.live()?;
        Ok(values
            .get(graph.node_id(input)?)
            .map(|value| value.revision))
    }

    pub fn get<T: Value>(&self, input: Input<T>) -> Result<&T> {
        let (graph, values) = self.live()?;
        let id = graph.node_id(input)?;
        downcast(
            &values
                .get(id)
                .ok_or_else(|| Error::MissingInput {
                    path: graph.description().nodes[id].path.clone(),
                })?
                .value,
        )
    }

    pub fn set<T: Value>(&mut self, input: Input<T>, value: T) -> Result<()> {
        let revision = occurrence();
        self.stage(input, InputEdit::Set(value), revision)?;
        self.revision = revision;
        Ok(())
    }

    pub fn reset<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        let revision = occurrence();
        self.stage(input, InputEdit::Reset, revision)?;
        self.revision = revision;
        Ok(())
    }

    pub fn clear<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        let revision = occurrence();
        self.stage(input, InputEdit::Clear, revision)?;
        self.revision = revision;
        Ok(())
    }

    pub(super) fn default_value(graph: &Graph, id: &NodeId) -> Result<Erased> {
        graph
            .compiled(id)
            .default
            .clone()
            .ok_or_else(|| Error::MissingDefault {
                path: graph.description().nodes[id].path.clone(),
            })
    }

    pub(super) fn stage<T: Value>(
        &mut self,
        input: Input<T>,
        edit: InputEdit<T>,
        scenario: Uuid,
    ) -> Result<NodeId> {
        let Data::Attached { graph, values } = &mut self.data else {
            return Err(state("restore the scenario before editing it"));
        };
        let id = graph.node_id(input)?.clone();
        let value = match edit {
            InputEdit::Set(value) => Some((Arc::new(value) as Erased, SourceKind::Set)),
            InputEdit::Import(value) => Some((Arc::new(value) as Erased, SourceKind::Import)),
            InputEdit::Clear => None,
            InputEdit::Reset => Some((Self::default_value(graph, &id)?, SourceKind::Reset)),
        };
        let values = Arc::make_mut(values);
        if let Some((value, kind)) = value {
            values.insert(id.clone(), InputValue::new(value, &id, scenario, kind, []));
        } else {
            values.remove(&id);
        }
        Ok(id)
    }

    pub(super) fn validate(&mut self, graph: &Graph) -> Result<()> {
        let mut violations = Vec::new();
        let mut pending = Vec::new();
        for validator in graph.validations() {
            let values: Vec<_> = validator
                .dependencies
                .iter()
                .map(|id| {
                    graph
                        .compiled(id)
                        .constant
                        .as_ref()
                        .map(|(value, _)| value)
                        .or_else(|| self.values().get(id).map(|input| &input.value))
                })
                .collect();
            let check = match &validator.operation {
                ValidatorOperation::Present(operation) => {
                    if let Some(values) = values.into_iter().collect::<Option<Vec<_>>>() {
                        operation(&values)
                            .map(|_| ())
                            .map_err(|error| error.message)
                    } else {
                        pending.push(validator.path.clone());
                        continue;
                    }
                }
                ValidatorOperation::Optional(operation) => operation(&CandidateSources {
                    graph,
                    dependencies: &validator.dependencies,
                    values: &values,
                })
                .map_err(|error| error.to_string()),
            };
            if let Err(message) = check {
                violations.push(ValidationViolation {
                    rule: validator.id.clone(),
                    path: validator.path.clone(),
                    message,
                    affected: validator.dependencies.clone(),
                });
            }
        }
        if !violations.is_empty() {
            return Err(Error::Validation(violations));
        }
        self.pending_validations = pending.into();
        Ok(())
    }

    pub(super) fn pending_validations(&self) -> &[String] {
        &self.pending_validations
    }

    pub(super) fn values(&self) -> &BTreeMap<NodeId, InputValue> {
        self.live().expect("internal scenarios are attached").1
    }

    pub(super) fn link_replacement(&mut self, id: &NodeId, prior: &InputValue) {
        let Data::Attached { values, .. } = &mut self.data else {
            unreachable!("candidate scenarios are attached");
        };
        if let Some(value) = Arc::make_mut(values).get_mut(id) {
            value.history = prior
                .history
                .iter()
                .cloned()
                .chain(value.history.iter().cloned())
                .collect();
        }
    }

    fn live(&self) -> Result<(&Graph, &BTreeMap<NodeId, InputValue>)> {
        match &self.data {
            Data::Attached { graph, values } => Ok((graph, values)),
            Data::Detached(_) => Err(state("restore the scenario to query typed inputs")),
        }
    }

    pub fn restore(self, graph: &Graph) -> Result<Self> {
        let mut inputs = match &self.data {
            Data::Attached { graph: owner, .. } if owner.revision_id() == graph.revision_id() => {
                Ok(self)
            }
            Data::Attached { .. } => Err(state("scenario belongs to another graph")),
            Data::Detached(saved) => {
                if &saved.graph != graph.revision() {
                    return Err(state(
                        "saved scenario belongs to a different graph revision",
                    ));
                }
                decode(graph, saved)
            }
        }?;
        inputs.validate(graph)?;
        Ok(inputs)
    }

    /// Restore a portable scenario into an explicitly chosen compatible graph.
    /// Saved inputs are matched by persistent identity and registered schema.
    /// New inputs receive this graph's defaults. Unknown saved IDs are rejected.
    pub fn migrate_saved(self, graph: &Graph) -> Result<Self> {
        let saved = self.stored()?;
        if &saved.graph == graph.revision() {
            let mut restored = decode(graph, &saved)?;
            restored.validate(graph)?;
            return Ok(restored);
        }
        let decoded = decode(graph, &saved)?;
        let mut next = Self::new(graph.clone());
        if same_saved_definition(graph, &saved) {
            next.lineage = decoded.lineage;
        }
        if let Data::Attached { values, .. } = &mut next.data {
            let values = Arc::make_mut(values);
            values.retain(|id, _| !saved.inputs.contains_key(id));
            values.extend(decoded.values().clone());
        }
        next.validate(graph)?;
        Ok(next)
    }

    fn stored(&self) -> Result<StoredScenario> {
        let (graph, values) = match &self.data {
            Data::Detached(saved) => return Ok(saved.clone()),
            Data::Attached { graph, values } => (graph, values),
        };
        let inputs = graph
            .description()
            .nodes
            .iter()
            .filter(|(_, metadata)| metadata.input.is_some())
            .map(|(id, metadata)| {
                let state = match values.get(id) {
                    None => None,
                    Some(input) => {
                        let codec = graph.compiled(id).codec.as_ref().ok_or_else(|| {
                            query(format!(
                                "no persistence codec registered for {}",
                                metadata.path,
                            ))
                        })?;
                        Some(StoredValue {
                            revision: input.revision,
                            value: codec.encode(&input.value)?,
                            history: input.history.to_vec(),
                        })
                    }
                };
                Ok((
                    id.clone(),
                    StoredInput {
                        schema: metadata.schema.clone(),
                        rust_type: metadata.rust_type.clone(),
                        state,
                    },
                ))
            })
            .collect::<Result<_>>()?;
        Ok(StoredScenario {
            format: FORMAT,
            graph: graph.revision().clone(),
            revision: self.revision,
            lineage: Some(self.lineage),
            definition: Some(
                graph.description().modules[&graph.description().root]
                    .definition
                    .clone(),
            ),
            inputs,
        })
    }
}

pub(super) enum InputEdit<T> {
    Set(T),
    Import(T),
    Clear,
    Reset,
}

fn decode(graph: &Graph, saved: &StoredScenario) -> Result<InputState> {
    if saved.format != FORMAT {
        return Err(state(format!(
            "unsupported scenario format {}",
            saved.format
        )));
    }
    if &saved.graph == graph.revision()
        && !graph
            .description()
            .nodes
            .iter()
            .filter(|(_, metadata)| metadata.input.is_some())
            .map(|(id, _)| id)
            .eq(saved.inputs.keys())
    {
        return Err(state(
            "saved scenario inputs do not match its graph revision",
        ));
    }
    let mut inputs = BTreeMap::new();
    for (id, stored) in &saved.inputs {
        let metadata = graph
            .description()
            .nodes
            .get(id)
            .filter(|node| node.input.is_some())
            .ok_or_else(|| state(format!("unknown saved input {id}")))?;
        if stored.schema != metadata.schema
            || (stored.schema.is_none() && stored.rust_type != metadata.rust_type)
        {
            return Err(state(format!(
                "incompatible saved input schema for {}",
                metadata.path
            )));
        }
        if let Some(stored_value) = &stored.state {
            let codec = graph.compiled(id).codec.as_ref().ok_or_else(|| {
                state(format!("missing codec for saved input {}", metadata.path,))
            })?;
            let value = codec.decode(&stored_value.value)?;
            let history = if stored_value.history.is_empty() {
                vec![SourceOrigin {
                    node: id.clone(),
                    scenario: Some(saved.revision),
                    value_revision: Some(stored_value.revision),
                    kind: SourceKind::Historical,
                }]
            } else {
                stored_value.history.clone()
            };
            inputs.insert(
                id.clone(),
                InputValue::new(value, id, saved.revision, SourceKind::Restore, history),
            );
        }
    }
    Ok(InputState::attached(
        graph.clone(),
        inputs,
        saved.revision,
        saved.lineage.unwrap_or_else(ModelLineageId::new),
    ))
}

fn same_saved_definition(graph: &Graph, saved: &StoredScenario) -> bool {
    let desc = graph.description();
    saved.definition.as_ref() == Some(&desc.modules[&desc.root].definition)
}

impl Serialize for InputState {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.stored()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for InputState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let mut saved = StoredScenario::deserialize(deserializer)?;
        if saved.format != FORMAT {
            return Err(serde::de::Error::custom("unsupported scenario format"));
        }
        let lineage = *saved.lineage.get_or_insert_with(ModelLineageId::new);
        Ok(Self {
            revision: saved.revision,
            lineage,
            data: Data::Detached(saved),
            pending_validations: Arc::default(),
        })
    }
}
