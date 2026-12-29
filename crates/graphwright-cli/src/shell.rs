//! Named scenarios of one model, and the commands on them.

use crate::{
    command::{Command, Edit, USAGE, error, parse},
    complete::Names,
    entry,
    path::{find, find_param, within},
    reply::{Change, Param, Reply, Row, Scenario as Listed, Shown, parts, plain},
};
use graphwright::{
    Engine, Error, Execution, ModelDefinition, NodeId, Result, Scenario, Targets,
    engine::Outcome,
    graph::{Description, NodeDescription},
    persistence::{ScenarioArtifact, read_json, write_json_atomic, write_json_new},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};

struct Named<M: ModelDefinition> {
    name: String,
    from: Option<String>,
    scenario: Scenario<M>,
}

/// The scenarios of one session. A scenario never changes, and its name is
/// never given to another.
pub struct Shell<M: ModelDefinition> {
    engine: Engine,
    scenarios: Vec<Named<M>>,
    current: usize,
    private_allowed: bool,
}

fn nodes(
    graph: &Description,
    keep: fn(&NodeDescription) -> bool,
) -> impl Iterator<Item = &NodeId> + Clone {
    let kept = graph.nodes.iter().filter(move |(_, node)| keep(node));
    kept.map(|(id, _)| id)
}

fn params(graph: &Description) -> impl Iterator<Item = &NodeId> + Clone {
    nodes(graph, |node| node.param.is_some())
}

fn results(graph: &Description) -> impl Iterator<Item = &NodeId> {
    nodes(graph, |node| node.published_shape.is_some())
}

/// Parameters whose values differ, in the order of their paths.
fn changes<M: ModelDefinition>(before: &Scenario<M>, after: &Scenario<M>) -> Result<Vec<Change>> {
    let graphs = [before, after].map(|scenario| scenario.graph().description());
    let ids: BTreeSet<_> = graphs.into_iter().flat_map(params).collect();
    let mut changed = Vec::new();
    for id in ids {
        let value = |scenario: &Scenario<M>| {
            let node = scenario.graph().description().nodes.get(id);
            match node.filter(|node| node.param.is_some()) {
                Some(_) => scenario.get_json(id),
                None => Ok(None),
            }
        };
        let (old, new) = (value(before)?, value(after)?);
        if old == new {
            continue;
        }
        let node = graphs[1].nodes.get(id).or_else(|| graphs[0].nodes.get(id));
        let node = node.expect("in one of the graphs");
        changed.push(Change {
            path: node.path.clone(),
            id: id.clone(),
            private: !node.public,
            parts: match (&old, &new) {
                (Some(old), Some(new)) => parts(old, new, entry::is_map(node)),
                _ => Vec::new(),
            },
            before: old,
            after: new,
        });
    }
    changed.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(changed)
}

/// Why a result was not calculated, naming what has to be fixed.
fn failure(run: &Execution, id: &NodeId) -> String {
    let nodes = &run.graph().description().nodes;
    let Ok(record) = run.published_record(id) else {
        return "it is not published".into();
    };
    let records = &run.evidence().records;
    let mut causes: Vec<_> = record.blocked_by.iter().collect();
    if causes.is_empty() {
        causes.push(id);
    }
    let causes = causes.into_iter().map(|cause| {
        let path = &nodes[cause].path;
        match records.get(cause) {
            Some(record) if record.outcome == Outcome::MissingParam => format!("{path} is not set"),
            Some(record) => match &record.error {
                Some(message) => format!("{path} failed: {message}"),
                None => format!("{path} is unavailable"),
            },
            None => format!("{path} is unavailable"),
        }
    });
    causes.collect::<Vec<_>>().join(", ")
}

impl<M: ModelDefinition> Shell<M>
where
    M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    /// Start with a scenario named `base`. Give the engine any resources that
    /// the model needs.
    pub fn new(engine: Engine, base: Scenario<M>) -> Self {
        Self {
            engine,
            scenarios: vec![Named {
                name: "base".into(),
                from: None,
                scenario: base,
            }],
            current: 0,
            private_allowed: true,
        }
    }

    /// Refuse the `--private` option, so that private parameters stay as they are.
    #[must_use]
    pub fn forbid_private(mut self) -> Self {
        self.private_allowed = false;
        self
    }

    /// The name of the scenario that commands use unless they name one.
    pub fn current(&self) -> &str {
        &self.scenarios[self.current].name
    }

    /// Execute one line. A blank line or a comment has no reply. A command
    /// that fails changes nothing.
    pub fn execute(&mut self, line: &str) -> Result<Option<Reply>> {
        parse(line)?
            .map(|command| self.command(command))
            .transpose()
    }

    fn command(&mut self, command: Command) -> Result<Reply> {
        match command {
            Command::Params {
                scenario,
                path,
                full,
            } => self.params(self.get(scenario)?, path, full),
            Command::Results { path } => {
                let graph = self.scenarios[self.current].scenario.graph().description();
                let mut available: Vec<_> = within(graph, path.as_deref(), results(graph))?
                    .into_iter()
                    .map(|id| Row {
                        path: graph.nodes[id].path.clone(),
                        id: id.clone(),
                        before: None,
                        shown: Shown::default(),
                    })
                    .collect();
                available.sort_by(|a, b| a.path.cmp(&b.path));
                Ok(Reply::Results { available })
            }
            Command::Show {
                scenario,
                paths,
                full,
            } => self.show(self.get(scenario)?, &paths, full),
            Command::Edit {
                base,
                edit,
                name,
                private,
            } => self.edit(base, &edit, name, private),
            Command::Compare {
                baseline,
                candidate,
                paths,
                full,
            } => self.compare(
                self.named(&baseline)?,
                self.named(&candidate)?,
                &paths,
                full,
            ),
            Command::Scenarios => Ok(Reply::Scenarios {
                current: self.current().into(),
                scenarios: self
                    .scenarios
                    .iter()
                    .map(|named| Listed {
                        name: named.name.clone(),
                        from: named.from.clone(),
                    })
                    .collect(),
            }),
            Command::Use(name) => {
                self.current = self.position(&name)?;
                Ok(Reply::Current { current: name })
            }
            Command::Undo => {
                let named = &self.scenarios[self.current];
                let from = named.from.clone();
                let from =
                    from.ok_or_else(|| error(format!("@{} is where it started", named.name)))?;
                self.current = self.position(&from)?;
                Ok(Reply::Current { current: from })
            }
            Command::Open { file, name } => self.open(file, name),
            Command::Save {
                scenario,
                file,
                force,
            } => self.save(self.get(scenario)?, file, force),
            Command::Help => Ok(Reply::Help { help: USAGE.into() }),
        }
    }

    fn position(&self, name: &str) -> Result<usize> {
        let position = self.scenarios.iter().position(|named| named.name == name);
        position.ok_or_else(|| error(format!("there is no scenario @{name}")))
    }

    fn named(&self, name: &str) -> Result<&Named<M>> {
        Ok(&self.scenarios[self.position(name)?])
    }

    fn get(&self, name: Option<String>) -> Result<&Named<M>> {
        name.map_or(Ok(&self.scenarios[self.current]), |name| self.named(&name))
    }

    /// Check a given name before any work, or choose the next free one.
    fn new_name(&self, name: Option<String>) -> Result<String> {
        let taken = |name: &str| self.position(name).is_ok();
        let Some(name) = name else {
            let mut names = (1..).map(|number| format!("s{number}"));
            return Ok(names.find(|name| !taken(name)).expect("a free name"));
        };
        let valid = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
        if name.is_empty() || !name.chars().all(valid) {
            return Err(error("a scenario name has only letters, digits, - and _"));
        }
        if taken(&name) {
            return Err(error(format!("there already is a scenario @{name}")));
        }
        Ok(name)
    }

    fn add(&mut self, name: String, from: Option<String>, scenario: Scenario<M>) {
        self.current = self.scenarios.len();
        self.scenarios.push(Named {
            name,
            from,
            scenario,
        });
    }

    fn params(&self, named: &Named<M>, path: Option<String>, full: bool) -> Result<Reply> {
        let graph = named.scenario.graph().description();
        let mut listed = Vec::new();
        for id in within(graph, path.as_deref(), params(graph))? {
            let node = &graph.nodes[id];
            let value = named.scenario.get_json(id)?;
            listed.push(Param {
                path: node.path.clone(),
                id: id.clone(),
                description: node
                    .param
                    .as_ref()
                    .map_or_else(String::new, |param| param.description.clone()),
                set: value.is_some(),
                private: !node.public,
                map: entry::is_map(node),
                shown: value.map_or_else(Shown::default, |value| Shown::new(value, full)),
            });
        }
        listed.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Reply::Params {
            scenario: named.name.clone(),
            params: listed,
        })
    }

    fn evaluate(&self, scenario: &Scenario<M>, ids: &[NodeId]) -> Result<Execution> {
        let targets = ids.iter().map(|id| scenario.graph().published_target(id));
        self.engine
            .evaluate(scenario, targets.collect::<Result<Targets>>()?)
    }

    fn show(&self, named: &Named<M>, paths: &[String], full: bool) -> Result<Reply> {
        let graph = named.scenario.graph().description();
        let ids = paths
            .iter()
            .map(|path| find(graph, path, "result", results(graph)));
        let ids = ids.map(|id| id.cloned()).collect::<Result<Vec<_>>>()?;
        let run = self.evaluate(&named.scenario, &ids)?;
        let rows = ids.into_iter().map(|id| {
            let path = graph.nodes[&id].path.clone();
            let value = published(&run, &id).map_err(|why| error(format!("no {path}: {why}")))?;
            Ok(Row {
                path,
                before: None,
                shown: Shown::new(value, full),
                id,
            })
        });
        Ok(Reply::Shown {
            scenario: named.name.clone(),
            results: rows.collect::<Result<_>>()?,
        })
    }

    fn edit(
        &mut self,
        base: Option<String>,
        edit: &Edit,
        name: Option<String>,
        private: bool,
    ) -> Result<Reply> {
        if private && !self.private_allowed {
            return Err(error("this program does not allow --private"));
        }
        let name = self.new_name(name)?;
        let base = self.get(base)?;
        let graph = base.scenario.graph().description();
        let mut whole = BTreeSet::new();
        let mut entries = BTreeSet::new();
        let mut resolve = |path: &str| {
            let (id, key) = find_param(graph, path, params(graph))?;
            let node = &graph.nodes[id];
            if !node.public && !private {
                let hint = if self.private_allowed {
                    ". Use --private to change it anyway"
                } else {
                    ""
                };
                let path = &node.path;
                return Err(error(format!("{path} is private to its module{hint}")));
            }
            let twice = match &key {
                Some(key) => whole.contains(id) || !entries.insert((id, key.text.clone())),
                None => !whole.insert(id) || entries.iter().any(|(entry, _)| *entry == id),
            };
            if twice {
                return Err(error(format!("{} is given twice", node.path)));
            }
            Ok((id, key))
        };
        let scenario = self.engine.edit(&base.scenario, |tx| {
            match edit {
                Edit::Set(values) => {
                    for (path, value) in values {
                        match resolve(path)? {
                            (id, None) => tx.set_json(id, value)?,
                            (id, Some(key)) => entry::set(tx, id, &key, value)?,
                        }
                    }
                }
                Edit::Add(values) => {
                    for (path, value) in values {
                        let (id, key) = resolve(path)?;
                        entry::add(tx, id, &entry::required(key, "add", path)?, value)?;
                    }
                }
                Edit::Remove(paths) => {
                    for path in paths {
                        let (id, key) = resolve(path)?;
                        entry::remove(tx, id, &entry::required(key, "remove", path)?)?;
                    }
                }
                Edit::Clear(paths) | Edit::Reset(paths) => {
                    for path in paths {
                        match resolve(path)? {
                            (_, Some(_)) => {
                                return Err(error(format!(
                                    "{path} is an entry. Use remove, or give the whole parameter"
                                )));
                            }
                            (id, None) if matches!(edit, Edit::Clear(_)) => tx.clear_id(id)?,
                            (id, None) => tx.reset_id(id)?,
                        }
                    }
                }
            }
            Ok(())
        })?;
        let changed = changes(&base.scenario, &scenario)?;
        let from = base.name.clone();
        self.add(name.clone(), Some(from.clone()), scenario);
        Ok(Reply::Edited {
            scenario: name,
            from,
            changed,
        })
    }

    fn compare(
        &self,
        baseline: &Named<M>,
        candidate: &Named<M>,
        paths: &[String],
        full: bool,
    ) -> Result<Reply> {
        let sides = [baseline, candidate].map(|named| &named.scenario);
        let graphs = sides.map(|scenario| scenario.graph().description());
        let find_either = |path: &String| {
            let found = find(graphs[1], path, "result", results(graphs[1]));
            found.or_else(|cause| {
                find(graphs[0], path, "result", results(graphs[0])).map_err(|_| cause)
            })
        };
        let ids: BTreeSet<&NodeId> = if paths.is_empty() {
            graphs.into_iter().flat_map(results).collect()
        } else {
            paths.iter().map(find_either).collect::<Result<_>>()?
        };
        let mut values = Vec::new();
        for (scenario, graph) in sides.into_iter().zip(graphs) {
            let known: BTreeSet<_> = results(graph).collect();
            let present: Vec<_> = ids.intersection(&known).map(|id| (*id).clone()).collect();
            let run = self.evaluate(scenario, &present)?;
            let side = present.into_iter().map(|id| {
                let value = published(&run, &id);
                (id, value)
            });
            values.push(side.collect::<BTreeMap<_, _>>());
        }
        let missing = || Err("not in this scenario".to_owned());
        let mut rows = Vec::new();
        let mut unchanged = 0;
        for id in ids {
            let [before, after] = [0, 1].map(|side| values[side].get(id).cloned());
            let (before, after) = (
                before.unwrap_or_else(missing),
                after.unwrap_or_else(missing),
            );
            if paths.is_empty() && before == after && before.is_ok() {
                unchanged += 1;
                continue;
            }
            let shown = |value: Result<Json, String>| match value {
                Ok(value) => Shown::new(value, full),
                Err(error) => Shown {
                    error: Some(error),
                    ..Shown::default()
                },
            };
            let node = graphs[1].nodes.get(id).or_else(|| graphs[0].nodes.get(id));
            rows.push(Row {
                path: node.expect("in one of the graphs").path.clone(),
                id: id.clone(),
                before: Some(shown(before)),
                shown: shown(after),
            });
        }
        rows.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Reply::Compared {
            baseline: baseline.name.clone(),
            candidate: candidate.name.clone(),
            changed: changes(&baseline.scenario, &candidate.scenario)?,
            results: rows,
            unchanged,
        })
    }

    fn open(&mut self, file: String, name: Option<String>) -> Result<Reply> {
        let name = self.new_name(name)?;
        let unreadable = |cause: Error| error(format!("cannot open {file}: {cause}"));
        let artifact = read_json::<ScenarioArtifact>(&file).map_err(|cause| {
            // Studio and the examples also write runs, which are easily confused.
            match read_json::<Json>(&file) {
                Ok(json) if json.get("records").is_some() => {
                    error(format!("{file} is a run with results, not a saved model"))
                }
                _ => unreadable(cause),
            }
        })?;
        let scenario = self.engine.restore::<M>(&artifact).map_err(unreadable)?;
        self.add(name.clone(), None, scenario);
        Ok(Reply::Opened {
            scenario: name,
            opened: file,
        })
    }

    fn save(&self, named: &Named<M>, file: String, force: bool) -> Result<Reply> {
        let artifact = self.engine.save(&named.scenario)?;
        let written = if force {
            write_json_atomic(&artifact, &file)
        } else {
            write_json_new(&artifact, &file)
        };
        written.map_err(|cause| match cause {
            Error::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists => {
                error(format!("{file} already exists. Use --force to replace it"))
            }
            cause => error(format!("cannot save {file}: {cause}")),
        })?;
        Ok(Reply::Saved {
            scenario: named.name.clone(),
            saved: file,
        })
    }
}

impl<M: ModelDefinition> Names for Shell<M> {
    fn graph(&self) -> &Description {
        self.scenarios[self.current].scenario.graph().description()
    }

    fn scenarios(&self) -> Vec<String> {
        let names = self.scenarios.iter().map(|named| named.name.clone());
        names.collect()
    }

    fn params(&self) -> Vec<&NodeId> {
        params(self.graph()).collect()
    }

    fn results(&self) -> Vec<&NodeId> {
        results(self.graph()).collect()
    }

    fn keys(&self, param: &NodeId) -> Vec<String> {
        if !entry::is_map(&self.graph().nodes[param]) {
            return Vec::new();
        }
        match self.scenarios[self.current].scenario.get_json(param) {
            Ok(Some(Json::Array(pairs))) => pairs.iter().map(|pair| pair[0].to_string()).collect(),
            _ => Vec::new(),
        }
    }
}

fn published(run: &Execution, id: &NodeId) -> Result<Json, String> {
    match run.published_value(id) {
        Ok(value) => Ok(plain(value)),
        Err(Error::ResultUnavailable { .. }) => Err(failure(run, id)),
        Err(cause) => Err(cause.to_string()),
    }
}
