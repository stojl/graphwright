use graphwright::{
    Error, NodeId, Result,
    audit::{Alignment, RunComparison},
    engine::Snapshot,
    graph::{Description, Inspection},
    persistence::{Checkpoint, read_json, write_json},
};
use serde::Deserialize;
use std::{collections::BTreeSet, fs::File, io, process::ExitCode};

const USAGE: &str = "Usage
  graphwright inspect ARTIFACT [PATH]
  graphwright inspect ARTIFACT --limit N
  graphwright impact ARTIFACT NODE_PATH
  graphwright diff BASELINE_SNAPSHOT CANDIDATE_SNAPSHOT [--module PATH] [--align-stable-keys]
  graphwright graph ARTIFACT [--format dot] [--collapse MODULE_PATH]...

ARTIFACT is a Graphwright topology, execution snapshot, or checkpoint JSON file.
Omit PATH to inspect the whole topology. Use --limit for a bounded summary.";

#[derive(Deserialize)]
#[serde(untagged)]
enum Artifact {
    Snapshot(Box<Snapshot>),
    Checkpoint(Checkpoint<serde_json::Value>),
    Topology(Description),
}

impl Artifact {
    fn load(path: &str) -> Result<Self> {
        let artifact: Self = read_json(io::BufReader::new(File::open(path)?))?;
        if let Some(snapshot) = artifact.snapshot() {
            snapshot.check_format()?;
        }
        Ok(artifact)
    }

    fn topology(&self) -> Result<&Description> {
        match self {
            Self::Snapshot(snapshot) => Ok(&snapshot.graph),
            Self::Checkpoint(checkpoint) => checkpoint
                .current()
                .map(|revision| revision.topology.as_ref())
                .ok_or_else(|| Error::Query("checkpoint contains no revisions".into())),
            Self::Topology(topology) => Ok(topology),
        }
    }

    fn snapshot(&self) -> Option<&Snapshot> {
        match self {
            Self::Snapshot(snapshot) => Some(snapshot),
            Self::Checkpoint(checkpoint) => checkpoint.current_snapshot().map(AsRef::as_ref),
            Self::Topology(_) => None,
        }
    }
}

fn output(value: &impl serde::Serialize) -> Result<()> {
    use std::io::Write;
    let mut stdout = io::stdout().lock();
    write_json(value, &mut stdout)?;
    writeln!(stdout)?;
    Ok(())
}

fn inspect(file: &str, path: Option<&str>) -> Result<()> {
    #[derive(serde::Serialize)]
    struct View<'a> {
        #[serde(flatten)]
        inspection: Inspection<'a>,
        #[serde(skip_serializing_if = "Option::is_none")]
        execution: Option<&'a graphwright::engine::NodeRecord>,
        #[serde(skip_serializing_if = "Option::is_none")]
        consumers: Option<BTreeSet<NodeId>>,
    }

    let artifact = Artifact::load(file)?;
    let topology = artifact.topology()?;
    match path {
        None => output(topology),
        Some(path) => {
            let inspection = topology
                .inspect(path)
                .ok_or_else(|| unknown("path", path))?;
            let id = match &inspection {
                Inspection::Node { id, .. } => Some(*id),
                Inspection::Port { port, .. } => Some(&port.resolved),
                _ => None,
            };
            output(&View {
                inspection,
                execution: id.and_then(|id| artifact.snapshot()?.records.get(id)),
                consumers: id.map(|id| topology.consumers(id)).transpose()?,
            })
        }
    }
}

fn summary(file: &str, limit: &str) -> Result<()> {
    let limit = limit
        .parse::<usize>()
        .map_err(|_| Error::Query("expected a nonnegative node limit".into()))?;
    let artifact = Artifact::load(file)?;
    let graph = artifact.topology()?;
    let evidence = artifact.snapshot();
    let nodes: Vec<_> = graph
        .nodes
        .iter()
        .take(limit)
        .map(|(id, node)| {
            serde_json::json!({
                "id": id, "path": node.path, "type": node.rust_type, "schema": node.schema,
                "outcome": evidence.and_then(|run| run.records.get(id)).map(|row| row.outcome),
            })
        })
        .collect();
    output(&serde_json::json!({
        "node_count": graph.nodes.len(), "module_count": graph.modules.len(), "nodes": nodes,
    }))
}

fn impact(file: &str, path: &str) -> Result<()> {
    let artifact = Artifact::load(file)?;
    let graph = artifact.topology()?;
    let id = match graph.inspect(path) {
        Some(Inspection::Node { id, .. }) => id,
        Some(Inspection::Port { port, .. }) => &port.resolved,
        _ => return Err(unknown("node", path)),
    };
    let paths: BTreeSet<_> = graph
        .impact(id)?
        .iter()
        .map(|id| graph.nodes[id].path.as_str())
        .collect();
    output(&paths)
}

fn diff(baseline: &str, candidate: &str, mut options: &[&str]) -> Result<()> {
    let baseline: Snapshot = read_json(io::BufReader::new(File::open(baseline)?))?;
    let candidate: Snapshot = read_json(io::BufReader::new(File::open(candidate)?))?;
    if options.is_empty() && baseline.saved_model.is_some() && candidate.saved_model.is_some() {
        return output(&baseline.compare_run(&candidate, RunComparison::default())?);
    }
    let mut module = None;
    let mut alignment = Alignment::Lineage;
    while !options.is_empty() {
        match options {
            ["--module", path, rest @ ..] if module.is_none() => {
                module = Some(
                    candidate
                        .graph
                        .find_module(path)
                        .or_else(|| baseline.graph.find_module(path))
                        .ok_or_else(|| unknown("module", path))?,
                );
                options = rest;
            }
            ["--align-stable-keys", rest @ ..] if alignment == Alignment::Lineage => {
                alignment = Alignment::StableKeys;
                options = rest;
            }
            _ => return Err(Error::Query(USAGE.into())),
        }
    }
    let report = baseline.compare_with(&candidate, module, alignment)?;
    output(&report)
}

fn graph(file: &str, options: &[&str]) -> Result<()> {
    use std::io::Write;
    let artifact = Artifact::load(file)?;
    let topology = artifact.topology()?;
    let mut collapsed = BTreeSet::new();
    let mut options = options;
    while !options.is_empty() {
        match options {
            ["--format", "dot", rest @ ..] => options = rest,
            ["--collapse", path, rest @ ..] => {
                collapsed.insert(
                    topology
                        .find_module(path)
                        .ok_or_else(|| unknown("module", path))?
                        .clone(),
                );
                options = rest;
            }
            _ => return Err(Error::Query(USAGE.into())),
        }
    }
    write!(
        io::stdout().lock(),
        "{}",
        topology.dot_with_collapsed(&collapsed)?
    )?;
    Ok(())
}

fn unknown(kind: &str, path: &str) -> Error {
    Error::Query(format!("unknown {kind} {path:?}"))
}

fn run(args: &[&str]) -> Result<()> {
    match args {
        [] | ["-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["inspect", file] => inspect(file, None),
        ["inspect", file, path] => inspect(file, Some(path)),
        ["inspect", file, "--limit", limit] => summary(file, limit),
        ["impact", file, path] => impact(file, path),
        ["diff", baseline, candidate, options @ ..] => diff(baseline, candidate, options),
        ["graph", file, options @ ..] => graph(file, options),
        _ => Err(Error::Query(USAGE.into())),
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
