# Graphwright

Graphwright is a headless Rust library for typed computational models. Write domain mathematics as ordinary Rust functions, describe dependencies with `module!` or the typed builder, and evaluate immutable scenarios.

Graphwright tracks computational structure. Rust domain types define units, currencies, and what makes a value valid. Use constructors and validated deserialization for individual values. Use `validate` to check relationships across the candidate's inputs and constants.

```rust
use graphwright::{Engine, Result, Value, module};

#[derive(Debug, PartialEq)]
pub struct Usd(f64);
impl Value for Usd {}

pub struct DiscountRate(f64);
impl Value for DiscountRate {}

impl DiscountRate {
    fn from_fraction(value: f64) -> Option<Self> {
        (0.0..=1.0).contains(&value).then_some(Self(value))
    }
}

fn present_value(amount: &Usd, rate: &DiscountRate, years: &u32) -> Usd {
    Usd(amount.0 / (1.0 + rate.0).powf(f64::from(*years)))
}

module! {
    pub Payment() {
        pub node value: Usd = present_value(amount, rate, years);
        pub input amount: Usd = Usd(100.0);
        pub input rate: DiscountRate =
            DiscountRate::from_fraction(0.05).expect("valid default rate");
        pub input years: u32 = 10;
    }
}

fn main() -> Result<()> {
    let engine = Engine::new();
    let initial = engine.create::<Payment>(())?;
    let scenario = engine.edit(&initial, |tx| tx.set(tx.model().amount, Usd(250.0)))?;
    let value = scenario.model().value;
    let run = engine.evaluate(&scenario, value)?;
    assert!((run.get(value)?.0 - 153.48).abs() < 0.01);
    assert_eq!(initial.get(initial.model().amount)?, &Usd(100.0));
    Ok(())
}
```

A module can contain inline namespaces, reusable instances, and ordered collections. The compiler resolves forward references, aliases, and incoming ports before it validates the flattened DAG. Modules can consume each other's outputs wherever the individual computations are acyclic. Use `try node` for operations that can fail and `match` for an explicitly lazy conditional dependency.

## Reconfigure a scenario

```rust
use graphwright::{Engine, Result, module};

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
    let engine = Engine::new();
    let initial = engine.create::<Model>(vec![("a".into(), 5.0)])?;
    let edited = engine.edit(&initial, |tx| tx.set(tx.model().groups.get("a")?.people, 8.0))?;
    engine.evaluate(&edited, edited.model().total)?;

    let candidate = engine.reconfigure(
        &edited,
        |config| {
            config.push(("b".into(), 10.0));
            Ok(())
        },
        |_| Ok(()),
    )?;
    let total = candidate.model().total;
    assert_eq!(*engine.evaluate(&candidate, total)?.get(total)?, 36.0);
    Ok(())
}
```

The structural edit preserves group A's committed input and its compatible demand result. Acquire fresh handles from the candidate's typed interface. The initialization closure can stage edits using those handles before the candidate is validated.

`Engine::sweep` runs independent value branches with a caller-selected worker limit. It returns cases in input order and reports editing or request errors on the affected cases.

Use `@ "stable-key"` before a declaration's type or body to preserve its identity across renames. A collection key expression can return `CollectionKey::named(key, name)` to give an instance a separate readable name. Operations receive scalar references, ordered wildcards as `&[&T]`, and `keyed(...)` wildcards as `&[(&str, &T)]`. Use `groups[key].demand` to select a member during compilation. Declare aliases as `pub alias name: T = target;`.

## Inspect and save

- `Graph::description`, `upstream`, and `downstream` expose potential dependencies. `Execution::record` exposes actual dependencies, provenance, outcomes, and diagnostics. Evaluations retain target values by default. `run_all` retains all values, and `Retention::Evidence` keeps outcome records without value contents.
- `Execution::compare` aligns canonical nodes within a lineage. `compare_with` can explicitly align stable keys across lineages of the same model definition. The report includes source changes, per-execution divergence frontiers, and missing evidence. Evidence without a recorded lineage requires explicit alignment. Register a typed comparator for a domain value with `GraphBuilder::register_comparator`. For saved domain values, use `Snapshot::compare_using` with a graph that has the matching codecs and comparators. Standalone snapshot and CLI comparisons use the built-in comparators and show unavailable results for custom types.
- `Engine::save` creates an authoritative scenario artifact with committed input states and configuration. Use `persistence::write_json_atomic` for file replacement, `Engine::restore` for strict restoration, and `MigrationRegistry` with `Engine::upgrade` for explicit schema changes. Format 1 artifacts include a canonical topology inventory for tracking retired identities and reviewing migrations. Historical files without that inventory retain their recorded module and input IDs. The default configuration codec rejects non-finite floats and present options encoded as JSON null. Use paired `ModelDefinition` configuration codecs with a versioned schema for additional representations.
- `Scenario::manifest` records schemas, defaults, rule identities, and topology for review. `Scenario::readiness` reports known and possible missing inputs without evaluating computational nodes. `Scenario::check_complete` checks all sources and pending rules for workflows that require finalized state. Serialize `Execution::snapshot` separately to retain provenance, including source history and explicit references to unavailable historical producers.
- Domain value types implement `Value` to opt in to semantic immutability. Common primitives and containers implement it already. Use `GraphBuilder::register` for Serde codecs or `register_codec` for custom encodings. Decode domain values through their validated constructors. Schema IDs identify the declared value contract and migrations implement changes in ordinary Rust. Comparison is registered separately from persistence. Input labels and descriptions appear in inspection and reports.
- Operations must derive their results from declared arguments or recorded immutable configuration. Version individual operations through `#[graph(implementation = "operation@2")]` or builder options. Function pointers and captured callables reuse results within their compiled graph. Cross-revision reuse for these callables requires `GraphBuilder::operation_binding` to identify the selected code and `operation_configuration` to identify its captured parameters.
- `GraphBuilder::build_version` sets a release label. Supply a transitive build identity through `GraphBuilder::build_identity` or the compile-time `GRAPHWRIGHT_BUILD_IDENTITY` variable for macro roots. The release process is responsible for covering the model, dependencies, toolchain, target, features, and options relevant to analysis. Strict restore reports build compatibility separately from recoverable state. `RestorePolicy::HistoricalImplementation` requires matching build identities. Execution settings and numerical comparison establish any stronger level of reproducibility.

The CLI reads saved topology, execution, and session checkpoint JSON.

```console
graphwright inspect snapshot.json groups.a.demand
graphwright impact snapshot.json groups.a.people
graphwright diff baseline.json candidate.json --module groups
graphwright graph snapshot.json --format dot --collapse groups
```

## Examples

Run `cargo run --example portfolio` for a headless discounted-cashflow example with typed assumptions, nested groups, sensitivity analysis, and snapshot restoration. Run `cargo run --example reserve_rollforward` for a keyed temporal recurrence. The existing `cargo run --example solar-lab` serves an interactive solar feasibility example on port 8080 and uses `LiveHistory` for checkpoint and event history. Use `Session` to publish a typed scenario with an expected base ID. `LiveRetention` controls recent commits, execution evidence, cache entries, and event backlog. A subscriber that fills its backlog can reconnect to obtain the current view. Applications can archive checkpoint evidence separately.
