# Graphwright

**Composable computational models in Rust.** Define computations once and reuse, inspect, test, restore and compare their results independently. Write domain functions in ordinary Rust and declare how their typed inputs connect with `module!` or `GraphBuilder`.

## When to use it

Graphwright suits models that people edit, save and revisit, such as forecasts, budgets, pricing or simulations with many related outputs. It fits when you want to:

- change an assumption and recompute only what depends on it
- branch a scenario and compare its results with another
- see which inputs and which run produced a number
- save a model, reopen it with newer code and compare it with a recorded baseline

A spreadsheet is quicker for a small model that one person maintains by hand. Graphwright adds types, tests, version control and reusable modules. [Salsa](https://github.com/salsa-rs/salsa) is a better fit for compilers and language servers, where queries discover their dependencies as they run. Graphwright declares the graph up front, which gives every value a stable identity to inspect, save and compare. If you compute a result once and never revisit it, plain functions are enough.

## Define a model and read several outputs

A parameter is a committed input. A node computes a typed value from declared dependencies. A module groups reusable structure. The engine evaluates a scenario, which holds immutable committed inputs and configuration, and returns an execution that owns its results and evidence.

```rust
use graphwright::{Engine, Result, engine::Outcome, module};

fn gross(price: &i64, quantity: &i64) -> i64 { price * quantity }
fn net(gross: &i64, expense: &i64) -> i64 { gross - expense }
fn tax(net: &i64) -> i64 { net / 10 }

module! {
    Budget() {
        pub param price: i64 = 20;
        pub param quantity: i64 = 40;
        pub param expense: i64 = 150;
        node gross: i64 = gross(price, quantity);
        pub node profit: i64 = net(gross, expense);
        pub node tax: i64 = tax(profit);
        pub node cost: i64 = net(gross, profit);

        publish { profit, tax }
    }
}

fn main() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Budget>(())?;
    let model = scenario.model();
    let run = engine.evaluate(&scenario, model.published())?;
    assert_eq!((*run.get(model.profit)?, *run.get(model.tax)?), (650, 65));
    assert_eq!(run.record(model.cost)?.outcome, Outcome::Skipped);

    let later = engine.evaluate(&scenario, model.cost)?;
    assert_eq!(later.get(model.cost)?, &150);
    assert_eq!(later.record(model.profit)?.outcome, Outcome::Reused);
    Ok(())
}
```

Request one handle, a tuple of up to six handles, a collection projection by reference, or a programmatically constructed `Targets`. Any accessible node is a valid target. A shared dependency is resolved once within one evaluation, even when requested directly and through another output. Independent branches outside demand may stay unevaluated.

`Execution::get` borrows a retained value. `Execution::shared` clones its `Arc<T>` so another owner can retain it independently of the execution. A domain failure is recorded on its node and blocks dependent nodes. Successful independent targets remain available and their successful computations can enter the cache. Failed computations are not cached by standalone evaluation. A bad request such as a foreign handle fails before evaluation. Use `evaluate_with` for custom settings or retention.

## Publish results for a GUI or report

Use `publish { profit, tax }` to declare which results a module offers in a result browser. The list preserves declaration order. `pub` controls Rust access independently. You can publish a private computation or keep a public helper out of the list. A module with no declaration publishes nothing. An ordinary evaluation still runs only what its caller requests.

`scenario.published()` selects the root list and `scenario.all_published()` the lists of all modules. Use `child.published()` to select a child module's list. A parent can explicitly include a child result or a projection such as `publish { liability, companies[*].liability }`. Nothing is promoted automatically. `GraphBuilder::publish(&module, node)` and `publish_projection` provide the same features for builder models.

For a result browser, call `graph.published(module_id)?` to enumerate stable node IDs. Read each node's label and `published_shape` from `graph.description().nodes` before evaluation. Pass `graph.published_target(id)?` to the engine to request one result. `run.published_value(id)?` reads the retained presentation and `run.published_record(id)?` supplies its outcome and provenance.

Derive `Publish` on domain types. Mark the fields that a user can select with `#[publish]`. Vectors and arrays are position-addressed series. Maps and structural collections always use keys. The following example requests two columns from a keyed set of coverages.

```rust
use graphwright::{Engine, Publish, PublishedPath, PublishedValue, Result, Targets, Value, module};
use graphwright::publish::Segment::{Each, Field};
use std::collections::BTreeMap;

#[derive(Publish)]
struct Coverage {
    #[publish(label = "Annual premium")]
    premium: i64,
    #[publish]
    cashflows: Vec<i64>,
}

#[derive(Value, Publish)]
struct Policy {
    #[publish]
    coverages: BTreeMap<String, Coverage>,
}

fn calculate(price: &i64) -> Policy {
    let life = Coverage { premium: *price, cashflows: vec![*price, -*price] };
    Policy { coverages: BTreeMap::from([("life".into(), life)]) }
}

module! {
    Plan() {
        param price: i64 = 1200;
        node policy: Policy = calculate(price);
        publish { policy }
    }
}

fn main() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Plan>(())?;
    let graph = scenario.graph();
    let node = &graph.published(scenario.model().module_id())?[0];
    let columns = ["premium", "cashflows"].map(|field| PublishedPath {
        node: node.clone(),
        segments: vec![Field("coverages".into()), Each, Field(field.into())],
    });
    let targets = columns.iter().map(|c| c.targets(graph)).collect::<Result<Targets>>()?;
    let run = engine.evaluate(&scenario, targets)?;
    assert_eq!(run.evidence().requested.len(), 1);
    assert_eq!(columns[0].read(&run)?, PublishedValue::Collection(vec![
        ("life".into(), PublishedValue::Signed(1200))
    ]));
    assert_eq!(columns[1].archived(run.archive())?, columns[1].read(&run)?);
    Ok(())
}
```

Several columns referencing the same node share one computation. Archive export includes presentations for retained published nodes, even when the domain types have no persistence codec. The domain payload and the presentation are separate. A run archive can also include private nodes, inputs and other evidence. [Custom values, unions and saved selections](docs/advanced.md#published-values)

## Edit a model from a terminal

`graphwright-cli` gives any model a command line. The program is compiled with the model and takes the configuration to start from.

```rust,ignore
fn main() -> std::process::ExitCode {
    graphwright_cli::run::<Portfolio>(groups(2, 3))
}
```

```console
$ cargo run -p graphwright-cli --example edit_portfolio
@base> set discount 0.04
@s1 = @base with
  market.discount   0.05 → 0.04
@s1> compare @base @s1 liability
```

Each edit makes a new named scenario. Enter `help` for the commands. Tab completes commands, scenarios and paths, and the arrow keys recall earlier commands. It also reads commands from a pipe, stops at the first error and prints JSON with `--json`, which suits scripts and agents. Use `Shell::new(engine, scenario)` for a model that needs resources. [Design and examples](docs/cli-sessions.md)

## Edit and inspect a model

Use `engine.edit(&scenario, |tx| tx.set(tx.model().price, 22))` to produce the next scenario. Batch related writes in the same closure and validate the staged values with `tx.get` before returning `Ok(())`. A rejected transaction leaves the original state intact. Use checked domain constructors and deserializers to enforce invariants inside each value.

Use `graph.inspect_node(handle)` for its type and metadata, `graph.node_id(handle)` for its stable identity, and `graph.dependencies(handle)` and `graph.consumers(handle)` for immediate edges. `execution.record(handle)` shows the outcome, actual dependencies, observation versions, invalidation generation and originating execution. If a node ran twice, compare the two records. `Reused` indicates an earlier realization. Different observed versions, settings or resource contexts identify changes relevant to reuse. The records cannot always identify why a cache entry was absent.

```console
graphwright inspect run.json groups.a.demand
graphwright inspect run.json --limit 20
graphwright impact run.json groups.a.people
graphwright diff baseline.json candidate.json
graphwright graph run.json --format dot --collapse groups
```

## Explore a model in Graphwright Studio

Graphwright Studio is a read-only viewer for saved runs. It shows how a model is connected, explains where a value came from, and traces a changed result back to the inputs that differ.

```console
cargo run --locked --example portfolio -- target/portfolio
cargo run --locked --release -p graphwright-studio -- target/portfolio/baseline.json target/portfolio/stress.json
```

Pass one file to explore a run or a graph description, or a baseline and a candidate to compare them. You can also drop files onto the window.

The **Results** tab lists what each module publishes. Open modules, tables and rows to go from a total down to a single value. A collection appears as a table that sorts by any column, whether its members are modules or entries of a published map, and a series of numbers as a chart. A run only has the results it was asked for, so evaluate with `scenario.all_published()` to include what inner modules publish. With two runs, every value is shown against its baseline, and **Only changed** hides the rest. Select a result to see where it comes from.

The **Map** tab shows how those values are connected. The **Published** filter shows results selected by model authors. **Requested** shows what this particular run asked for. It reads from left to right. Open and close modules with their + and − signs. Select anything to highlight what feeds it and what depends on it, and choose **Only what's connected** to hide the rest. A dashed line is a declared dependency that the run did not read.

Save your own runs with `write_json(execution.archive(), file)`. Evaluate with `Retention::All` to include intermediate values, and give each value type a schema. Studio marks values that were not saved.

## Bind a UI and restore a saved model

Use the separate `graphwright-egui` adapter. Build a `Host` once for the model. In its render closure, `gw.text(ui, model.price)` renders a text editor and `gw.show_result(ui, model.profit)` requests and displays a current result. Use `gw.show_published(ui, model.module_id())` to request and display one module’s declared results together. Each control takes the `Ui` to draw in, so it works inside any egui container. The host collects demand and submits staged commands after rendering. See the [minimal native example](apps/graphwright-demo/examples/minimal.rs).

The view supplies committed values to every editor. Text drafts and focus stay in the UI. A draft follows a compatible parameter through edits in the same model lifetime and becomes conflicted if its committed value changes. Replacing the active model through Open starts a fresh lifetime, clears drafts and prevents older work from publishing into the restored view. Use `Commands::check` to validate the full staged transaction. Two edits can be committed and saved in one transaction.

For a unit enum, use `gw.select(ui, param, &[Mode::Draft, Mode::Approved])` and store stable Serde variant names. For a result containing records, use `gw.editor(param).select_from(ui, choices, id, label)`. `select_optional_from` binds an `Option<Id>` and shows a placeholder when it is empty. The selector holds the committed ID when choices are loading, failed, empty, duplicated or missing that ID. A separate fallible node can resolve the selected ID for downstream work and headless callers. Clear or replace selections through explicit transactions. Use ordinary demand and explicit refresh for external choices.

Run `cargo run --locked -p graphwright-demo` for the workforce plan. Save a plan with the `operations` department selected, switch the directory to **Updated**, click **Refresh** and reopen the saved plan. The editor keeps the saved ID and the directory record shows a resolution error. Switching to **Offline** and refreshing shows an acquisition failure while independent allocation results remain usable. [Advanced UI controls and examples](docs/advanced.md#author-a-native-application)

## Record a run and compare with its baseline

Use `Engine::record_run` to obtain the exact saved model artifact and its execution. Persist the model and `execution.archive()` separately. The archive records the run ID, timestamp, engine and application version, requested targets, outcomes and available observations. Use `Retention::Targets` for requested values, `Retention::Selected(ids)` for additional observed intermediates, or `Retention::All` for all demanded values. A value type needs a schema to be portable. Derive `graphwright::Value` with `#[graph(schema = "my-value@1")]` to give it one. An absent payload or observation is represented as unavailable evidence. `write_json_new` atomically publishes a new file and refuses to replace an existing baseline.

After loading the original model and an explicitly chosen baseline, call `engine.rerun::<Model>(&saved, &baseline, RerunOptions::default())`. Pass a `MigrationRegistry` in the options when the saved schema needs an upgrade. `Rerun` returns the evaluated model artifact, its execution and any migration report. The execution records both the source and evaluated model revisions, changed migrated parameters and configuration changes. Store the new artifact and archive under their own identities.

Use `baseline.compare_run(rerun.execution.archive(), RunComparison::default())`. It checks that both runs reference the same original revision and compares their selected outputs by stable identity. Explicit one-to-one mappings can align renamed or moved nodes. Missing, incompatible, failed, unavailable and unrecorded targets have separate statuses. Changed outputs lead to the earliest observed differences along recorded dependencies, with evidence gaps called out separately. The baseline remains usable after cache eviction and process restart. [Executable recording and comparison example](examples/saved_models.rs)

By default primitives are compared exactly and domain values by their canonical JSON representation. In `RunComparison`, pass `Comparators` to compare a type your own way, or configure finite, nonnegative absolute and relative tolerances for floats. Finite floats match tolerance if their absolute difference is within the absolute threshold or their difference divided by the greater magnitude is within the relative threshold. NaNs compare equal to NaNs, infinities compare equal only with the same sign, and signed zeros compare equal. Tolerance matches have a separate status and retain both raw values. A unit or type change needs a distinct schema and is incompatible without an explicit application-level conversion.

A rerun uses current code and its resource bindings. The archive labels this mode `Live` and records observations and their provenance when available. Exact historical replay also requires the historical implementation and the recorded or retrievable external observations. Version labels, refresh tokens and hashes alone cannot recreate missing values.

## Evaluate a corpus of saved models

Generate a corpus and compare it with the current model in separate processes.

```console
cargo run --locked --example saved_models -- seed /tmp/ledger-corpus 10
cargo run --locked --example saved_models -- check /tmp/ledger-corpus 4 0 0
```

The checker bounds concurrent model loads and evaluations, writes immutable candidate runs, and emits deterministic JSON Lines ordered by model key. It reports each model revision, baseline run, target differences and migration diagnostics, then counts unchanged, changed, incomparable and failed models using `Report::verdict`. Pass absolute and relative tolerances after the worker count. Append target paths to override the baseline's default selection. The generated corpus includes a changed calculation, a missing baseline, a rejected migration and a failed external observation. [Reference measurements and API migration notes](docs/reference.md)

## Inject external data and refresh it explicitly

Use an ordinary `node` or `try node` and inject a typed resource through `ExecutionContext`. Declare model inputs to the operation as dependencies. Build a separate resource binding for each tenant or incompatible environment. A binding's backend and visibility semantics must stay fixed for its lifetime. Changes in live data become visible via a dependency change, an explicit `tx.invalidate(node)` or reevaluation after eviction. Keep irreversible external writes outside evaluation.

The engine's bounded cache partitions entries by model lineage and evicts the least recently used results first. Results used by the evaluation that fills the cache are never evicted by it. Its key includes stable node identity, the operation signature and bindings, observed dependency versions, the conditional branch, execution settings, resource binding identity and the invalidation generation. Revisions can share compatible results when those keys still match. Independent standalone executions can duplicate work on a simultaneous miss. Interactive requests share compatible in-flight work within their active evaluation scope. [Cache and observation contract](docs/reference.md#cache-and-observations)

Mark a node `#[graph(cutoff = true)]`, or call `GraphBuilder::cutoff`, to stop a change that recomputes to an equal value. The node still runs, but it keeps the version of the earlier value and its consumers are reused. The record's `unchanged_from` names the execution that first produced that version. This suits clamps, roundings, lookups and refreshed external data. It needs `PartialEq`, and equal values must be interchangeable for every consumer.

Use `Engine::with_workers` to run independent operations of one evaluation on several threads. Results and evidence match a sequential run. It pays off when operations take tens of microseconds or more. Prefer `Engine::sweep` for many cases of a cheap model.

## Compose modules and test the model

Use modules for namespaces, typed ports, reusable instances and ordered keyed collections. A stable key preserves a declaration's identity when its display name changes. Use `try node` for fallible operations and `match` for a lazy conditional dependency. [Module composition, structural changes and persistence](docs/advanced.md)

Use normal Rust assertions to test pure functions, graph wiring, scenario outputs, reuse and persistence. The [testing guide](docs/testing.md) includes an executable example and maps the regression suites to the behavior they check. Other examples cover portfolio cash flow, keyed reserve rollforwards and the interactive solar lab.
