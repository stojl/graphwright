use crate::{
    Graph, Input, NodeId, Result, Value,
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

#[derive(Clone)]
enum Data {
    Attached {
        graph: Graph,
        values: Arc<BTreeMap<NodeId, InputValue>>,
    },
    Detached(StoredScenario),
}

/// Authoritative writable values for an immutable graph. A deserialized scenario
/// can be run on a matching graph or attached with [Graph::restore_scenario].
#[derive(Clone)]
pub struct Scenario {
    data: Data,
    revision: Uuid,
}

impl std::fmt::Debug for Scenario {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Scenario")
            .field("graph", self.graph_revision())
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl Scenario {
    pub(crate) fn new(graph: Graph) -> Self {
        let revision = Uuid::new_v4();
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
                            revision,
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
        }
    }

    pub fn revision(&self) -> Uuid {
        self.revision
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
        self.apply(input, Some(Arc::new(value)), Uuid::new_v4())
            .map(|_| ())
    }

    pub fn reset<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        self.apply(input, None, Uuid::new_v4()).map(|_| ())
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
            Arc::make_mut(values).insert(id.clone(), InputValue { value, revision });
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

    pub(super) fn attach(self, graph: &Graph) -> Result<Self> {
        match &self.data {
            Data::Attached { graph: owner, .. } if owner.owner() == graph.owner() => Ok(self),
            Data::Attached { .. } => Err(state("scenario belongs to another graph")),
            Data::Detached(saved) => {
                if &saved.graph != graph.revision() {
                    return Err(state(
                        "saved scenario belongs to a different graph revision",
                    ));
                }
                decode(graph, saved)
            }
        }
    }

    /// Restore a portable scenario into an explicitly chosen compatible graph.
    /// Saved inputs are matched by persistent identity and registered schema.
    /// New inputs receive this graph's defaults. Unknown saved IDs are rejected.
    pub fn migrate_saved(self, graph: &Graph) -> Result<Self> {
        let saved = self.stored()?;
        if &saved.graph == graph.revision() {
            return decode(graph, &saved);
        }
        let decoded = decode(graph, &saved)?;
        let mut next = Self::new(graph.clone());
        if let Data::Attached { values, .. } = &mut next.data {
            let values = Arc::make_mut(values);
            values.retain(|id, _| !saved.inputs.contains_key(id));
            values.extend(decoded.values().clone());
        }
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

fn decode(graph: &Graph, saved: &StoredScenario) -> Result<Scenario> {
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
                    revision: stored_value.revision,
                },
            );
        }
    }
    Ok(Scenario::attached(graph.clone(), inputs, saved.revision))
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

impl Serialize for Scenario {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.stored()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Scenario {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let saved = StoredScenario::deserialize(deserializer)?;
        if saved.format != FORMAT {
            return Err(serde::de::Error::custom("unsupported scenario format"));
        }
        Ok(Self {
            revision: saved.revision,
            data: Data::Detached(saved),
        })
    }
}
