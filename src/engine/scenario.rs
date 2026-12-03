use crate::identity::occurrence;
use crate::{
    Error, Graph, Input, NodeId, Result, Value,
    graph::{GraphRevision, validate_input},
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredScenario {
    format: u32,
    graph: GraphRevision,
    revision: Uuid,
    inputs: BTreeMap<NodeId, StoredInput>,
}

#[derive(Clone)]
pub(crate) struct InputValue {
    pub value: Erased,
    pub revision: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationViolation {
    pub path: String,
    pub message: String,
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
                        InputValue {
                            value: value.clone(),
                            revision: occurrence(),
                        },
                    )
                })
            })
            .collect();
        Self::attached(graph, values, revision)
    }

    pub(crate) fn attached(
        graph: Graph,
        values: BTreeMap<NodeId, InputValue>,
        revision: Uuid,
    ) -> Self {
        Self {
            data: Data::Attached {
                graph,
                values: Arc::new(values),
            },
            revision,
            pending_validations: Arc::default(),
        }
    }

    pub fn revision(&self) -> Uuid {
        self.revision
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
                .ok_or_else(|| {
                    state(format!(
                        "missing required input {}",
                        graph.description().nodes[id].path
                    ))
                })?
                .value,
        )
    }

    pub fn set<T: Value>(&mut self, input: Input<T>, value: T) -> Result<()> {
        self.apply(input, Some(Arc::new(value)), occurrence())
            .map(|_| ())
    }

    pub fn reset<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        self.apply(input, None, occurrence()).map(|_| ())
    }

    pub(super) fn stage<T: Value>(&mut self, input: Input<T>, edit: InputEdit<T>) -> Result<()> {
        let Data::Attached { graph, values } = &mut self.data else {
            return Err(state("restore the scenario before editing it"));
        };
        let id = graph.node_id(input)?.clone();
        let value = match edit {
            InputEdit::Set(value) => Some(Arc::new(value) as Erased),
            InputEdit::Clear => None,
            InputEdit::Reset => Some(graph.compiled(&id).default.clone().ok_or_else(|| {
                state(format!(
                    "no default for {}",
                    graph.description().nodes[&id].path
                ))
            })?),
        };
        let values = Arc::make_mut(values);
        if let Some(value) = value {
            values.insert(
                id,
                InputValue {
                    value,
                    revision: occurrence(),
                },
            );
        } else {
            values.remove(&id);
        }
        Ok(())
    }

    pub(super) fn validate(&mut self, graph: &Graph) -> Result<()> {
        let mut violations = Vec::new();
        for (id, value) in self.values() {
            if let Err(error) = checked_value(graph, id, &value.value) {
                violations.push(ValidationViolation {
                    path: graph.description().nodes[id].path.clone(),
                    message: error.to_string(),
                });
            }
        }
        let mut pending = Vec::new();
        for validator in graph.validations() {
            let values: Option<Vec<_>> = validator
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
            if let Some(values) = values {
                if let Err(error) = (validator.operation)(&values) {
                    violations.push(ValidationViolation {
                        path: validator.path.clone(),
                        message: error.message,
                    });
                }
            } else {
                pending.push(validator.path.clone());
            }
        }
        if !violations.is_empty() {
            return Err(Error::Validation(violations));
        }
        self.pending_validations = pending.into();
        Ok(())
    }

    pub(super) fn finalize(&mut self, graph: &Graph) -> Result<()> {
        self.validate(graph)?;
        self.revision = occurrence();
        Ok(())
    }

    pub(super) fn pending_validations(&self) -> &[String] {
        &self.pending_validations
    }

    pub(super) fn apply<T: Value>(
        &mut self,
        input: Input<T>,
        value: Option<Erased>,
        revision: Uuid,
    ) -> Result<NodeId> {
        let Data::Attached { graph, values } = &mut self.data else {
            return Err(state("restore the scenario before editing it"));
        };
        let id = graph.node_id(input)?.clone();
        let value = value.or_else(|| graph.compiled(&id).default.clone());
        if let Some(value) = value {
            checked_value(graph, &id, &value)?;
            Arc::make_mut(values).insert(
                id.clone(),
                InputValue {
                    value,
                    revision: occurrence(),
                },
            );
        } else {
            Arc::make_mut(values).remove(&id);
        }
        self.revision = revision;
        Ok(id)
    }

    pub(super) fn values(&self) -> &BTreeMap<NodeId, InputValue> {
        self.live().expect("internal scenarios are attached").1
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
            inputs,
        })
    }
}

pub(super) enum InputEdit<T> {
    Set(T),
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
            checked_value(graph, id, &value)?;
            inputs.insert(
                id.clone(),
                InputValue {
                    value,
                    revision: occurrence(),
                },
            );
        }
    }
    Ok(InputState::attached(graph.clone(), inputs, saved.revision))
}

pub(crate) fn checked_value(graph: &Graph, id: &NodeId, value: &Erased) -> Result<()> {
    let descriptor = &graph.description().nodes[id];
    let compiled = graph.compiled(id);
    if value.as_ref().type_id() != compiled.type_id {
        return Err(state(format!(
            "incompatible value type for {}",
            descriptor.path
        )));
    }
    validate_input(&descriptor.path, compiled.validator.as_deref(), value)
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
        let saved = StoredScenario::deserialize(deserializer)?;
        if saved.format != FORMAT {
            return Err(serde::de::Error::custom("unsupported scenario format"));
        }
        Ok(Self {
            revision: saved.revision,
            data: Data::Detached(saved),
            pending_validations: Arc::default(),
        })
    }
}
