# Advanced Graphwright workflows

### Author a native application

Define domain constraints in constructors and deserializers. For a Serde-backed immutable value, derive `graphwright::PersistedValue`, give it a stable `#[graph(schema = "my-value@1")]` identity, and put `register MyValue;` in the root `module!` body. A root can declare its persistent configuration schema with `#[graph(config_schema = "my-model-config@1")]`. Graphwright uses declaration names for default labels and Rust doc comments for descriptions. Use `#[graph(label = "…")]` to override a label.

Construct a host once with `Host::<Model>::configured(engine, Config::default)` and render with `host.show(ui, |gw| { … })`. Use `gw.horizontal(|gw| { … })`, `gw.scroll_area(area, |gw| { … })` and the other native layout adapters to compose bindings from one captured view. The adapters accept egui builders and return native response types. Use `gw.ui` for direct widget access, `with_ui` for any other native container and `each` for stable collection traversal.

- Use `gw.edit_param(handle)` or `gw.edit_params((first, second))` for default editors. Use `graphwright_egui::text_editors!(MyValue, domain::OtherValue);` to opt domain types with `Display` and `FromStr` into text editing. Use `gw.param_editor(handle).text()` for a single text editor, `DefaultEditor` for a reusable custom editor, or `gw.param_editor(handle).edit(|ui, binding| { … })` for a custom widget. Give repeated editors in the same scope distinct `placement` values.
- Use `gw.show_result(node)` or `gw.result_widget(node).show_formatted(display)` to request and display a result. `with_last_known()` lets a widget display a visibly marked previous result when a current value is unavailable. Use `gw.show_when_ready((node, param), |ui, (value, input)| { … })` for custom content that needs several current values from one view. For manual integration, `View::result` reads captured state and `Frame::request_result` also records demand for the frame.
- Use `gw.param_editor(handle).select_from(choices, id, label)` to read verified choices from a node. Use `gw.stage_commands(...)` and `Binding::stage_write` to queue changes for the host to commit after rendering. `Commands::invalidate` makes a node eligible for fresh evaluation on demand. Use a `Projection` with `refresh_button` to invalidate a set of targets or with `retry_button` to retry failed targets in the captured view. A frame that changes the view token drops captured retries and collects fresh demand on the next render.
- Use `KeyedList` for ordered configuration with persistent keys. Bind `ConfigCollection` with read and write accessors that select the same list. Call `collection.with_standard_controls("Add group", name_for_key, new_group).show(gw, render_entry)` for standard add, remove, and reorder controls. Use the editor's `add_button` and `show_entries` to place the add button in a separate heading.
- Use `EditableCollection::for_each_entry` or `with_entry(gw, key, render)` for custom content in a stable entry scope. The callback receives `EntryActions` for structural edits. Use `actions.reorder_on_focus(gw, response.as_ref())` to add Alt+Up and Alt+Down to a specific editor. Generic actions check keys, names, and order against the captured and candidate graphs. Use domain commands when the compiled collection has a different membership or order from its configuration list.
- For tabs, read ordered names and stable keys with `ModuleCollection::entries(graph)`. The application owns selection and fallback. Pass the selected key to `CollectionEditor::show_entry(gw, key, render)` to render its standard heading, controls, and custom content.

See the [minimal example](../apps/graphwright-demo/examples/minimal.rs) and the [Phase 2 implementation report](ui-boilerplate-phase-2.md).

## Reconfigure a scenario

```rust
use graphwright::{Engine, Result, module};

fn double(value: &f64) -> f64 { value * 2.0 }
fn sum(values: &[&f64]) -> f64 { values.iter().map(|value| **value).sum() }

module! {
    Group(config initial: f64) {
        pub param people: f64 = initial;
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

The structural edit preserves group A's committed parameter and its compatible demand result. Acquire fresh handles from the candidate's typed interface. The initialization closure can stage edits using those handles. Returning an error leaves the base scenario intact.

### Domain checks

For a rule across independently editable parameters, read the staged values with `tx.get` inside an `Engine::edit` or `Engine::reconfigure` closure. Returning an error rejects the whole candidate. Check configuration invariants during Rust model construction. Use a `try node` when a condition should fail a computation and leave independent results available.

Graphwright checks handle ownership, topology, schema compatibility and transaction preconditions. Use `Scenario::check_complete` to require a committed value for every parameter.

`Engine::sweep` runs independent value branches with a caller-selected worker limit. It returns cases in the supplied order and reports editing or request errors on the affected cases.

Use `@ "stable-key"` before a declaration's type or body to preserve its identity across renames. A collection key expression can return `CollectionKey::named(key, name)` to give an instance a separate readable name. Operations receive scalar references, ordered wildcards as `&[&T]`, and `keyed(...)` wildcards as `&[(&str, &T)]`. Use `groups[key].demand` to select a member during compilation. Declare aliases as `pub alias name: T = target;`.

A template can declare `#[graph(definition = "model@1")]` to keep its persisted definition identity independent of its Rust name and module path.

## Wire external resources

A `param` owns one writable slot per module instance. A module argument or alias
references a canonical value and exposes a read-only `Node<T>`. The same
receiving module can use a parameter, a `const` or a computed value. Use
`param.node()` when you need an explicit read-only handle.

Use an ordinary `node` or `try node` to acquire external data. In `module!`,
`#[graph(resource = Reader)]` borrows a typed reader from the engine's
`ExecutionContext` and passes it as the operation's first argument. The
remaining arguments declare the node's graph dependencies. The workforce demo
uses this for its department directory.

The typed builder can also capture a reader when wiring an operation. This
example registers a file read whose filename is a declared graph dependency.

```rust
use graphwright::{Engine, ExecutionContext, GraphBuilder, Node, Result, Value};
use std::path::PathBuf;

struct Reader(PathBuf);

struct Dataset(String);
impl Value for Dataset {}

fn wire_reader(
    builder: &mut GraphBuilder,
    dataset: Node<Dataset>,
    name: Node<String>,
) -> Result<()> {
    let reader = builder.context().resource::<Reader>()?;
    builder.operation_binding(dataset, "Reader::read@1")?;
    builder.try_define_error(dataset, (name,), move |name: &String| {
        std::fs::read_to_string(reader.0.join(name)).map(Dataset)
    })
}

let context = ExecutionContext::new().with_resource(Reader("datasets".into()), "files@1")?;
let engine = Engine::with_context(context);
# Ok::<(), graphwright::Error>(())
```

Creating, restoring and editing a scenario binds resources without evaluating
operations. A demand can reuse an earlier observation. When the application
requires a new observation, call `tx.invalidate(dataset)` in `Engine::edit`
or `Engine::reconfigure`. Use `tx.invalidate_id(&id)` for a canonical node
found through inspection. The next demand in the resulting scenario runs the
node again and consumers use its new value version. Previous scenarios and
retained executions keep their own history. A new execution after cache
eviction may observe changed external data.

`try_define_error` and `try_define_error_report` record ordinary Rust error
messages and their source chains. `try_define` and `try_define_report` retain
the original typed error for `Execution::error` when it implements `Value`.

## Persistence, evidence and build identity

Portable scenario artifacts can be restored when their model, configuration and value schemas are compatible. Older manifests and snapshots can still be read as evidence, with retired validation metadata ignored. Models that never declared a validator keep their graph fingerprint. Reopening a live checkpoint whose graph recorded validators requires the earlier build.

- `Graph::description`, `upstream`, and `downstream` expose potential dependencies. `Execution::record` exposes actual dependencies, provenance, outcomes, and diagnostics. Evaluations retain target values by default. `run_all` retains all values, and `Retention::Evidence` keeps outcome records without value contents.
- `Execution::compare` aligns canonical nodes within a lineage. `compare_with` can explicitly align stable keys across lineages of the same model definition. The report includes source changes, per-execution divergence frontiers, and missing evidence. Evidence without a recorded lineage requires explicit alignment. Register a typed comparator for a domain value with `GraphBuilder::register_comparator`. For saved domain values, use `Snapshot::compare_using` with a graph that has the matching codecs and comparators. Standalone snapshot and CLI comparisons use the built-in comparators and show unavailable results for custom types.
- `Engine::save` writes format 2 model state with structural configuration, owned parameters, and persistent identities and schemas. Use `persistence::write_json_atomic` for file replacement and `Engine::restore` for cold, strict restoration. `ScenarioArtifact::import_v1` extracts state and identities from historical format 1 model saves. Use `MigrationRegistry` with `Engine::upgrade` for explicit schema changes. The default configuration codec rejects non-finite floats and present options encoded as JSON null. Use paired `ModelDefinition` configuration codecs with a versioned schema for additional representations.
- `Scenario::manifest` records schemas, defaults and topology for review. `Scenario::readiness` reports known and possible missing parameters without running computations. `Scenario::check_complete` checks all parameter slots for workflows that require finalized state.
- Use `Execution::archive` to encode pinned results and typed error details for export. `Execution::evidence` and `Execution::record` expose outcomes and provenance without encoding, and `Execution::get` reads pinned values independently of the cache. `Snapshot::archived_value` checks the value fingerprint and schema. Live history archives by default, and `PendingRun::retain_archive(false)` records evidence without encoding the retained values.
- Domain value types implement `Value` to opt in to semantic immutability. Common primitives and containers implement it already. Use `GraphBuilder::register_schema` for a stable schema without a codec, `register` for a Serde codec, or `register_codec` for a custom encoding. Decode domain values through their validated constructors. Computed values and reconstructible constants can participate without serialization support.
- Declare model-controlled operation settings as dependencies or recorded operation configuration. Version an operation through `#[graph(implementation = "operation@2")]` or builder options. Function pointers and captured callables default to reuse within their compiled graph. Use `operation_binding` to identify a callable across compilations and `operation_configuration` for any captured settings outside the recorded resource context.
- `GraphBuilder::build_version` sets a release label. Supply a transitive build identity through `GraphBuilder::build_identity` or the compile-time `GRAPHWRIGHT_BUILD_IDENTITY` variable for macro roots. The release process is responsible for covering the model, dependencies, toolchain, target, features, and options relevant to analysis. Strict restore reports build compatibility separately from recoverable state. `RestorePolicy::HistoricalImplementation` requires matching build identities. A rerun can make a new observation. Historical retrieval uses the recorded execution and the values it retained.

### Stable keys across branches

Allocate a dynamic key once per logical entity in the authoritative application
configuration. Use that key in every branch that models the same entity.
Independent writers must coordinate allocation across the entire lineage, for
example through a shared registry or disjoint writer namespaces. Comparison
aligns equal persistent IDs within a lineage. A tombstone records removal in a
scenario and its descendants. Siblings forked before the removal have their own
history. Use `Migration::restore_module` or `MigrationDraft::restore_module` for
a deliberate restoration on a branch that carries the tombstone.

### Payload memory estimates

`Engine::memory_usage` and `LiveHistory::memory_usage` report the current cache
and pending or running requests. `Execution::memory_usage` reports pinned
results, typed errors, and graph constants and defaults. `Snapshot::memory_usage`
reports inline archived value and error payloads in compact JSON bytes. A new
observation of one cache key can coexist with older values pinned by an active
request or a retained execution.

Typed estimates sum the inline size and any heap estimate registered with
`GraphBuilder::register_size_estimator`. Shared outer value allocations count
once within each report, while the reference count reflects each owner or
request's captured slots. The cache, active request, and retained execution
reports can count the same allocation independently. Heap shared inside
distinct values can also overlap. Estimates exclude graph and record metadata,
container and allocator overhead, resource closures, and heap without an estimator.
Measurements taken during concurrent work can reflect different instants.

