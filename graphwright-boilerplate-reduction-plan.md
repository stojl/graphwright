# Graphwright: authoring and boilerplate reduction

**Engineering specification · proposal v1 · 6 December 2026**

## 1. Objective

Make Graphwright applications as straightforward to author as Param/Panel applications, without weakening Graphwright's typed computational graph, immutable scenarios, stable identities, persistence, incremental validity, or execution provenance.

The workforce demo is the reference application. Its functionality and visual behavior must be retained. The goal is to remove application-specific infrastructure, not simply shorten Rust syntax, move code into another application file, or create a second UI framework.

An application author should define:

- Domain types and ordinary Rust operations.
- A declarative model, including its structural configuration.
- Presentation and domain-specific commands.

Graphwright should take responsibility for the coordination required to execute and interact with that model. Egui remains responsible for layout, widgets and rendering.

### Non-negotiable design decision: validation belongs to types

Graphwright understands computational structure, not the meaning or admissibility of domain values. Do not introduce `#[graph(range = ...)]`, a constraint DSL, a validation registry, generated domain validation rules, or type-specific domain semantics in the engine.

A headcount with a permitted range is a `Headcount`, not a `u32` accompanied by Graphwright validation metadata. A company code is a `CompanyId` whose constructors and deserializer enforce its invariants. Domain types may expose bounds or other information to their own editor implementations, but Graphwright must not interpret those bounds as model constraints.

Distinguish domain validation from infrastructure checks: the engine must still enforce handle compatibility, type identity, required inputs, structural integrity, acyclicity, transaction preconditions, and artifact compatibility. These are framework correctness conditions, not domain validation.

Existing `validate` declarations and APIs are not required for the new demo. Their deprecation/removal from the core is a separate compatibility decision, not a prerequisite for this ergonomics work. Where an invariant spans several inputs, represent the jointly constrained values as a domain type when appropriate, or enforce it in a domain command or fallible computational operation. Do not silently assume independent valid values imply a valid combination. Do not add a generic validation subsystem to address this.

## 2. Source baseline and scope

This proposal follows a static inspection of the repository's `main` branch on 6 December 2026, including:

- [Demo UI: main.rs](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/main.rs) — 319 physical lines; retrieved blob `206be666700208cb561dd569164f1a8da1585e11`.
- [Demo model: model.rs](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/model.rs) — 475 lines, approximately 350 before tests; retrieved blob `d8da4ffdd18f99c139745b25866e1bea1eebd14a`.
- [Egui host](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/host.rs), [frame](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/lib.rs), [binding](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/binding.rs), [presentation](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/presentation.rs).
- [Session commands](https://github.com/stojl/graphwright/blob/main/crates/graphwright-session/src/command.rs), [demand and validity](https://github.com/stojl/graphwright/blob/main/crates/graphwright-session/src/demand.rs).
- [Macro implementation](https://github.com/stojl/graphwright/blob/main/graphwright-macros/src/lib.rs), [collection and graph types](https://github.com/stojl/graphwright/blob/main/src/graph.rs), [value types](https://github.com/stojl/graphwright/blob/main/src/value.rs), [README](https://github.com/stojl/graphwright/blob/main/README.md).
- [Existing UI implementation outline](https://github.com/stojl/graphwright/blob/main/docs/ui-v2-implementation-outline.md).

The branch is mutable; record the exact starting commit when implementation begins. The demo has not been compiled or run for this review. All new APIs in this document are proposed, not claims about existing functionality.

### Preserve what already works

`Host` already handles captured views, end-of-pass submission and discarded egui passes. `Frame` already collects demand, edits and retries; `Binding` owns editor-local drafts and occurrence-based conflict handling. `View::history` already uses `ReuseVerifier` to preserve verified results across revisions. Do not replace these components with a parallel implementation. The ergonomic API should delegate to them.

The current command implementation accepts at most one structural action and one file action per frame, and treats New/Open as exclusive of edits. Preserve these semantics initially; any change must be explicit, separately justified and tested.

### Where the remaining application code comes from

| Location | Current burden | Desired outcome |
|---|---|---|
| `model.rs` 17–74 | Root wrapper, `Deref`, manual `ModelDefinition`, codec registration | Root macro handles common registration |
| `model.rs` 76–134 | Domain checks and value boilerplate | Type-owned invariants, reusable opt-in derives/adapters |
| `model.rs` 185–353 | Key/name fields, searches, defaults, add/remove/reorder closures | Reusable keyed configuration operations, explicit source association |
| `main.rs` 39–60 | Engine/host construction and multiple render arguments | One high-level host entry point |
| `main.rs` 63–176 | File actions, notices, refresh/retry loops | Reusable optional controls and target operations |
| `main.rs` 179–301 | Separate configuration lookup, manual stable scopes, structural command wiring | Named module entries and scoped traversal; direct structural intents |
| `main.rs` 303–319 | Custom egui styling | Keep application-owned |

## 3. Learn from Param and Panel, not copy them

Param makes ordinary model declaration, introspection and binding concise. Panel offers automatic forms (`pn.Param`), individual widget binding (`from_param`), and arbitrary presentation functions (`pn.bind`). Graphwright should provide the same progression from convenience to customization, but use typed handles and coherent snapshots rather than mutable observable Python attributes.

Relevant documentation: [Param](https://param.holoviz.org/), [Panel parameter panes](https://panel.holoviz.org/reference/panes/Param.html), [Panel binding](https://panel.holoviz.org/how_to/interactivity/bind_function.html).

The analogy is about authoring effort, not identical runtime semantics. Graphwright should not adopt Param's validation system, implicit watcher-driven topology changes, or Python-style runtime reflection merely to achieve a similar surface API.

## 4. Target experience

A small application should eventually look like this (illustrative Rust):

```rust
module! {
    pub Model() {
        pub param headcount: Headcount = Headcount::default();
        pub param budget: Budget = Budget::default();
        pub node allocation: u64 = allocate(headcount, budget);
    }
}

fn main() -> graphwright_egui::Result<()> {
    graphwright_egui::run::<Model>("Workforce", (), |gw| {
        let model = gw.model();
        gw.param(model.headcount);
        gw.param(model.budget);
        gw.value(model.allocation);
    })
}
```

This is the desired default path, not a mandatory application architecture. Authors can retain the existing `Host`, `Frame`, `Engine` and native egui APIs where needed. Domain type editor/codec opt-ins are defined once outside the model, not repeated at every binding.

## 5. Work package A — domain types, root construction and metadata

### A1. Move value invariants into Rust types

Replace the demo's `valid_headcount`, `valid_budget` and `valid_company_code` declarations with domain types. Use private fields, checked constructors, `TryFrom`/`FromStr`, and validated deserialization. Do not derive a deserializer that bypasses the constructor.

Example, with normal Rust error plumbing omitted only for brevity:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Headcount(u32);

impl Headcount {
    pub fn new(value: u32) -> Result<Self, HeadcountError> {
        if (1..=10_000).contains(&value) {
            Ok(Self(value))
        } else {
            Err(HeadcountError(value))
        }
    }
    pub fn get(self) -> u32 { self.0 }
}

impl TryFrom<u32> for Headcount {
    type Error = HeadcountError;
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for Headcount {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = u32::deserialize(d)?;
        Self::new(raw).map_err(serde::de::Error::custom)
    }
}
```

`HeadcountError` implements `Display` and `Error`; provide `Default`, `Display` and `FromStr` using the same checked construction path. Apply the same approach to `Budget` and `CompanyId`. `DepartmentId` need not enforce membership in the currently acquired list: a saved selection can legitimately be unavailable. Its intrinsic invariants and the availability of current choices are different concerns.

Editor behavior: parsing or conversion failure leaves the committed value untouched, preserves the draft and displays the domain error. The engine is not responsible for interpreting the error or checking the numeric range.

### A2. Eliminate the root wrapper and handwritten codec setup

The macro already generates `ModelDefinition` when a module has no incoming graph dependencies. Extend that generation to accept an explicit configuration schema and explicit type registrations. Proposed syntax:

```rust
module! {
    #[graph(definition = "workforce-plan@1",
            config_schema = "workforce-plan-configuration@2")]
    pub Plan @ "plan"(config spec: Config) {
        register Headcount;
        register Budget;
        register CompanyId;
        register DepartmentId;
        // Existing declarations follow.
    }
}
```

Provide a small opt-in trait for persisted value types (name provisional, e.g. `PersistedValue`) carrying a stable schema and a registration method. An optional derive may implement the existing `Value` marker and a Serde-backed registration when explicitly requested. Do not implement `Value` for all `Send + Sync` types: semantic immutability remains an opt-in contract. Computed values do not need a codec. Preserve manual registration for custom codecs, comparators and estimators.

Implementation: update `graphwright-macros/src/lib.rs` and core value registration APIs; expand the registration statements before declaring the graph. Use the existing registry; preserve conflict diagnostics. An explicit schema ID must not silently become a Rust type name. Test root macros with and without configuration, registration collisions and the builder escape hatch.

### A3. Metadata without validation or UI coupling

Expose an optional human-readable label and Rust doc comments as introspection metadata for parameters and nodes. Default labels are derived from declaration names (`budget_per_employee` → `Budget per employee`), not persistent keys. Explicit labels can override that. Metadata is descriptive: no ranges, units, editor kind, widget width, theme or domain constraints in core declarations. Changing a label or description must not invalidate computational results or change identity. Audit whether existing graph metadata already provides sufficient names before adding fields.

### A4. Initialize values when constructing modules

Use the existing configuration-dependent default mechanism instead of creating a scenario and then editing it merely to populate initial values.

```rust
pub Group(budget: Budget, config spec: GroupConfig) {
    pub param headcount: Headcount = spec.initial_headcount;
    pub param department: DepartmentId = DepartmentId::default();
    pub node allocation: u64 = allocate(headcount, budget);
}
```

Initial demo groups receive eight in their configuration; newly added groups receive one. Reconfiguration preserves previously committed parameter values, regardless of changed default values. Keep explicit transaction initialization available for cases that cannot be described as construction defaults. Restore must use saved committed values, not defaults.

**Deliverable A:** remove `Plan(Workforce)`, `Deref`, handwritten root registration, demo `validate` rules and the extra initialization transaction. Report actual line changes; do not count moving domain type code as removed boilerplate.

## 6. Work package B — structural configuration and collections

### B1. Reusable ordered keyed configuration

Introduce an optional Serde-compatible `KeyedList<T>` (name provisional). It owns ordered entries with a persistent key, readable name and domain configuration payload. It is not a computational value or a second model. Existing arbitrary Rust configuration remains supported.

```rust
pub struct Entry<T> { /* private key, name, value */ }
pub struct KeyedList<T> { /* ordered unique entries */ }

// Intended operations:
list.insert(key, name, value)?;
let key = list.add(name, value)?; // allocate a new stable key
list.get(key)?;
list.get_mut(key)?;
list.remove(key)?;
list.move_by(key, -1)?;
list.rename(key, name)?;
list.iter();
```

Use the existing stable key semantics. Reject duplicate keys on construction/deserialization, preserve ordering and do not regenerate keys on restore. Allocate keys once per logical entity; random UUIDs are convenient for interactive additions but do not replace the lineage-wide coordination requirement for independent writers. A removed key must not be silently reused to resurrect an old identity; rely on the core's existing tombstone/restoration semantics. Return errors for missing keys and invalid moves. Support `CollectionKey::named` and a consuming iterator for use with the existing macro.

```rust
#[derive(Clone, Serialize, Deserialize)]
struct Config { companies: KeyedList<CompanyConfig> }
#[derive(Clone, Serialize, Deserialize)]
struct CompanyConfig {
    initial_code: CompanyId,
    groups: KeyedList<GroupConfig>,
}
#[derive(Clone, Serialize, Deserialize)]
struct GroupConfig { initial_headcount: Headcount }
```

### B2. Eliminate separate name lookups

Use `CollectionKey::named` when compiling company and group collections. Expose read-only entry metadata through `ModuleCollection` or the captured view, reusing existing graph metadata where possible. Proposed `entries()` iterator yields key, readable name, position, module identity and `&M`. Retain existing `iter() -> (&str, &M)` for compatibility. Avoid duplicating name storage unnecessarily.

```rust
pub module groups = for entry in spec.groups {
    entry.collection_key() => Group(budget, entry.into_value())
};
```

Names and ordering come from the same captured scenario as the module handles. Name edits are not identity edits. Remove `Config::company` and `CompanyConfig::group_name` lookups from UI rendering.

### B3. Simplify configuration-only commands immediately

Add `Commands::edit_config(f)` as a convenience delegating to the existing `configure(f, |_| Ok(()))`. Add a matching `Frame`/`ModelUi` facade. This change is useful even if the more ambitious collection editor is deferred. Do not add another transaction engine.

### B4. Explicit typed structural source association

Do not infer a writable configuration path from arbitrary module construction expressions. A collection may be filtered, generated, combined from multiple sources or read-only. Only collections with an explicitly provided writable source should expose structural actions.

Start with a typed accessor, defined once per editable collection shape. The following signatures are illustrative; prototype with Rust's lifetime and borrow checker before committing to the public shape:

```rust
fn company_groups<'a>(
    config: &'a mut Config,
    company_key: &str,
) -> graphwright::Result<&'a mut KeyedList<GroupConfig>> {
    Ok(&mut config.companies.get_mut(company_key)?.groups)
}

// Build a source descriptor from the stable parent key and accessor.
let source = ConfigCollection::new(company_entry.key(), company_groups);
let mut groups = gw.collection(&company.groups, source);
```

A source descriptor owns its stable key path and accessor; it must not capture borrowed graph handles in queued `'static` closures. The descriptor identifies the associated compiled collection in the captured view. The binding derives availability and order from that view, and stages configuration operations with the expected token. Verify that the source and compiled collection agree on keys/order before exposing generic editing; arbitrary derived collections use explicit domain commands instead. An accessor cannot prove all future mappings correct; document the one-to-one mapping contract and verify candidate structure where necessary. Keep core reconciliation responsible for preserved identities and values.

```rust
// From native egui button events:
groups.add("New group", GroupConfig::default());
groups.remove(group_key);
groups.move_by(group_key, -1);
```

Implement these operations using B3 and the existing candidate publication mechanism. Invalid/stale source, deleted member, rejected transaction or conflicting intent must produce a notice, not mutate the active scenario. Keep one structural action per frame initially. No generic automatic editing of arbitrary collections.

**Deliverable B:** remove handwritten lookup, removal and reorder helpers and repetitive command closures from the demo. Retain the domain-specific policy for what a new group is and what its default name/value should be. Structural accessor is declared once, not repeated per widget.

## 7. Work package C — one rendering context

Introduce `ModelUi` as a facade over the current `Host::render`, `View` and `Frame`, not an independent host. Suggested shape (internal lifetimes may differ):

```rust
pub struct ModelUi<'ui, 'view, M: ModelDefinition> {
    pub ui: &'ui mut egui::Ui,
    // Captured &'view View<M> and access to Frame.
}
```

`model()` returns a reference tied to the captured view lifetime rather than the mutable borrow of `ModelUi`. This matters when an author obtains a model reference and then calls mutable methods on the context. Prototype this before adding other convenience methods. Split immutable view access from mutable binding/command access internally if needed. No cloning the model graph on each widget render and no unsafe lifetime extension.

```rust
host.show(ui, |gw| {
    sidebar(gw, &directory, &mut path);
    plan(gw);
});
```

Expose native UI access and a scoped child-UI adapter for arbitrary egui containers, so ordinary `egui::Frame`, `ScrollArea`, `Grid`, plots and application-defined layout helpers remain usable. Do not implement a replacement layout vocabulary. For example:

```rust
gw.with_ui(|ui, render| {
    egui::ScrollArea::vertical().show(ui, |ui| render(ui));
}, |gw| plan_contents(gw));
```

The exact child adapter syntax is an implementation choice; require a compile-tested example for native nested containers and multiple Graphwright bindings. Prefer an API simpler than this sketch if it can be expressed safely.

Add scoped traversal over named collections:

```rust
gw.each(&model.companies, |gw, entry| {
    company_card(gw, entry);
});
```

`each` applies the existing stable module scope; identity includes model generation, persistent module/node identity and presentation placement. The position is never used as identity. Explicit placement remains available for repeated views of the same model element. Keep low-level `scope` and ordinary loops.

**Deliverable C:** eliminate separate `View`, `Frame` and config arguments in ordinary demo presentation functions. Preserve the current end-pass and discarded-pass semantics. Test nested native layouts, two placements of one parameter and reordering focused editors.

## 8. Work package D — composable binding and presentation

### D1. A type-directed default editor, with no domain logic in core

Implement an opt-in editor trait in `graphwright-egui`, e.g. `DefaultEditor`, or a small adapter trait with equivalent capabilities. Implement it for ordinary primitive types first. A domain type can delegate to an existing text adapter using `Display` and `FromStr`, or provide its own editor. Avoid blanket implementations that prevent specialized editors through coherence rules. Do not require all `Value` types to support a UI editor.

```rust
gw.param(group.headcount);
gw.param(company.code);
gw.value(group.allocation);
```

The default label comes from A3. Default computed display can require `Display` or an explicit presentation adapter. Text editing must delegate to the existing binding's draft/error/conflict machinery. Checkboxes and selectors stage typed values. Provide explicit commit policy options as needed, preserving Apply/Enter for the existing demo. Add a list editor for `Vec<String>` only after primitive/default paths work; it edits an entire owned parameter and stages a transaction, not in-place mutation of the committed value.

### D2. Explicit selection and custom editors

```rust
gw.bind(group.headcount).text().show();
gw.bind(group.department).select_from(departments).show();
gw.observe(group.allocation).format(|v| format!("${v}")).show();
gw.bind(group.headcount).edit(|ui, binding| {
    custom_headcount_editor(ui, binding);
});
```

Use the existing low-level `Binding` as the implementation primitive. It already stores draft, base occurrence, committed value, conflict status, apply/discard/reapply. A builder facade may delay obtaining the actual binding until `show()` to avoid borrowing the context unnecessarily. All APIs share the same identity and command machinery. Do not build a parallel editor-state store.

Dynamic choices use current, verified computed values. While choices are missing, pending or failed, show the saved selection and disable unavailable choices; do not silently assign the first option. A retired selection remains visible and receives an availability indication, not a domain-validation failure. The selector may support static choices through the same editor abstraction.

Custom editors get the native UI and a typed binding; errors from parsing or domain construction can be presented through the binding. Do not require custom widgets to manually create scenario transactions, check tokens, or request repaints.

### D3. Generalize reactive presentation instead of adding `content3`, `content4`, ...

Replace arity-specific public conveniences with a sealed typed input abstraction for a single `Node<T>`/`Param<T>` and tuples of supported handles. Start with tuple arities 1–4 (expand only when justified). Keep `content2` as a compatibility adapter if necessary.

```rust
gw.show(model.cashflows, |ui, cashflows| {
    render_plot(ui, cashflows);
});
gw.show((model.cashflows, model.liability, model.discount_rate),
    |ui, (cashflows, liability, rate)| {
        render_summary(ui, cashflows, liability, rate);
    });
```

Collect demand for each node, resolve all current values from one captured view, and invoke the presentation only when required inputs are available. Reading a parameter uses the captured committed value; it is not an acquisition. Provide a standard pending/failed presentation and explicit customization of placeholder/layout behavior. Historical content is opt-in and must be clearly marked; do not combine stale values into an apparently current multi-input result. Preserve identity and reasonable reserved geometry. Leave ordinary egui plotting to application code.

### D4. Forms: start small

First provide a tuple form over selected typed handles:

```rust
gw.params((group.headcount, group.department));
```

For this particular department selector use an explicit binding to its choices rather than a generic form that cannot know the relationship. Later, evaluate automatic forms for public owned parameters (`gw.params_of(group)`) using macro-generated typed visitors or an optional editor registry. This is a follow-up, not a blocker for the demo. Rust reflection does not automatically produce typed editors from graph descriptors; unsupported types must have an explicit fallback. Never generate editable widgets for read-only aliases or nodes.

**Deliverable D:** ordinary parameters and outputs become one-line presentations; arbitrary editors and multi-input plots reuse the same binding machinery. Tests cover invalid drafts, custom types, repeated placement, pending and historical values, and no duplicate demand.

## 9. Work package E — optional collection and lifecycle conveniences

### E1. Editable collections

After B4 and C are compile-tested, add a thin optional helper that supplies common add/remove/reorder controls and stable entry context, while leaving row rendering to the caller.

```rust
gw.collection(&company.groups, source)
    .with_new(|| ("New group", GroupConfig::default()))
    .show(|gw, entry, actions| {
        gw.ui.strong(entry.name());
        actions.remove_button(gw.ui);
        actions.move_buttons(gw.ui);
        group_row(gw, entry.module(), company.departments);
    });
```

The action object stages at most one structural intent; integrate it with the existing frame commands. Decide how to handle borrow splitting in a compile-tested prototype. A simpler direct-button API is acceptable if it removes the same application boilerplate. The demo's existing Alt+Up/Down while editing headcount is application presentation behavior: retain it using reusable `move_by` actions or a small local shortcut helper. Do not hide lost functionality behind a shorter widget API.

### E2. New/Open/Save and notices

Provide a high-level host constructor that accepts a model factory or default configuration once, plus optional default file controls. Retain `Host::new` for already-created scenarios and custom hosts.

```rust
let host = Host::<Plan>::builder(engine)
    .new_model(Config::default)
    .build(ctx)?;
// Within the captured render:
gw.file_controls(&mut path);
// Or use individual new/open/save buttons and gw.notice().
```

The factory returns or constructs a fully prepared scenario using the supplied engine/resources. Preserve captured post-edit save behavior, replacement exclusivity, error notices, stable notice height and old-model retention after a failed open. File paths and any dialogs belong to presentation, not persisted computational model state. Avoid adding mandatory native file-dialog dependencies.

### E3. Projected refresh and retry

Use the existing `ModuleCollection::project`/`Projection<T>` as the starting point for multi-target operations. Add a typed iterator or adapter if needed; do not invent a separate projection system.

```rust
let departments = model.companies.project(|c| c.departments);
gw.refresh_button("Refresh", &departments);
gw.retry_button("Retry", &departments);
```

Refresh stages invalidations. Retry selects currently failed targets and retries without incrementing the invalidation generation. Disable retry when no target has failed. Never introduce automatic external freshness policies. Verify behavior for empty collections, duplicate targets, stale views, and edits sharing a frame with refresh/retry. If existing command policy deliberately drops retries after a revision changes, preserve/document that policy or explicitly address it with tests rather than silently changing it in a facade.

**Deliverable E:** remove file action plumbing, status checks, and refresh/retry iteration from the demo. Keep the directory simulator's domain behavior and ordinary native UI styling.

## 10. End-state workforce demo (illustrative)

### Model

```rust
module! {
    #[graph(definition = "workforce-group@1")]
    pub Group(budget: Budget, config spec: GroupConfig) {
        pub param headcount: Headcount = spec.initial_headcount;
        pub param department: DepartmentId = DepartmentId::default();
        pub node allocation: u64 = allocate(headcount, budget);
    }
}
module! {
    #[graph(definition = "workforce-company@1")]
    pub Company(budget: Budget, config spec: CompanyConfig) {
        pub param code: CompanyId = spec.initial_code;
        #[graph(resource = Directory)]
        pub try node departments: Vec<DepartmentId> = Directory::departments(code);
        pub module groups = for entry in spec.groups {
            entry.collection_key() => Group(budget, entry.into_value())
        };
    }
}
module! {
    #[graph(definition = "workforce-plan@1", config_schema = "workforce-plan-configuration@2")]
    pub Plan @ "plan"(config spec: Config) {
        register Headcount;
        register Budget;
        register CompanyId;
        register DepartmentId;
        pub param budget_per_employee @ "budget": Budget = Budget::default();
        pub module companies = for entry in spec.companies {
            entry.collection_key() => Company(budget_per_employee, entry.into_value())
        };
    }
}
```

Preserve existing persistent declaration identities wherever semantics and compatibility allow. The new domain schemas and configuration shape must be handled through the explicit migration in section 11.

### Presentation

```rust
fn plan(gw: &mut ModelUi<Plan>) {
    let model = gw.model();
    gw.ui.heading("Workforce plan");
    gw.param(model.budget_per_employee);
    gw.each(&model.companies, |gw, entry| company_card(gw, entry));
}

fn company_card(gw: &mut ModelUi<Plan>, entry: ModuleEntry<Company>) {
    let company = entry.module();
    gw.ui.heading(entry.name());
    gw.param(company.code);
    let source = ConfigCollection::new(entry.key(), company_groups);
    gw.collection(&company.groups, source)
        .with_new(|| ("New group", GroupConfig::default()))
        .show(|gw, entry, actions| {
            gw.ui.strong(entry.name());
            actions.remove_button(gw.ui);
            actions.move_buttons(gw.ui);
            group_row(gw, entry.module(), company.departments);
        });
}

fn group_row(gw: &mut ModelUi<Plan>, group: &Group, departments: Node<Vec<DepartmentId>>) {
    gw.param(group.headcount);
    gw.bind(group.department).select_from(departments).show();
    gw.observe(group.allocation).format(|v| format!("${v}")).show();
}

fn sidebar(gw: &mut ModelUi<Plan>, path: &mut String, directory: &Directory) {
    let model = gw.model();
    gw.file_controls(path);
    directory_controls(gw.ui, directory);
    let departments = model.companies.project(|c| c.departments);
    gw.refresh_button("Refresh", &departments);
    gw.retry_button("Retry", &departments);
    gw.param(model.budget_per_employee);
}
```

This is the API usability target, not a complete compilable demo: native panels/cards, styles, keyboard behavior, resources, imports, custom type/editor implementations and migration code are omitted here for clarity. They must be present in the implementation. All model operations remain ordinary typed graph operations; database acquisition is an ordinary fallible node.

## 11. Persistence, compatibility and migration

Capture representative pre-change scenario artifacts before modifying the demo. Include non-default parameter values, reordered groups, removed groups, and a saved department absent from the updated directory. Establish an artifact round-trip test against the old model first.

The root type names can change without altering persistent identity if explicitly stable keys are preserved, but changes from `u32` to `Headcount`/`Budget` and changes to configuration layout are schema changes. A transparent Serde representation alone does not establish Graphwright schema compatibility. Do not advertise unchanged strict restore for those artifacts. Use existing `MigrationRegistry` / `Engine::upgrade` mechanisms, version the affected schemas, and document the new-model open policy. Verify that migration preserves valid committed values, order, stable IDs and lineage semantics where the existing migration contract supports them. If compatibility rules require remapping identities, make that explicit and test comparison behavior; do not silently discard identities. Reject invalid legacy values through domain constructors and report actionable errors; failed open/upgrade must retain the active model.

Do not change the generic artifact format merely for the demo's new configuration type. Do not serialize UI drafts, computed values, external datasets or cache state as part of model saving. Any existing archive and historical execution functionality remains independent of this work.

## 12. Implementation sequence and gates

Migrate the relevant demo code in each work package rather than implement a broad API in isolation. Keep commits reviewable and run existing tests after each slice.

| Order | Work | Concrete acceptance gate |
|---|---|---|
| 0 | Freeze baseline, capture old artifacts, record test/LOC/visual baseline | Reproducible starting commit, counts and behavioral baseline |
| 1 | A: domain types, registration, names, defaults | No demo validation DSL, root wrapper or second initialization transaction; migration tested |
| 2 | B1–B3: keyed configuration, entry metadata, config-only command | No handwritten key/name searches or generic collection mutation loops |
| 3 | C: rendering context and scoped traversal | Nested egui layout compiles; ordinary render functions take one context |
| 4 | D1–D3: default and explicit bindings, generic show | Demo parameter/output binding is one line in ordinary cases; custom editor and tuple presentation tests |
| 5 | B4/E1: explicit structural source and editable collection | Add/remove/reorder without per-application command factories; identity/draft tests |
| 6 | E2–E3: lifecycle and projected actions | No repeated file/refresh/retry plumbing; all current semantics preserved |
| 7 | Final demo cleanup, README and examples | Full behavior parity, substantial measured boilerplate reduction, public API documentation |
| Later | D4 automatic forms beyond typed tuples; additional editors | Only if a concrete application demonstrates need |

If a later convenience turns out to require disproportionate complexity, retain the simpler earlier primitive and document why. In particular, do not block the rest of the project on automatic module forms or general structural access inference.

## 13. Testing and measurable acceptance

### Functional regression matrix

| Scenario | Required result |
|---|---|
| Domain construction, parse and deserialize | Invalid headcount/budget/code cannot become a committed typed value; draft survives a rejected edit |
| Two budget editors | Both read the same committed value; conflicting concurrent drafts use existing occurrence semantics |
| Add/remove/reorder group | Correct membership/order; unaffected IDs, parameters and valid results preserved |
| Rename collection entry | Label updates without changing persistent identity; no unnecessary computation |
| Keyboard reorder | Alt+Up/Down retained, focused editor and draft follow stable identity |
| Unrelated numerical edit | Verified department result stays current; selectors remain enabled; no extra query |
| Slow external acquisition | UI remains responsive; independent available computations remain visible |
| Refresh/retry | Invalidation vs retry semantics preserved; no duplicate acquisition from repeated renders |
| Directory offline / changed options | Saved department remains visible; unavailable choice is not overwritten |
| Obsolete completion | Cannot publish as current in incompatible scenario/generation |
| Save/open/new | Same render path, valid restore, failed open preserves active model; saved state is committed state |
| Legacy artifact migration | Values, keys and lineage handled explicitly; invalid values rejected by domain type |
| Multi-pass egui | No duplicate model writes; correct final-pass demand |
| Native/custom widgets | Ordinary layout and styling remain possible; no manual token/demand wiring |
| Headless use | Core builds and works without egui/session dependencies |

Add deterministic tests at the layer that owns each invariant: domain type tests in the demo or domain module; macro compile tests; core configuration and migration tests; session command tests; egui binding/visual tests. Use gated simulated acquisitions, not sleeps alone, to establish ordering. Capture intermediate frames during slow acquisition and edits; final screenshots alone cannot detect flicker. Retain existing integration tests; do not delete checks to reduce line counts.

Minimum command gates, subject to the repository's current CI conventions:

```sh
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked -p graphwright
cargo run --locked -p graphwright-demo
```

### Boilerplate metrics

Baseline is approximately 670 production physical lines across `main.rs` and `model.rs` (excluding tests). A reasonable stretch goal is roughly half the infrastructure-heavy application code; an initial total target of 325–400 production lines is useful for review, not a hard correctness gate. Domain types may increase legitimate domain code, and preservation of styling/keyboard behavior can affect total. Count all app-owned production files after refactoring, including any moved helpers, and report a breakdown of domain, presentation, simulator and coordination code. Reusable implementation belongs in libraries; do not count shifting code between demo files as a reduction.

Stronger acceptance criteria: no hand-written root wrapper, no demo range rules, no initialization transaction for ordinary defaults, no manual group lookup/reorder infrastructure, no UI config lookups for names, no duplicate host/frame lifecycle plumbing, no manual refresh/retry status loop, and no duplicate binding/state machinery. The short minimal example and the complete workforce demo must both compile.

## 14. Explicit exclusions and unresolved decisions

Do not introduce a custom layout or styling DSL; new domain validation facilities; units or other domain semantics; mutable reactive state; a parallel dependency engine; new source/report node categories; automatic reverse mapping of arbitrary configuration expressions; mandatory editor registries; persisted presentation state; or executor/cache redesign as part of this effort.

Resolve through small compile-tested prototypes: precise `ModelUi` and child-UI borrowing API; name metadata storage versus existing graph metadata; registration trait/derive spelling; configuration source accessor shape and candidate correspondence checks; default editor trait coherence; legacy demo artifact migration details. These are implementation decisions, not reasons to postpone the straightforward work packages.

The separate question of retiring existing core domain-validation APIs must be addressed deliberately with compatibility and downstream impact analysis. New code in this plan must not depend on them.

## 15. Definition of done

The demo is significantly simpler and behaviorally equivalent. An author defines domain types once, declares computational dependencies once, and writes ordinary Rust/egui presentation. Structural edits use reusable primitives, acquired data remains ordinary computation, and binding automatically handles observation and command coordination. Headless execution and immutable scenario semantics remain intact. Publish a before/after code and behavior report, including actual metrics, migration results, known limitations, and tests run.

The success criterion is not that Graphwright looks like Python. It is that sophisticated applications grow by adding model structure, calculations and presentation—not by repeatedly implementing the infrastructure that connects them.
