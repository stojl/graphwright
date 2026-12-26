use super::scenario::{ParamState, ParamValue, SourceKind};
use crate::identity::occurrence;
use crate::{
    Graph, ModuleId, NodeId, Param, Result, Value,
    graph::{Binding, CompiledNode, ModuleDescription, NodeDescription, PortId},
    state,
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::Arc,
};
use uuid::Uuid;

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
        Self::from_aligned(&aligned(previous, next))
    }

    fn from_aligned<D: PartialEq>(entries: &[Aligned<'_, T, D>]) -> Self {
        let ids = |select: fn(&Aligned<'_, T, D>) -> bool| {
            let selected = entries.iter().filter(|entry| select(entry));
            selected.map(|entry| entry.id.clone()).collect()
        };
        Self {
            retained: ids(|entry| entry.old.is_some() && entry.new.is_some()),
            added: ids(|entry| entry.old.is_none()),
            removed: ids(|entry| entry.new.is_none()),
            changed: ids(|entry| {
                entry.old.is_some() && entry.new.is_some() && entry.old != entry.new
            }),
        }
    }
}

/// One identity with its entries on both sides of an edit.
struct Aligned<'a, K, D> {
    id: &'a K,
    old: Option<&'a D>,
    new: Option<&'a D>,
}

/// Pair up two maps by key, in key order.
fn aligned<'a, K: Ord, D>(
    old: &'a BTreeMap<K, D>,
    new: &'a BTreeMap<K, D>,
) -> Vec<Aligned<'a, K, D>> {
    let (mut old, mut new) = (old.iter().peekable(), new.iter().peekable());
    let mut entries = Vec::with_capacity(old.len().max(new.len()));
    loop {
        let order = match (old.peek(), new.peek()) {
            (Some((a, _)), Some((b, _))) => a.cmp(b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => return entries,
        };
        let before = old.next_if(|_| order.is_le());
        let after = new.next_if(|_| order.is_ge());
        let (id, _) = before.or(after).expect("one side has an entry");
        entries.push(Aligned {
            id,
            old: before.map(|(_, entry)| entry),
            new: after.map(|(_, entry)| entry),
        });
    }
}

/// A node present in both graphs, with every fact the edit derives from the pair.
pub(super) struct RetainedNode<'a> {
    pub(super) id: &'a NodeId,
    old: &'a NodeDescription,
    new: &'a NodeDescription,
    before: &'a CompiledNode,
    after: &'a CompiledNode,
    /// Values and invalidations carry over.
    pub(super) compatible: bool,
    /// Its incoming ports resolve through identical bindings.
    same_bindings: bool,
}

/// Pair the retained nodes of two graphs. This gives the same answers as
/// [Graph::compatible_node] and [crate::graph::same_bindings] for each node,
/// but inspects every module and port only once.
fn retained_nodes<'a>(
    previous: &'a Graph,
    next: &'a Graph,
    nodes: &[Aligned<'a, NodeId, NodeDescription>],
    modules: &[Aligned<'a, ModuleId, ModuleDescription>],
) -> Vec<RetainedNode<'a>> {
    let (old, new) = (previous.description(), next.description());
    let mut same_contract = HashSet::new();
    // A module's identity extends its parent's, so parents come first.
    for module in modules {
        if let (Some(before), Some(after)) = (module.old, module.new)
            && after.matches_contract(
                &before.definition,
                before.schema_version,
                before.parent.as_ref(),
                before.members.is_some(),
            )
            && after
                .parent
                .as_ref()
                .is_none_or(|parent| same_contract.contains(parent))
        {
            same_contract.insert(module.id);
        }
    }
    let rebound: HashSet<_> = aligned(&old.ports, &new.ports)
        .iter()
        .filter(|port| {
            port.old
                .is_some_and(|before| port.new.is_none_or(|after| !before.same_binding(after)))
        })
        .map(|port| port.id)
        .collect();
    let same_bindings = |ports: &[PortId]| {
        rebound.is_empty()
            || ports.iter().all(|mut port| {
                loop {
                    if rebound.contains(port) {
                        return false;
                    }
                    match &old.ports[port].binding {
                        Binding::Port(next) => port = next,
                        Binding::Node(_) => return true,
                    }
                }
            })
    };
    nodes
        .iter()
        .filter_map(|node| {
            let (id, old, new) = (node.id, node.old?, node.new?);
            let (before, after) = (previous.compiled(id), next.compiled(id));
            Some(RetainedNode {
                id,
                old,
                new,
                before,
                after,
                compatible: new.matches_value(old)
                    && same_contract.contains(&new.module)
                    && before.type_id == after.type_id,
                same_bindings: same_bindings(&old.incoming),
            })
        })
        .collect()
}

/// A param whose value occurrence differs between two scenarios.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamChange {
    pub id: NodeId,
    pub previous: Option<Uuid>,
    pub current: Option<Uuid>,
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
    /// Read a param of the previous scenario.
    pub fn previous<T: Value>(&self, param: Param<T>) -> Result<&T> {
        self.previous.get(param)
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
    pub change: StructureChange,
    pub retired: Retired,
}

pub(super) fn prepare(
    previous: &Graph,
    scenario: &ParamState,
    next: &Graph,
    mut retired: Retired,
    migrate: impl FnOnce(&mut Migration<'_>) -> Result<()>,
    initialize: impl FnOnce(&mut ParamState) -> Result<BTreeSet<NodeId>>,
) -> Result<Plan> {
    let old = previous.description();
    let new = next.description();
    let resource_context_changed = old.resource_context != new.resource_context;
    let aligned_nodes = aligned(&old.nodes, &new.nodes);
    let aligned_modules = aligned(&old.modules, &new.modules);
    let retained = retained_nodes(previous, next, &aligned_nodes, &aligned_modules);
    let mut nodes = IdChanges::from_aligned(&aligned_nodes);
    let modules = IdChanges::from_aligned(&aligned_modules);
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

    let mut values = Vec::new();
    let mut unresolved = BTreeSet::new();
    let mut pairs = retained.iter();
    for node in &aligned_nodes {
        let (id, prior) = (node.id, node.old);
        let Some(descriptor) = node.new else {
            continue;
        };
        let pair = prior.map(|_| pairs.next().expect("retained node is paired"));
        if descriptor.param.is_some() {
            let value = if let Some(value) = migration.values.remove(id) {
                value
            } else if pair.is_some_and(|pair| pair.compatible) {
                scenario.values().get(id).cloned()
            } else if prior.is_some() {
                unresolved.insert(id.clone());
                None
            } else {
                next.compiled(id).default.as_ref().map(|value| {
                    ParamValue::new(value.clone(), id, revision, SourceKind::Default, [])
                })
            };
            if let Some(value) = value {
                values.push((id.clone(), value));
            }
        } else if let Some((prior, pair)) = prior.zip(pair) {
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
            if resource_context_changed || !pair.same_computation() {
                nodes.changed.insert(id.clone());
            }
        }
    }

    let mut next_scenario = ParamState::attached(
        next.clone(),
        values.into_iter().collect(),
        revision,
        scenario.lineage(),
    );
    next_scenario.inherit_generations(scenario, &retained, &restored_nodes);
    let initialized = initialize(&mut next_scenario)?;
    if let Some(id) = unresolved.difference(&initialized).next() {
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
    let values = next_scenario.values();
    let params = aligned(scenario.values(), values)
        .iter()
        .map(|param| ParamChange {
            id: param.id.clone(),
            previous: param.old.map(|value| value.revision),
            current: param.new.map(|value| value.revision),
        })
        .filter(|change| change.previous != change.current)
        .collect();
    let mut rewired = BTreeSet::new();
    let mut schema_changed = BTreeSet::new();
    let mut implementation_changed = BTreeSet::new();
    let mut refreshed_constants = BTreeSet::new();
    for node in &retained {
        if node.old.arguments != node.new.arguments
            || node.old.incoming != node.new.incoming
            || !node.same_bindings
        {
            rewired.insert(node.id.clone());
        }
        if !node.compatible {
            schema_changed.insert(node.id.clone());
        }
        if let Some((before, after)) = node
            .before
            .signature
            .as_ref()
            .zip(node.after.signature.as_ref())
            && !before.same_implementation(after)
        {
            implementation_changed.insert(node.id.clone());
        }
        if node.old.constant && node.new.constant {
            refreshed_constants.insert(node.id.clone());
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
        params,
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
    Ok(Plan {
        scenario: next_scenario,
        change,
        retired,
    })
}

impl RetainedNode<'_> {
    pub(super) fn after_is_source(&self) -> bool {
        self.new.param.is_some() || self.new.constant
    }

    /// Both sides compute the value in the same way, given the same resources.
    fn same_computation(&self) -> bool {
        self.old.param.is_none()
            && !self.old.constant
            && !self.new.constant
            && self.before.signature == self.after.signature
            && self.old.incoming == self.new.incoming
            && self.same_bindings
    }
}
