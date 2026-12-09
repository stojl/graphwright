use super::{
    Description, Entry, ModuleDescription, ModuleId, NodeDescription, NodeId, PortDescription,
    PortId,
};
use crate::{Result, query};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Inspection<'a> {
    Module {
        id: &'a ModuleId,
        module: &'a ModuleDescription,
    },
    Node {
        id: &'a NodeId,
        node: &'a NodeDescription,
    },
    Port {
        id: &'a PortId,
        port: &'a PortDescription,
    },
}

impl Description {
    pub fn inspect(&self, path: &str) -> Option<Inspection<'_>> {
        if let Some(id) = self.find(path) {
            Some(Inspection::Node {
                id,
                node: &self.nodes[id],
            })
        } else if let Some(id) = self.find_module(path) {
            Some(Inspection::Module {
                id,
                module: &self.modules[id],
            })
        } else {
            self.ports
                .iter()
                .find(|(_, port)| port.path == path)
                .map(|(id, port)| Inspection::Port { id, port })
        }
    }

    pub fn contains_module(&self, parent: &ModuleId, child: &ModuleId) -> bool {
        self.ancestors(child).any(|id| id == parent)
    }

    fn ancestors<'a>(&'a self, module: &'a ModuleId) -> impl Iterator<Item = &'a ModuleId> {
        let mut current = Some(module);
        let mut visited = BTreeSet::new();
        std::iter::from_fn(move || {
            let id = current?;
            if !visited.insert(id) {
                return None;
            }
            current = self.modules.get(id)?.parent.as_ref();
            Some(id)
        })
    }

    pub fn contains_node(&self, module: &ModuleId, node: &NodeId) -> bool {
        self.nodes
            .get(node)
            .is_some_and(|node| self.contains_module(module, &node.module))
    }

    /// Immediate potential consumers in a saved or in-memory description.
    pub fn consumers(&self, node: &NodeId) -> Result<BTreeSet<NodeId>> {
        if !self.nodes.contains_key(node) {
            return Err(query(format!("unknown node {node}")));
        }
        Ok(self
            .nodes
            .iter()
            .filter(|(_, description)| description.dependencies.contains(node))
            .map(|(id, _)| id.clone())
            .collect())
    }

    /// Transitive downstream impact, excluding the starting node.
    pub fn impact(&self, node: &NodeId) -> Result<BTreeSet<NodeId>> {
        if !self.nodes.contains_key(node) {
            return Err(query(format!("unknown node {node}")));
        }
        let mut consumers: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (id, description) in &self.nodes {
            for dependency in &description.dependencies {
                consumers.entry(dependency).or_default().push(id);
            }
        }
        let mut impact = BTreeSet::new();
        let mut stack = vec![node];
        while let Some(id) = stack.pop() {
            if impact.insert(id) {
                stack.extend(consumers.get(id).into_iter().flatten().copied());
            }
        }
        impact.remove(node);
        Ok(impact.into_iter().cloned().collect())
    }

    /// Render graph hierarchy and dependencies using Graphviz DOT.
    pub fn dot(&self) -> String {
        self.dot_with_collapsed(&BTreeSet::new())
            .expect("empty collapse set")
    }

    /// Contract the selected modules for display. A cycle in this view can
    /// represent mutual module references in an otherwise acyclic node graph.
    pub fn dot_with_collapsed(&self, collapsed: &BTreeSet<ModuleId>) -> Result<String> {
        if let Some(id) = collapsed.iter().find(|id| !self.modules.contains_key(*id)) {
            return Err(query(format!("unknown module {id}")));
        }
        let quote = |text: &str| serde_json::to_string(text).unwrap();
        let mut dot = String::from("digraph graphwright {\n");
        enum Visit<'a> {
            Module(&'a ModuleId),
            Node(&'a NodeId),
            EndModule,
        }
        let mut visited = BTreeSet::new();
        let mut stack = vec![Visit::Module(&self.root)];
        while let Some(visit) = stack.pop() {
            match visit {
                Visit::Module(id) if visited.insert(id) => {
                    let Some(module) = self.modules.get(id) else {
                        continue;
                    };
                    let label = if module.label.is_empty() {
                        &module.name
                    } else {
                        &module.label
                    };
                    if collapsed.contains(id) {
                        writeln!(
                            dot,
                            "  {} [label={}, shape=box];",
                            quote(id.as_str()),
                            quote(label)
                        )
                        .unwrap();
                        continue;
                    }
                    writeln!(dot, "  subgraph {} {{", quote(&format!("cluster_{id}"))).unwrap();
                    writeln!(dot, "    label={};", quote(label)).unwrap();
                    stack.push(Visit::EndModule);
                    stack.extend(
                        module
                            .entries
                            .values()
                            .rev()
                            .filter_map(|entry| match entry {
                                Entry::Module(id) => Some(Visit::Module(id)),
                                Entry::Param(id) | Entry::Constant(id) | Entry::Computation(id) => {
                                    Some(Visit::Node(id))
                                }
                                Entry::Alias(_) => None,
                            }),
                    );
                }
                Visit::Module(_) => {}
                Visit::EndModule => dot.push_str("  }\n"),
                Visit::Node(id) => {
                    if let Some(node) = self.nodes.get(id) {
                        let label = node
                            .param
                            .as_ref()
                            .map_or(&node.label, |param| &param.label);
                        let label = if label.is_empty() { &node.name } else { label };
                        writeln!(dot, "    {} [label={}];", quote(id.as_str()), quote(label))
                            .unwrap();
                    }
                }
            }
        }

        let vertices: BTreeMap<_, _> = self
            .nodes
            .iter()
            .map(|(id, node)| {
                let container = self
                    .ancestors(&node.module)
                    .filter(|id| collapsed.contains(*id))
                    .last();
                (id, container.map_or_else(|| id.as_str(), ModuleId::as_str))
            })
            .collect();
        let mut edges = BTreeSet::new();
        for (id, node) in &self.nodes {
            let to = vertices[id];
            for dependency in &node.dependencies {
                if let Some(&from) = vertices.get(dependency)
                    && from != to
                {
                    edges.insert((from, to));
                }
            }
        }
        for (from, to) in edges {
            writeln!(dot, "  {} -> {};", quote(from), quote(to)).unwrap();
        }
        dot.push_str("}\n");
        Ok(dot)
    }
}
