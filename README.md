# Graphwright

Graphwright is a Rust crate for declarative computational models. Write the mathematics as ordinary Rust functions, describe their dependencies with `module!`, and run the compiled graph against independent input scenarios.

```rust
use graphwright::{Graph, Result, module};

fn present_value(amount: &f64, rate: &f64, years: &u32) -> f64 {
    amount / (1.0 + rate).powf(f64::from(*years))
}

module! {
    pub Payment() {
        pub node value: f64 = present_value(amount, rate, years);
        pub input amount: f64 = 100.0;
        pub input rate: f64 = 0.05;
        pub input years: u32 = 10;
    }
}

fn main() -> Result<()> {
    let (graph, payment) = Graph::build(Payment::build)?;
    let mut scenario = graph.scenario();
    scenario.set(payment.amount, 250.0)?;
    let run = graph.run(&scenario, payment.value)?;
    assert!((*run.get(payment.value)? - 153.48).abs() < 0.01);
    Ok(())
}
```

A module can contain inline namespaces, reusable module instances, and ordered collections. The compiler resolves forward references and binds incoming dependencies before checking the node DAG. Two modules can consume each other's outputs when the individual computations are acyclic. Use `try node` to record a domain failure and block its consumers.

## Try the interactive demo

```console
cargo run --example solar-lab
```

Open [Solar feasibility lab](http://127.0.0.1:8080). Change the rooftop solar assumptions and run a scenario. Select a node to inspect its dependencies and the run that produced its value, or open **Run comparison** to see how values differ from the reference.

Try **Higher electricity rate** to see Graphwright reuse annual generation and upfront cost while it recalculates savings and payback. **No electricity savings** demonstrates a domain failure in the payback node. Each run compares against the same reference assumptions, so cache reuse is scoped to the current scenario's changes from that reference. Set `GRAPHWRIGHT_DEMO_PORT` to use a different local port.

## Edit a running model

Use `Engine::configured` with a configuration value and a compiler function. The following model aggregates demand across independently editable groups.

```rust
use graphwright::{Engine, Result, module};
use graphwright::engine::{ExecutionSettings, RunRequest};

fn double(value: &f64) -> f64 { value * 2.0 }
fn sum(values: &[&f64]) -> f64 { values.iter().map(|value| **value).sum() }

module! {
    Group(config initial: f64) {
        pub input people: f64 = initial;
        pub node demand: f64 = double(people);
    }
}

module! {
    Model(config specs: Vec<(String, f64)>) {
        pub module groups = for (key, initial) in specs {
            key => Group(initial)
        };
        pub node total: f64 = sum(groups[*].demand);
    }
}

fn main() -> Result<()> {
    let engine = Engine::configured(
        vec![("a".into(), 5.0)],
        |g, config| Model::build(g, Vec::clone(config)),
    )?;
    let initial = engine.view();
    engine.transaction(|tx| tx.set(initial.model.groups.get("a")?.people, 8.0))?;
    engine.run(RunRequest::All, ExecutionSettings::default(), false)?;

    engine.edit(|config| {
        config.push(("b".into(), 10.0));
        Ok(())
    })?;
    let current = engine.view();
    let run = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(*run.execution.get(current.model.total)?, 36.0);
    Ok(())
}
```

The structural edit recompiles the graph, preserves group A's input revision and demand result, and evaluates the new group and affected aggregate on demand. A client can call `subscribe` to receive atomic edit and run publications. Read the updated typed interface from `view`, or use `refresh_input` to rebind an old handle by persistent identity and schema.

Use `@ "stable-key"` on declarations to preserve identity across renames. A collection key expression can return `CollectionKey::named(key, name)` to change a group's readable path independently of its key. Pass references as scalar handles, ordered wildcards as `&[&T]`, and `keyed(...)` wildcards as `&[(&str, &T)]`. The builder supports tuples of up to twelve arguments.

## Inspect and reproduce runs

- `Graph::description` exposes the module tree, node metadata, and original port bindings. Use its dependency and impact information in UI or headless clients.
- `Execution::compare` aligns available results by persistent identity. It reports material differences, changes within tolerance, failures, unavailable values, schema changes, and added or removed nodes. `compare_module` restricts the report to a subtree.
- Save model checkpoints, scenarios, and execution snapshots through Serde or `persistence::write_json`. Checkpoints carry configuration, scenario and graph revisions, commits, and snapshots. Reopen a checkpoint with the same model compiler and build identity. Use `Scenario::migrate_saved` for explicitly compatible software revisions.
- Plain Rust values can be used in computations. Primitive values have built-in codecs. Register domain types with `GraphBuilder::register` or `register_codec` to persist them and compare their values across runs. `Snapshot::compare_using` applies application-specific comparators to saved records. The standalone CLI compares their encoded values.
- Set `GraphBuilder::build_version` to a release identifier when the default Cargo package version is insufficient to identify your compiled code. Version individual operations with `#[graph(implementation = "operation@2")]` or builder options. Expose data that affects a calculation as inputs, or record construction-time captures with `operation_configuration` when using the builder.

The CLI consumes saved topology, snapshot, and checkpoint JSON artifacts.

```console
graphwright inspect snapshot.json groups.a.demand
graphwright impact snapshot.json groups.a.people
graphwright diff baseline.json candidate.json --module groups
graphwright graph snapshot.json --format dot --collapse groups
```

Execution is sequential and demand-driven. The crate provides toolkit-neutral UI bindings through typed handles and subscriptions. Generated structural editors, implicit solvers, recursive module templates, and portable operation registries are deferred.
