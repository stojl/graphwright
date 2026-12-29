# Advanced Graphwright workflows

### Author a native application

Define domain constraints in constructors and deserializers. For a Serde-backed immutable value, derive `graphwright::Value` and give it a stable `#[graph(schema = "my-value@1")]` identity. The type carries its own codec, so nothing is registered on a graph, and the standard containers persist it too. Parameters need a type with a schema, and `Engine::create` rejects one without. Computed values can omit it if you do not archive them. For a generic type or a custom encoding, implement `Value::codec` and return `Codec::serde(schema)` or `Codec::new(schema, encode, decode)`. A root can declare its persistent configuration schema with `#[graph(config_schema = "my-model-config@1")]`. Graphwright uses declaration names for default labels and Rust doc comments for descriptions. Use `#[graph(label = "…")]` to override a label.

Construct a host once with `Host::<Model>::configured(engine, Config::default).build(ctx)`, or `Host::<Model>::with_defaults(ctx)` for a default configuration on a new engine. Render with `host.show(ui, |ui, gw| { … })`. The `gw` handle is a shared reference to one captured view. Its controls take the `Ui` to draw in, so use them inside ordinary egui containers such as `ui.horizontal(|ui| { … })`. Use `gw.each(ui, &collection, |ui, entry| { … })` for stable collection traversal.

- Choose an editor where you use it: `gw.text(ui, handle)` for any type with `Display` and `FromStr`, `gw.checkbox(ui, handle)` or `gw.select(ui, handle, &choices)`. Use `gw.editor(handle)` to set a label or placement first, and for `text_list`, `select_from` and `select_optional_from`. Finish with `show(ui, |ui, binding| { … })` for a custom widget. Give repeated editors in the same scope distinct `placement` values.
- Use `gw.show_result(ui, node)` or `gw.result_widget(node).show_formatted(ui, display)` to request and display a result. `with_last_known()` lets a widget display a visibly marked previous result when a current value is unavailable. Use `gw.show_when_ready(ui, (node, param), |ui, (value, input)| { … })` for custom content that needs several current values from one view. For manual integration, `View::result` reads captured state and `ModelUi::request_result` also records demand for the frame.
- Use `gw.editor(handle).select_from(ui, choices, id, label)` to read verified choices from a node. Use `gw.commands()` and `Binding::stage_write` to queue changes for the host to commit after rendering. `gw.commands()` returns a guard, so use it for one statement and release it before rendering another control. `Commands::invalidate` makes a node eligible for fresh evaluation on demand. Use a `Projection` with `refresh_button` to invalidate a set of targets or with `retry_button` to retry failed targets in the captured view. A frame that changes the view token drops captured retries and collects fresh demand on the next render.
- Use `KeyedList` for ordered configuration with persistent keys. Bind `ConfigCollection` with read and write accessors that select the same list. Call `collection.with_standard_controls("Add group", name_for_key, new_group).show(ui, render_entry)` for standard add, remove, and reorder controls. Use the editor's `add_button` and `show_entries` to place the add button in a separate heading.
- Use `EditableCollection::for_each_entry` or `with_entry(ui, key, render)` for custom content in a stable entry scope. The callback receives `EntryActions` for structural edits. Use `actions.reorder_on_focus(ui, response.as_ref())` to add Alt+Up and Alt+Down to a specific editor. Generic actions check keys, names, and order against the captured and candidate graphs. Use domain commands when the compiled collection has a different membership or order from its configuration list.
- For tabs, read ordered names and stable keys with `ModuleCollection::entries(graph)`. The application owns selection and fallback. Pass the selected key to `CollectionEditor::show_entry(ui, key, render)` to render its standard heading, controls, and custom content.

See the [minimal example](../apps/graphwright-demo/examples/minimal.rs) and the [workforce app](../apps/graphwright-demo/src/main.rs).

## Published values

A module's `publish { ... }` block declares an ordered list of read-only references. Targets are resolved to canonical nodes after port binding. Repeated references and aliases to the same value share the first position. Use a collection wildcard to include its current members in declaration order. Reacquire targets from the new model after structural edits. Studio's **Results** tab shows every module's own list, starting with the outermost module that publishes anything. It shows a collection as one table whether its members are modules or entries of a published map. The columns are what all members publish under the same key, label and type. A row opens to the rest, such as the fields of one variant. Evaluate with `scenario.all_published()` to save every module's results, since the root's list does not include them. Studio compares published values between runs even if their types have no schema. The CLI's `diff` and `Snapshot::compare` need one.

The shape of a published result is available from the graph without running domain code. A value used directly as a node must implement `Value`. Only its published fields need to implement `Publish`. A field can itself be a complex type without implementing `Value` or Serde. Use a custom `Publish` implementation for a presentation computed from a borrowed domain value. Make the static shape and returned value agree. They should describe a finite tree.

| Type | Published shape | Selection |
|---|---|---|
| Numbers, booleans, strings and single-field tuple structs | Scalar or the wrapped shape | Read directly |
| Named struct | Record of fields marked `#[publish]` | `Segment::Field(key)` |
| Enum | Union of the declared variants | `Discriminant` for the stable variant key, `Variant(key)` for the payload |
| `Option<T>` | Optional | An absent item yields `Empty` |
| `Vec<T>`, arrays and shared slices | Series | `Index(i)` or `Each` |
| `BTreeMap<K, T>`, `HashMap<K, T>` and `KeyedList<T>` | Collection | `Key(key)` or `Each` |

```rust
use graphwright::{Publish, PublishKey};

#[derive(PublishKey, Eq, PartialEq, Ord, PartialOrd)]
struct CoverageId(String);

#[derive(Publish)]
struct Cashflow {
    #[publish(key = "net", label = "Net cash flow")]
    amount: i64,
}

#[derive(Publish)]
enum Terms {
    #[publish(key = "life", label = "Life insurance")]
    Life { #[publish] insured: i64 },
    Disability { #[publish] waiting_period: u32 },
    Unknown,
}
```

Field and variant names supply default keys and labels. Set `key` to preserve an identity across Rust renames. Only named fields marked for publication are included. Single-field tuple structs and single-payload enum variants delegate to the wrapped type. An inactive variant yields `NotApplicable`, preserving alignment with other series. A missing key or an out-of-range index returns an error.

A `PublishKey` encodes a key as a stable nonempty string. Built-ins include strings, integers, UUIDs and pairs of supported keys. Derive it for a single-field key type or implement it for a domain key. Keys must be unique within the collection. A projection error is recorded separately from computational failure. A `BTreeMap` uses its map order, a `HashMap` sorts by encoded key and a `KeyedList` retains its configured order.

Save a table column as a `PublishedPath` containing a stable `NodeId` and typed segments. `Each` projects the remaining path over a series or collection and keeps the positions or keys. Use `column.shape(graph.description())` to validate it even when a collection is empty. `column.targets(graph)` requests its source and `column.read(&run)` selects the data. A series index identifies a position. Save a collection key to follow an entity across reordering.

In a session, call `demand.request_published(id)` and `view.published_result(id)` to use the normal scheduler and per-result status. In egui, `gw.request_published(id)` does both. Put `gw.show_published(ui, module.module_id())` inside a collapsing panel to request only the open module's results. Typed and published readers share work and history.

`Execution::archive` saves the presentation in `NodeRecord::published` for retained published nodes. `column.archived(&snapshot)` reads this presentation without loading domain code. `Retention::Evidence` and `Snapshot::evidence_only` omit it. Publication controls discoverability. The full audit archive can contain other data, including the complete domain encoding when available. Choose the specific published data to share when building an external report.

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

### Structural collections

Every structural collection addresses its members by unique, nonempty keys. Use `groups[key].demand` when wiring a model and `groups.get(key)?.demand` in Rust. Keep the key stable across edits. A row number changes when the user moves a group, so use a domain identifier or a key allocated once and stored in configuration. A collection key expression can return `CollectionKey::named(key, name)` to give an instance a separate readable name.

With `GraphBuilder`, pass `(key, interface)` pairs to `collection_interfaces` using the same keys supplied to `builder.module`. Pairs can arrive in any order. Each declared member needs exactly one interface. See the [reserve rollforward](../examples/reserve_rollforward.rs).

Iteration and wildcard projections follow declaration order. Operations receive `groups[*].demand` as `&[&T]` and `keyed(groups[*].demand)` as `&[(&str, &T)]`. Both projections preserve member keys in the graph. The `keyed` wrapper makes those keys available to the operation.

### Declaration identity

Use `@ "stable-key"` before a declaration's type or body to preserve its identity across renames. Declare aliases as `pub alias name: T = target;`.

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

### Edit parameters without their types

A tool that works for any model finds parameters in `graph.description()` and
has no typed handles for them. `scenario.get_json(&id)` reads a parameter, and
`tx.set_json(&id, &value)`, `tx.clear_id(&id)` and `tx.reset_id(&id)` change it.
The codec of the parameter's type decodes the value and enforces what is valid.

A field that the type does not know is an error, also if Serde would ignore it.
This includes a field given by a `#[serde(alias)]`, since the encoded value
does not contain it. These methods reach private parameters too. A tool that
respects module privacy checks `NodeDescription::public` first.

`define`, `try_define` and `try_define_error` accept an operation that returns
its value or a `Computed<T>` with diagnostics. `try_define_error` records an
ordinary Rust error's message and source chain. `try_define` retains the
original typed error for `Execution::error` when it implements `Value`.

## Persistence, evidence and build identity

Portable scenario artifacts can be restored when their model, configuration and value schemas are compatible. Older manifests and snapshots can still be read as evidence, with retired validation metadata ignored. Models that never declared a validator keep their graph fingerprint.

- `Graph::description`, `upstream`, and `downstream` expose potential dependencies. `Execution::record` exposes actual dependencies, provenance, outcomes, and diagnostics. Evaluations retain target values by default. `run_all` retains all values, and `Retention::Evidence` keeps outcome records without value contents.
- `Execution::compare` aligns canonical nodes within a lineage. `compare_with` takes a `Comparison` that can explicitly align stable keys across lineages of the same model definition. The report includes source changes, per-execution divergence frontiers, and missing evidence. Evidence without a recorded lineage requires explicit alignment. To compare a domain type your own way, pass `Comparators::new().with(|before: &T, after: &T| …)` in the `Comparison`. It works for live executions and for saved values, which are matched by schema. Other domain types are equal when their encodings are, as in the CLI. `Report::verdict` summarizes a comparison as unchanged, changed, incomparable or failed.
- `Engine::save` writes format 2 model state with structural configuration, owned parameters, and persistent identities and schemas. Use `persistence::write_json_atomic` for file replacement, `read_json` to load a file, and `Engine::restore` for cold, strict restoration. Use `MigrationRegistry` with `Engine::upgrade` for explicit schema changes. The workforce app's tests include a [migration of configuration, module state and value schemas](../apps/graphwright-demo/src/tests/migration.rs). The default configuration codec rejects non-finite floats and present options encoded as JSON null. Use paired `ModelDefinition` configuration codecs with a versioned schema for additional representations.
- `Scenario::manifest` records schemas, defaults and topology for review. `Scenario::readiness` reports known and possible missing parameters without running computations. `Scenario::check_complete` checks all parameter slots for workflows that require finalized state.
- Use `Execution::archive` to encode pinned results and typed error details for export. `Execution::evidence` and `Execution::record` expose outcomes and provenance without encoding, and `Execution::get` reads pinned values independently of the cache. `Snapshot::archived_value` checks the value fingerprint and schema.
- Domain value types implement `Value` to opt in to semantic immutability. Common primitives and containers implement it already. `Value::codec` gives a type its schema and encoding, and the derive supplies a Serde one. Two types in one graph cannot share a schema. Decode domain values through their validated constructors. Computed values and reconstructible constants can participate without serialization support.
- Declare model-controlled operation settings as dependencies or recorded operation configuration. Version an operation through `#[graph(implementation = "operation@2")]` or builder options. Function pointers and captured callables default to reuse within their compiled graph. Use `operation_binding` to identify a callable across compilations and `operation_configuration` for any captured settings outside the recorded resource context.
- `GraphBuilder::build_version` sets a release label. Supply a transitive build identity through `GraphBuilder::build_identity` or the compile-time `GRAPHWRIGHT_BUILD_IDENTITY` variable for macro roots. The release process is responsible for covering the model, dependencies, toolchain, target, features, and options relevant to analysis. Strict restore reports build compatibility separately from recoverable state. `RestorePolicy::HistoricalImplementation` requires matching build identities. A rerun can make a new observation. Historical retrieval uses the recorded execution and the values it retained.

### Upgrading saved models

A saved model contains its parameters, so it needs a migration when they change.
Saved runs are only read, and `diff` and Studio compare them without one.
Raise `model_schema_version` and register what the change means for older models:

| Change | Step in `MigrationRegistry::register` |
| --- | --- |
| A value has a new type or unit | `draft.convert("percent", "rate", \|percent: f64\| percent / 100.0)` |
| Values belong together and some pairs are invalid | `draft.try_convert(["low", "high"], "rates", Rates::new)` |
| A value has a new key | `draft.rename("rate", "interest")` |
| A new parameter's default is right for older models | `draft.accept_default("fee")` |
| Only the model's owner can answer a new parameter | `draft.leave_missing::<f64>("fee")` |

These steps find parameters of the root module by key. That is the parameter's
name, unless it has a key of its own. To rename a parameter without a migration,
keep the old key: `pub param interest @ "rate": f64`. Use `register_module`
for the same steps in every instance of an inner module. A conversion checks the
saved type, and its result is missing if a value it needs is. The upgraded model
records which parameters were kept, converted or given a default.

A migration describes the past. Give it a copy of any type or rule which has
changed since, so that it does not change meaning with the current model. If the
old rule still applies to old contracts, keep both rules in the model instead.

#### Check an upgrade first

Save a model with `Engine::save_with_results(&scenario, &run)` to keep the
requested results of a run you already have. This is optional. `Engine::save`
leaves them out, and opening a model ignores them.

In an application, `Commands::save_with_results` keeps everything the model
publishes, and `file_controls` offers it with a checkbox if there is anything.
The model is saved at once. Results which nobody has looked at yet are then
calculated in the background and added to the file.

`Engine::check_upgrade` then upgrades a saved model, calculates those results
again and compares them. The saved model is not modified. Collect the checks of
all your models in `UpgradeChecks`, which displays what needs attention:

```console
$ cargo run --example upgrade_check
5 saved models

Failed: 1
  dora: cannot convert to rates: the lower rate -0.01 is negative

Changed: 1
  carl: price 65.0 → 70.0 (+7.69%)

Not compared: 1
  erik: no earlier results

Unchanged: 2
```

Results have to be saved before the model changes. For a model saved without
them, open it with the older code and save it again. A complete run from
`Engine::record_run` works too. A result which already failed before the upgrade
is not counted against it. A change of unit can round differently, so give such
a check a `FloatTolerance`.

### Stable keys across branches

Allocate a dynamic key once per logical entity in the authoritative application
configuration. Use that key in every branch that models the same entity.
Independent writers must coordinate allocation across the entire lineage, for
example through a shared registry or disjoint writer namespaces. Comparison
aligns equal persistent IDs within a lineage. A tombstone records removal in a
scenario and its descendants. Siblings forked before the removal have their own
history. Use `Migration::restore_module` or `MigrationDraft::restore_module` for
a deliberate restoration on a branch that carries the tombstone.
