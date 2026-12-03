use super::{
    Change, Commit, ParamChange, ParamState, param_changes,
    scenario::{ParamValue, SourceKind},
};
use crate::identity::occurrence;
use crate::{Graph, ModuleId, NodeId, Param, Result, Value, graph::same_bindings, state};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdChanges<T: Ord> {
    pub retained: BTreeSet<T>,
    pub added: BTreeSet<T>,
    pub removed: BTreeSet<T>,
    /// Retained entries whose descriptions changed.
    pub changed: BTreeSet<T>,
}

impl<T: Ord + Clone> IdChanges<T> {
    pub(super) fn between<D: PartialEq>(previous: &BTreeMap<T, D>, next: &BTreeMap<T, D>) -> Self {
        Self {
            retained: next
                .keys()
                .filter(|id| previous.contains_key(*id))
                .cloned()
                .collect(),
            added: next
                .keys()
                .filter(|id| !previous.contains_key(*id))
                .cloned()
                .collect(),
            removed: previous
                .keys()
                .filter(|id| !next.contains_key(*id))
                .cloned()
                .collect(),
            changed: next
                .iter()
                .filter(|(id, v)| previous.get(*id).is_some_and(|p| p != *v))
                .map(|(id, _)| id.clone())
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructureChange {
    pub nodes: IdChanges<NodeId>,
    pub modules: IdChanges<ModuleId>,
    pub params: Vec<ParamChange>,
    pub remapped_params: BTreeMap<NodeId, NodeId>,
    pub dropped_params: BTreeSet<NodeId>,
    pub restored_nodes: BTreeSet<NodeId>,
    pub restored_modules: BTreeSet<ModuleId>,
    #[serde(default)]
    pub rewired: BTreeSet<NodeId>,
    #[serde(default)]
    pub schema_changed: BTreeSet<NodeId>,
    #[serde(default)]
    pub implementation_changed: BTreeSet<NodeId>,
    #[serde(default)]
    pub metadata_only: BTreeSet<NodeId>,
    #[serde(default)]
    pub collection_membership_changed: BTreeSet<ModuleId>,
    #[serde(default)]
    pub refreshed_constants: BTreeSet<NodeId>,
    #[serde(default)]
    pub resource_context_changed: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Retired {
    nodes: BTreeSet<NodeId>,
    modules: BTreeSet<ModuleId>,
}

impl Retired {
    pub(super) fn check_inventory<'a>(
        &self,
        mut nodes: impl Iterator<Item = &'a NodeId>,
        mut modules: impl Iterator<Item = &'a ModuleId>,
    ) -> Result<()> {
        if nodes.any(|id| self.nodes.contains(id)) || modules.any(|id| self.modules.contains(id)) {
            return Err(state("saved retired identities overlap active topology"));
        }
        Ok(())
    }

    pub(super) fn restore_active(
        &mut self,
        graph: &Graph,
        nodes: &BTreeSet<NodeId>,
        modules: &BTreeSet<ModuleId>,
    ) -> Result<()> {
        let desc = graph.description();
        if nodes
            .iter()
            .any(|id| !self.nodes.contains(id) || !desc.nodes.contains_key(id))
            || modules
                .iter()
                .any(|id| !self.modules.contains(id) || !desc.modules.contains_key(id))
        {
            return Err(state(
                "restoration must name retired identities in the candidate topology",
            ));
        }
        self.nodes.retain(|id| {
            !nodes.contains(id) && !modules.iter().any(|module| desc.contains_node(module, id))
        });
        self.modules.retain(|id| {
            !modules
                .iter()
                .any(|module| desc.contains_module(module, id))
        });
        self.validate(graph)
    }

    pub(super) fn record_removals(
        &mut self,
        graph: &Graph,
        nodes: impl IntoIterator<Item = NodeId>,
        modules: impl IntoIterator<Item = ModuleId>,
    ) {
        let current = graph.description();
        self.nodes.extend(
            nodes
                .into_iter()
                .filter(|id| !current.nodes.contains_key(id)),
        );
        self.modules.extend(
            modules
                .into_iter()
                .filter(|id| !current.modules.contains_key(id)),
        );
    }

    pub(super) fn validate(&self, graph: &Graph) -> Result<()> {
        let desc = graph.description();
        self.check_inventory(desc.nodes.keys(), desc.modules.keys())
    }

    pub(super) fn from_history(commits: &[Arc<Commit>]) -> Self {
        let mut retired = Self::default();
        for commit in commits {
            if let Change::Structure(change) = &commit.change {
                retired
                    .nodes
                    .retain(|id| !change.restored_nodes.contains(id));
                retired.nodes.extend(change.nodes.removed.iter().cloned());
                retired
                    .modules
                    .retain(|id| !change.restored_modules.contains(id));
                retired
                    .modules
                    .extend(change.modules.removed.iter().cloned());
            }
        }
        retired
    }
}

/// Explicit decisions applied during a structural edit, before publication.
pub struct Migration<'a> {
    previous_graph: &'a Graph,
    previous: &'a ParamState,
    candidate: &'a Graph,
    revision: uuid::Uuid,
    values: BTreeMap<NodeId, Option<ParamValue>>,
    remapped_params: BTreeMap<NodeId, NodeId>,
    dropped_params: BTreeSet<NodeId>,
    restore_nodes: BTreeSet<NodeId>,
    restore_modules: BTreeSet<ModuleId>,
}

impl<'a> Migration<'a> {
    pub fn previous(&self) -> &ParamState {
        self.previous
    }
    pub fn previous_graph(&self) -> &Graph {
        self.previous_graph
    }
    pub fn candidate(&self) -> &Graph {
        self.candidate
    }

    pub fn set<T: Value>(&mut self, param: Param<T>, value: T) -> Result<()> {
        let id = self.candidate.node_id(param)?.clone();
        let history = self
            .previous
            .values()
            .get(&id)
            .into_iter()
            .flat_map(|param| param.history.iter().cloned());
        let value = ParamValue::new(
            Arc::new(value),
            &id,
            self.revision,
            SourceKind::Migration,
            history,
        );
        self.values.insert(id, Some(value));
        Ok(())
    }

    pub fn reset<T: Value>(&mut self, param: Param<T>) -> Result<()> {
        let id = self.candidate.node_id(param)?.clone();
        let value = ParamState::default_value(self.candidate, &id)?;
        let value = ParamValue::new(value, &id, self.revision, SourceKind::Reset, []);
        self.values.insert(id, Some(value));
        Ok(())
    }

    pub fn clear<T: Value>(&mut self, param: Param<T>) -> Result<()> {
        let id = self.candidate.node_id(param)?.clone();
        self.values.insert(id, None);
        Ok(())
    }

    /// Transfer an param from an old identity to a new one, preserving its value revision.
    pub fn move_param<T: Value>(&mut self, previous: Param<T>, next: Param<T>) -> Result<()> {
        let from = self.previous_graph.node_id(previous)?;
        let to = self.candidate.node_id(next)?;
        if self.candidate.description().nodes.contains_key(from) {
            return Err(state(
                "param move requires the source identity to be removed",
            ));
        }
        let old = &self.previous_graph.description().nodes[from];
        let new = &self.candidate.description().nodes[to];
        if old.schema != new.schema {
            return Err(state(format!(
                "incompatible param schemas for {}",
                new.path
            )));
        }
        if self.remapped_params.contains_key(from)
            || self.remapped_params.values().any(|target| target == to)
        {
            return Err(state("param move must map one source to one destination"));
        }
        let value = self.previous.values().get(from).cloned().map(|mut value| {
            value.transfer(to, self.revision);
            value
        });
        self.values.insert(to.clone(), value);
        self.remapped_params.insert(from.clone(), to.clone());
        Ok(())
    }

    /// Explicitly discard param state when that identity becomes a computation.
    pub fn drop_param<T: Value>(&mut self, param: Param<T>) -> Result<()> {
        let id = self.previous_graph.node_id(param)?;
        if !self
            .candidate
            .description()
            .nodes
            .get(id)
            .is_some_and(|node| node.param.is_none())
        {
            return Err(state(
                "dropping a retained param requires a computation at its identity",
            ));
        }
        self.dropped_params.insert(id.clone());
        Ok(())
    }

    /// Permit deliberate restoration of this retired identity.
    pub fn restore_node(&mut self, id: &NodeId) -> Result<()> {
        if !self.candidate.description().nodes.contains_key(id) {
            return Err(state(format!(
                "restored node is absent from the candidate: {id}"
            )));
        }
        self.restore_nodes.insert(id.clone());
        Ok(())
    }

    /// Permit deliberate restoration of retired identities in this candidate subtree.
    /// Use explicit param migrations to restore historical values.
    pub fn restore_module(&mut self, id: &ModuleId) -> Result<()> {
        let modules = &self.candidate.description().modules;
        if !modules.contains_key(id) {
            return Err(state(format!(
                "restored module is absent from the candidate: {id}"
            )));
        }
        let mut stack = vec![id];
        while let Some(module) = stack.pop() {
            self.restore_modules.insert(module.clone());
            for entry in modules[module].entries.values() {
                match entry {
                    crate::graph::Entry::Module(id) => stack.push(id),
                    crate::graph::Entry::Param(id)
                    | crate::graph::Entry::Constant(id)
                    | crate::graph::Entry::Computation(id) => {
                        self.restore_nodes.insert(id.clone());
                    }
                    crate::graph::Entry::Alias(_) => {}
                }
            }
        }
        Ok(())
    }
}

pub(super) struct Plan {
    pub scenario: ParamState,
    pub invalidated: BTreeSet<NodeId>,
    pub change: StructureChange,
    pub retired: Retired,
}

pub(super) fn prepare(
    previous: &Graph,
    scenario: &ParamState,
    next: &Graph,
    mut retired: Retired,
    migrate: impl FnOnce(&mut Migration<'_>) -> Result<()>,
    initialize: impl FnOnce(&mut ParamState) -> Result<()>,
) -> Result<Plan> {
    let old = previous.description();
    let new = next.description();
    let resource_context_changed = old.resource_context != new.resource_context;
    let mut nodes = IdChanges::between(&old.nodes, &new.nodes);
    let modules = IdChanges::between(&old.modules, &new.modules);
    if let Some(id) = modules.retained.iter().find(|id| {
        let previous = &old.modules[*id];
        let candidate = &new.modules[*id];
        previous.definition != candidate.definition
            || previous.members.is_some() != candidate.members.is_some()
    }) {
        return Err(state(format!(
            "module {} changes definition at a retained identity; use a new key and migrate its params",
            new.modules[id].path
        )));
    }

    let revision = occurrence();
    let mut migration = Migration {
        previous_graph: previous,
        previous: scenario,
        candidate: next,
        revision,
        values: BTreeMap::new(),
        remapped_params: BTreeMap::new(),
        dropped_params: BTreeSet::new(),
        restore_nodes: BTreeSet::new(),
        restore_modules: BTreeSet::new(),
    };
    migrate(&mut migration)?;

    let restored_nodes: BTreeSet<_> = retired.nodes.intersection(&nodes.added).cloned().collect();
    let restored_modules: BTreeSet<_> = retired
        .modules
        .intersection(&modules.added)
        .cloned()
        .collect();
    if let Some(id) = restored_modules
        .difference(&migration.restore_modules)
        .next()
    {
        return Err(state(format!(
            "retired module identity requires explicit restoration: {}",
            new.modules[id].path
        )));
    }
    if let Some(id) = restored_nodes.difference(&migration.restore_nodes).next() {
        return Err(state(format!(
            "retired node identity requires explicit restoration: {}",
            new.nodes[id].path
        )));
    }
    retired.nodes.retain(|id| !restored_nodes.contains(id));
    retired.nodes.extend(nodes.removed.iter().cloned());
    retired.modules.retain(|id| !restored_modules.contains(id));
    retired.modules.extend(modules.removed.iter().cloned());

    let mut values = BTreeMap::new();
    let mut dirty = nodes.added.clone();
    let mut unresolved = BTreeSet::new();
    for (id, descriptor) in &new.nodes {
        let prior = old.nodes.get(id);
        if descriptor.param.is_some() {
            let value = if let Some(value) = migration.values.remove(id) {
                dirty.insert(id.clone());
                value
            } else if next.compatible_node(previous, id) {
                scenario.values().get(id).cloned()
            } else if prior.is_some() {
                dirty.insert(id.clone());
                unresolved.insert(id.clone());
                None
            } else {
                next.compiled(id).default.as_ref().map(|value| {
                    ParamValue::new(value.clone(), id, revision, SourceKind::Default, [])
                })
            };
            if let Some(value) = value {
                values.insert(id.clone(), value);
            }
        } else if let Some(prior) = prior {
            if prior.param.is_some() && !migration.dropped_params.contains(id) {
                return Err(state(format!(
                    "param {} becomes a computation and requires an explicit migration",
                    prior.path
                )));
            }
            if prior.param.is_none() && prior.constant != descriptor.constant {
                return Err(state(format!(
                    "{} changes source kind at a retained identity; use a new key",
                    descriptor.path
                )));
            }
            if !same_computation(previous, next, id) {
                nodes.changed.insert(id.clone());
                dirty.insert(id.clone());
            }
        }
    }

    let mut next_scenario =
        ParamState::attached(next.clone(), values, revision, scenario.lineage());
    next_scenario.inherit_generations(scenario, previous, next, &restored_nodes);
    initialize(&mut next_scenario)?;
    if let Some(id) = unresolved
        .iter()
        .find(|id| !next_scenario.values().contains_key(*id))
    {
        return Err(state(format!(
            "incompatible param {} requires explicit migration or replacement",
            new.nodes[id].path
        )));
    }
    for id in unresolved {
        if let Some(prior) = scenario.values().get(&id) {
            next_scenario.link_replacement(&id, prior);
        }
    }
    next_scenario.validate(next)?;
    let values = next_scenario.values();
    let params: BTreeSet<_> = values
        .keys()
        .chain(scenario.values().keys())
        .filter(|id| {
            values.get(*id).map(|value| value.revision)
                != scenario.values().get(*id).map(|value| value.revision)
        })
        .cloned()
        .collect();
    dirty.extend(
        params
            .iter()
            .filter(|id| new.nodes.contains_key(*id))
            .cloned(),
    );
    let mut rewired = BTreeSet::new();
    let mut schema_changed = BTreeSet::new();
    let mut implementation_changed = BTreeSet::new();
    let mut refreshed_constants = BTreeSet::new();
    for id in &nodes.retained {
        let (before, after) = (&old.nodes[id], &new.nodes[id]);
        let (before_node, after_node) = (previous.compiled(id), next.compiled(id));
        if before.arguments != after.arguments
            || before.incoming != after.incoming
            || !same_bindings(old, new, &before.incoming)
        {
            rewired.insert(id.clone());
        }
        if !next.compatible_node(previous, id) {
            schema_changed.insert(id.clone());
        }
        if let Some((before, after)) = before_node
            .signature
            .as_ref()
            .zip(after_node.signature.as_ref())
            && !before.same_implementation(after)
        {
            implementation_changed.insert(id.clone());
        }
        if before.constant && after.constant {
            refreshed_constants.insert(id.clone());
        }
    }
    let metadata_only = nodes
        .changed
        .iter()
        .filter(|id| {
            let old = &old.nodes[*id];
            let new = &new.nodes[*id];
            let same_default = old
                .param
                .as_ref()
                .zip(new.param.as_ref())
                .is_none_or(|(a, b)| a.has_default == b.has_default && a.default == b.default);
            !rewired.contains(*id)
                && !schema_changed.contains(*id)
                && !implementation_changed.contains(*id)
                && !refreshed_constants.contains(*id)
                && !(resource_context_changed && new.callable.is_some())
                && same_default
                && old.source_encoding_error == new.source_encoding_error
        })
        .cloned()
        .collect();
    let collection_membership_changed = modules
        .retained
        .iter()
        .filter(|id| old.modules[*id].members != new.modules[*id].members)
        .cloned()
        .collect();
    let change = StructureChange {
        nodes,
        modules,
        params: param_changes(scenario, &next_scenario, params.iter()),
        remapped_params: migration.remapped_params,
        dropped_params: migration.dropped_params,
        restored_nodes,
        restored_modules,
        rewired,
        schema_changed,
        implementation_changed,
        metadata_only,
        collection_membership_changed,
        refreshed_constants,
        resource_context_changed,
    };
    let invalidated = next.affected(dirty);
    Ok(Plan {
        scenario: next_scenario,
        invalidated,
        change,
        retired,
    })
}

fn same_computation(previous: &Graph, candidate: &Graph, id: &NodeId) -> bool {
    let (a, b) = (previous.description(), candidate.description());
    let (old, new) = (&a.nodes[id], &b.nodes[id]);
    let (old_node, new_node) = (previous.compiled(id), candidate.compiled(id));
    old.param.is_none()
        && !old.constant
        && !new.constant
        && a.resource_context == b.resource_context
        && old_node.signature == new_node.signature
        && old.incoming == new.incoming
        && same_bindings(a, b, &old.incoming)
}
