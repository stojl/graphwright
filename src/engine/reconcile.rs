use super::{
    Change, Commit, InputChange, InputState, input_changes,
    scenario::{InputValue, checked_value},
};
use crate::identity::occurrence;
use crate::{Graph, Input, ModuleId, NodeId, Result, Value, state};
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
    fn between<D: PartialEq>(previous: &BTreeMap<T, D>, next: &BTreeMap<T, D>) -> Self {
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
    pub inputs: Vec<InputChange>,
    pub remapped_inputs: BTreeMap<NodeId, NodeId>,
    pub dropped_inputs: BTreeSet<NodeId>,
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
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Retired {
    nodes: BTreeSet<NodeId>,
    modules: BTreeSet<ModuleId>,
}

impl Retired {
    pub(super) fn validate(&self, graph: &Graph) -> Result<()> {
        let desc = graph.description();
        if self.nodes.iter().any(|id| desc.nodes.contains_key(id))
            || self.modules.iter().any(|id| desc.modules.contains_key(id))
        {
            return Err(state("saved retired identities overlap active topology"));
        }
        Ok(())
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
    previous: &'a InputState,
    candidate: &'a Graph,
    values: BTreeMap<NodeId, Option<InputValue>>,
    remapped_inputs: BTreeMap<NodeId, NodeId>,
    dropped_inputs: BTreeSet<NodeId>,
    restore_nodes: BTreeSet<NodeId>,
    restore_modules: BTreeSet<ModuleId>,
}

impl<'a> Migration<'a> {
    pub fn previous(&self) -> &InputState {
        self.previous
    }
    pub fn previous_graph(&self) -> &Graph {
        self.previous_graph
    }
    pub fn candidate(&self) -> &Graph {
        self.candidate
    }

    pub fn set<T: Value>(&mut self, input: Input<T>, value: T) -> Result<()> {
        let id = self.candidate.node_id(input)?.clone();
        let value = Arc::new(value);
        let value = InputValue {
            value,
            revision: occurrence(),
        };
        checked_value(self.candidate, &id, &value.value)?;
        self.values.insert(id, Some(value));
        Ok(())
    }

    pub fn reset<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        let id = self.candidate.node_id(input)?.clone();
        let value = self
            .candidate
            .compiled(&id)
            .default
            .as_ref()
            .map(|value| InputValue {
                value: value.clone(),
                revision: occurrence(),
            });
        self.values.insert(id, value);
        Ok(())
    }

    /// Transfer an input from an old identity to a new one, preserving its value revision.
    pub fn move_input<T: Value>(&mut self, previous: Input<T>, next: Input<T>) -> Result<()> {
        let from = self.previous_graph.node_id(previous)?;
        let to = self.candidate.node_id(next)?;
        if self.candidate.description().nodes.contains_key(from) {
            return Err(state(
                "input move requires the source identity to be removed",
            ));
        }
        let old = &self.previous_graph.description().nodes[from];
        let new = &self.candidate.description().nodes[to];
        if old.schema != new.schema
            || old.input.as_ref().and_then(|input| input.unit.as_ref())
                != new.input.as_ref().and_then(|input| input.unit.as_ref())
        {
            return Err(state(format!(
                "incompatible input schemas for {}",
                new.path
            )));
        }
        if self.remapped_inputs.contains_key(from)
            || self.remapped_inputs.values().any(|target| target == to)
        {
            return Err(state("input move must map one source to one destination"));
        }
        let value = self.previous.values().get(from).cloned();
        if let Some(value) = &value {
            checked_value(self.candidate, to, &value.value)?;
        }
        self.values.insert(to.clone(), value);
        self.remapped_inputs.insert(from.clone(), to.clone());
        Ok(())
    }

    /// Explicitly discard input state when that identity becomes a computation.
    pub fn drop_input<T: Value>(&mut self, input: Input<T>) -> Result<()> {
        let id = self.previous_graph.node_id(input)?;
        if !self
            .candidate
            .description()
            .nodes
            .get(id)
            .is_some_and(|node| node.input.is_none())
        {
            return Err(state(
                "dropping a retained input requires a computation at its identity",
            ));
        }
        self.dropped_inputs.insert(id.clone());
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
    /// Use explicit input migrations to restore historical values.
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
                    crate::graph::Entry::Input(id)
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
    pub scenario: InputState,
    pub invalidated: BTreeSet<NodeId>,
    pub change: StructureChange,
    pub retired: Retired,
}

pub(super) fn prepare(
    previous: &Graph,
    scenario: &InputState,
    next: &Graph,
    mut retired: Retired,
    migrate: impl FnOnce(&mut Migration<'_>) -> Result<()>,
    initialize: impl FnOnce(&mut InputState) -> Result<()>,
) -> Result<Plan> {
    let old = previous.description();
    let new = next.description();
    let mut nodes = IdChanges::between(&old.nodes, &new.nodes);
    let modules = IdChanges::between(&old.modules, &new.modules);
    if let Some(id) = modules.retained.iter().find(|id| {
        let previous = &old.modules[*id];
        let candidate = &new.modules[*id];
        previous.definition != candidate.definition
            || previous.members.is_some() != candidate.members.is_some()
    }) {
        return Err(state(format!(
            "module {} changes definition at a retained identity; use a new key and migrate its inputs",
            new.modules[id].path
        )));
    }

    let revision = occurrence();
    let mut migration = Migration {
        previous_graph: previous,
        previous: scenario,
        candidate: next,
        values: BTreeMap::new(),
        remapped_inputs: BTreeMap::new(),
        dropped_inputs: BTreeSet::new(),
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
    for (id, descriptor) in &new.nodes {
        let prior = old.nodes.get(id);
        if descriptor.input.is_some() {
            let compatible = prior.is_some_and(|prior| {
                prior.input.is_some()
                    && prior.schema == descriptor.schema
                    && prior.input.as_ref().and_then(|input| input.unit.as_ref())
                        == descriptor
                            .input
                            .as_ref()
                            .and_then(|input| input.unit.as_ref())
                    && previous.compiled(id).type_id == next.compiled(id).type_id
                    && same_module_schema(old, new, &descriptor.module)
            });
            let value = if let Some(value) = migration.values.remove(id) {
                dirty.insert(id.clone());
                value
            } else if compatible {
                scenario.values().get(id).cloned()
            } else if prior.is_some() {
                return Err(state(format!(
                    "incompatible input {} requires explicit migration",
                    descriptor.path
                )));
            } else {
                next.compiled(id).default.as_ref().map(|value| InputValue {
                    value: value.clone(),
                    revision: occurrence(),
                })
            };
            if let Some(value) = value {
                values.insert(id.clone(), value);
            }
        } else if let Some(prior) = prior {
            if prior.input.is_some() && !migration.dropped_inputs.contains(id) {
                return Err(state(format!(
                    "input {} becomes a computation and requires an explicit migration",
                    prior.path
                )));
            }
            if prior.input.is_none() && prior.constant != descriptor.constant {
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

    let mut next_scenario = InputState::attached(next.clone(), values, revision);
    initialize(&mut next_scenario)?;
    next_scenario.validate(next)?;
    let values = next_scenario.values();
    let inputs: BTreeSet<_> = values
        .keys()
        .chain(scenario.values().keys())
        .filter(|id| {
            values.get(*id).map(|value| value.revision)
                != scenario.values().get(*id).map(|value| value.revision)
        })
        .cloned()
        .collect();
    dirty.extend(
        inputs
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
        if before.schema != after.schema
            || before_node.type_id != after_node.type_id
            || before.constant != after.constant
            || before.input.is_some() != after.input.is_some()
            || before.input.as_ref().and_then(|input| input.unit.as_ref())
                != after.input.as_ref().and_then(|input| input.unit.as_ref())
            || !same_module_schema(old, new, &after.module)
        {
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
            !rewired.contains(*id)
                && !schema_changed.contains(*id)
                && !implementation_changed.contains(*id)
                && !refreshed_constants.contains(*id)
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
        inputs: input_changes(scenario, &next_scenario, inputs.iter()),
        remapped_inputs: migration.remapped_inputs,
        dropped_inputs: migration.dropped_inputs,
        restored_nodes,
        restored_modules,
        rewired,
        schema_changed,
        implementation_changed,
        metadata_only,
        collection_membership_changed,
        refreshed_constants,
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
    old.input.is_none()
        && !old.constant
        && !new.constant
        && old_node.signature == new_node.signature
        && old.incoming == new.incoming
        && same_bindings(a, b, &old.incoming)
}

fn same_module_schema(
    a: &crate::graph::Description,
    b: &crate::graph::Description,
    module: &ModuleId,
) -> bool {
    let mut current = Some(module);
    while let Some(id) = current {
        let old = &a.modules[id];
        let new = &b.modules[id];
        if old.schema_version != new.schema_version {
            return false;
        }
        current = new.parent.as_ref();
    }
    true
}

fn same_bindings(
    a: &crate::graph::Description,
    b: &crate::graph::Description,
    ports: &[crate::graph::PortId],
) -> bool {
    let mut pending: Vec<_> = ports.iter().collect();
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if seen.insert(id) {
            let Some((a, b)) = a.ports.get(id).zip(b.ports.get(id)) else {
                return false;
            };
            if a.binding != b.binding || a.schema != b.schema || a.rust_type != b.rust_type {
                return false;
            }
            if let crate::graph::Binding::Port(next) = &a.binding {
                pending.push(next);
            }
        }
    }
    true
}
