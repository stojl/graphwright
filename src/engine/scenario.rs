use super::{InvalidationGeneration, ModelLineageId, reconcile::RetainedNode};
use crate::identity::occurrence;
use crate::{
    Error, Graph, NodeId, Param, Result, Value,
    graph::GraphRevisionId,
    query,
    value::{Erased, ErasedCodec, downcast, dropped_field},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct ParamValue {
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
    /// Origin marker in older execution evidence.
    Import,
    Migration,
    OfflineMigration(ParamMigrationKind),
    Restore,
    Historical,
    Constant(GraphRevisionId),
}

/// How an offline upgrade obtained or carried forward a parameter record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParamMigrationKind {
    Retained,
    Defaulted,
    Added,
    Transformed,
    Moved,
    ApprovedCompatible,
    /// An older artifact has no per-parameter migration history.
    Unavailable,
}

/// Persistent migration evidence. The destination is the slot storing this history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamMigrationOrigin {
    pub source: NodeId,
    pub kind: ParamMigrationKind,
}

pub(super) type ParamMigrationHistory = BTreeMap<NodeId, Vec<ParamMigrationOrigin>>;

impl ParamValue {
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
/// Parameter values, their occurrence history, and explicit invalidations.
#[derive(Clone)]
pub(crate) struct ParamState {
    graph: Graph,
    values: Arc<BTreeMap<NodeId, ParamValue>>,
    revision: Uuid,
    lineage: ModelLineageId,
    initial_generation: InvalidationGeneration,
    invalidations: Arc<BTreeMap<NodeId, InvalidationGeneration>>,
}

impl ParamState {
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
                        ParamValue::new(value.clone(), id, revision, SourceKind::Default, []),
                    )
                })
            })
            .collect();
        Self::attached(graph, values, revision, ModelLineageId::new())
    }

    pub(crate) fn attached(
        graph: Graph,
        values: BTreeMap<NodeId, ParamValue>,
        revision: Uuid,
        lineage: ModelLineageId,
    ) -> Self {
        Self {
            graph,
            values: Arc::new(values),
            revision,
            lineage,
            initial_generation: InvalidationGeneration(occurrence()),
            invalidations: Arc::default(),
        }
    }

    pub fn revision(&self) -> Uuid {
        self.revision
    }

    pub fn lineage(&self) -> ModelLineageId {
        self.lineage
    }

    pub(super) fn set_revision(&mut self, revision: Uuid) {
        self.revision = revision;
    }

    pub(super) fn generation(&self, id: &NodeId) -> InvalidationGeneration {
        self.invalidations
            .get(id)
            .copied()
            .unwrap_or(self.initial_generation)
    }

    pub(super) fn invalidate(&mut self, id: &NodeId) -> Result<()> {
        let node = self
            .graph
            .description()
            .nodes
            .get(id)
            .ok_or_else(|| query(format!("unknown node {id}")))?;
        if node.param.is_some() || node.constant {
            return Err(Error::NotComputed {
                path: node.path.clone(),
            });
        }
        Arc::make_mut(&mut self.invalidations)
            .insert(id.clone(), InvalidationGeneration(occurrence()));
        Ok(())
    }

    pub(super) fn inherit_generations(
        &mut self,
        base: &Self,
        retained: &[RetainedNode<'_>],
        restored: &std::collections::BTreeSet<NodeId>,
    ) {
        self.initial_generation = base.initial_generation;
        let mut overrides: BTreeMap<_, _> = restored
            .iter()
            .filter(|id| self.graph.compiled(id).operation.is_some())
            .map(|id| (id.clone(), InvalidationGeneration(occurrence())))
            .collect();
        for node in retained {
            if node.after_is_source() {
                continue;
            }
            if !node.compatible {
                overrides.insert(node.id.clone(), InvalidationGeneration(occurrence()));
            } else if let Some(generation) = base.invalidations.get(node.id) {
                overrides.insert(node.id.clone(), *generation);
            }
        }
        self.invalidations = Arc::new(overrides);
    }

    pub fn param_revision<T: Value>(&self, param: Param<T>) -> Result<Option<Uuid>> {
        Ok(self
            .values
            .get(self.graph.node_id(param)?)
            .map(|value| value.revision))
    }

    pub fn get<T: Value>(&self, param: Param<T>) -> Result<&T> {
        let id = self.graph.node_id(param)?;
        downcast(
            &self
                .values
                .get(id)
                .ok_or_else(|| Error::MissingParam {
                    path: self.graph.description().nodes[id].path.clone(),
                })?
                .value,
        )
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
        param: Param<T>,
        edit: ParamEdit<T>,
        scenario: Uuid,
    ) -> Result<NodeId> {
        let id = self.graph.node_id(param)?.clone();
        let edit = match edit {
            ParamEdit::Set(value) => ParamEdit::Set(Arc::new(value) as Erased),
            ParamEdit::Clear => ParamEdit::Clear,
            ParamEdit::Reset => ParamEdit::Reset,
        };
        self.stage_erased(&id, edit, scenario)?;
        Ok(id)
    }

    /// The caller has checked that the ID is a parameter and the value has its type.
    fn stage_erased(&mut self, id: &NodeId, edit: ParamEdit<Erased>, scenario: Uuid) -> Result<()> {
        let value = match edit {
            ParamEdit::Set(value) => Some((value, SourceKind::Set)),
            ParamEdit::Clear => None,
            ParamEdit::Reset => Some((Self::default_value(&self.graph, id)?, SourceKind::Reset)),
        };
        let values = Arc::make_mut(&mut self.values);
        if let Some((value, kind)) = value {
            values.insert(id.clone(), ParamValue::new(value, id, scenario, kind, []));
        } else {
            values.remove(id);
        }
        Ok(())
    }

    /// Stage an edit of a parameter whose type is known only to its graph.
    pub(super) fn stage_json(
        &mut self,
        id: &NodeId,
        edit: ParamEdit<&Json>,
        scenario: Uuid,
    ) -> Result<()> {
        let (path, codec) = self.param_codec(id)?;
        let edit = match edit {
            ParamEdit::Set(json) => {
                let invalid = |error: Error| query(format!("{path}: {error}"));
                let value = codec.decode(json).map_err(invalid)?;
                let decoded = codec.encode(&value).map_err(invalid)?;
                if let Some(field) = dropped_field(json, &decoded) {
                    return Err(query(format!("{path}: unknown field {field}")));
                }
                ParamEdit::Set(value)
            }
            ParamEdit::Clear => ParamEdit::Clear,
            ParamEdit::Reset => ParamEdit::Reset,
        };
        self.stage_erased(id, edit, scenario)
    }

    pub(super) fn get_json(&self, id: &NodeId) -> Result<Option<Json>> {
        let (_, codec) = self.param_codec(id)?;
        let value = self.values.get(id);
        value.map(|value| codec.encode(&value.value)).transpose()
    }

    fn param_codec(&self, id: &NodeId) -> Result<(String, ErasedCodec)> {
        let node = self
            .graph
            .description()
            .nodes
            .get(id)
            .ok_or_else(|| query(format!("unknown node {id}")))?;
        let path = node.path.clone();
        if node.param.is_none() {
            return Err(Error::ReadOnlyHandle { path });
        }
        let codec = self.graph.compiled(id).codec.clone();
        Ok((path, codec.expect("a parameter has a persistent type")))
    }

    pub(super) fn values(&self) -> &BTreeMap<NodeId, ParamValue> {
        &self.values
    }

    pub(super) fn link_replacement(&mut self, id: &NodeId, prior: &ParamValue) {
        if let Some(value) = Arc::make_mut(&mut self.values).get_mut(id) {
            value.history = prior
                .history
                .iter()
                .cloned()
                .chain(value.history.iter().cloned())
                .collect();
        }
    }
}

pub(super) enum ParamEdit<T> {
    Set(T),
    Clear,
    Reset,
}
