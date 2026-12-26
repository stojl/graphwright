# Graphwright: an elegance improvement proposal

**Status:** Revised design RFC (v3) · **Scope:** public API, semantics, developer experience

## 1. Objective

Make Graphwright the simplest way to define, reuse, inspect and interact with a complex computational model in Rust. Optimize for the application author's cognitive load, not the number of engine features.

The motivating application has many independently useful outputs, expensive shared intermediate results, and an interactive UI that must reflect restored or edited model state. The model—not the UI or a calculation pipeline—owns committed domain inputs. The primary lifecycle is to load many previously saved models, evaluate them with the current implementation, and compare outputs against recorded runs. Interactive what-if branching is secondary.

This RFC is based on the documented architecture and the design discussion, not a source-level audit. API names below are illustrative targets; reconcile them with existing equivalents before adding anything. Prefer consolidation over new APIs.

## 2. Design rules

1. Every computed node is a potential output. Consumers select values without modifying producers.
2. Domain functions remain ordinary Rust functions; the graph owns dependency wiring and evaluation.
3. One computed-node abstraction. External access does not justify another node type by itself.
4. A scenario describes committed model state; an execution describes evaluated observations and results. Neither is UI state.
5. Cache reuse is transparent to consumers but inspectable by developers.
6. Historical evidence is durable and independent of the cache; a new run never overwrites its baseline.
7. Add abstractions only when they introduce distinct semantics. Advanced capabilities must not burden the common path.

## 3. Establish a minimal public vocabulary

| Concept | Responsibility | Must not own |
|---|---|---|
| Parameter | Editable typed domain input | Widget state |
| Node | Typed derived value and declared dependencies | Presentation or database lifecycle |
| Module | Reusable graph structure and namespace | Execution policy by default |
| Scenario | Immutable committed inputs and structural configuration (a saved model state) | Mutable cache |
| Engine | Evaluation, reuse and invalidation | Domain mathematics |
| Execution | Coherent evaluated results and evidence | Editing scenario state |

Retain existing typed handles, persistent identities and module composition. Audit public types and methods against this table. Hide implementation-only types where compatibility permits; consolidate aliases and overlapping entry points only after checking their semantics.

## 4. Make multi-output consumption the canonical path

**Priority P0.** The central user story is not evaluating a terminal node; it is consuming arbitrary overlapping subsets of a model.

Illustrative target API (not current syntax):

```rust
let execution = engine.evaluate(&scenario, (model.revenue, model.profit))?;
let (revenue, profit) = execution.values()?;
```

Use existing typed selection/projection mechanisms if they already express this. Single-node reads should be a convenience over the same evaluation semantics, not a second engine path. Consider tuple support first; defer heterogeneous dynamic selection unless a concrete consumer requires it.

### Required semantics

- A shared dependency is evaluated at most once per successful evaluation context, unless explicitly retried or invalidated under documented rules.
- Outputs in one execution refer to the same scenario and consistent resolved values for shared nodes.
- Adding a consumer does not require changing the producer or declaring a new terminal output.
- Unrequested independent branches need not execute.
- Large results should be shareable without unnecessary deep cloning; document ownership and lifetime rules.
- Define failure behavior for multi-output evaluation: whether partial results are exposed, and how failures affect cache entries.

**Acceptance:** a diamond graph with an instrumented expensive node and two requested outputs demonstrates one shared evaluation; a later independent consumer can reuse the retained value under the documented cache policy.

## 5. Clarify reuse, invalidation and external observations

**Priority P0.** Keep ordinary nodes with injected resources. Do not add a resource-node hierarchy, ORM or mandatory purity framework.

Document the cache contract in one place: reuse is valid only under the engine's declared dependency and invalidation rules. External state changes are not automatically visible unless represented by a dependency or explicit invalidation. Verify the actual cache identity includes all relevant graph, parameter and resource-scope information; do not assume it does.

Distinguish these operations:

| Operation | Meaning |
|---|---|
| Edit | Create a new scenario with changed committed inputs |
| Refresh | Explicitly invalidate an external observation and affected reuse |
| Evict | Release cached storage; may require reevaluation |
| Restore | Recover saved inputs and graph configuration |
| Replay | Reproduce recorded observations, if retained or retrievable |

A refresh token is sufficient for controlled invalidation, not historical reproducibility. Cache eviction may change observations from live sources; make that visible in documentation and execution evidence. Do not promise database-wide snapshot consistency unless the application supplies it. Keep irreversible external writes outside repeatable evaluation.

**Acceptance:** tests cover an injected fake repository, unrelated edits, explicit refresh, downstream invalidation and reevaluation after eviction. A retained execution must not silently mutate when a later execution observes new data. Scope resource caches so results cannot leak between tenants or incompatible environments.

## 6. Make historical evaluation and comparison a canonical workflow

**Priority P0.** Reuse existing persistence, execution evidence and comparison APIs before adding types. Retain `Scenario` internally if useful; do not introduce a parallel `Snapshot` type merely to rename it. In user-facing examples, emphasize saved models and runs rather than alternative scenarios.

### Durable state versus evidence

A saved model contains committed inputs, structural configuration, stable identities and schema version. A recorded run references the exact saved revision, records selected targets and their typed values (or explicit failure status), and carries a run ID, timestamp, model/application version and available external observation evidence. Preserve the original baseline when migrating a model. Store intermediate values selectively; hashes alone cannot recover values. Keep run records independent of cache eviction. Storage format and retention policy belong to the application or optional adapters; no mandatory database.

### Canonical workflow

Illustrative pseudocode, not existing API:

```rust
let saved = store.load_model(model_id)?;
let baseline = store.load_run(baseline_id)?;
let restored = migrate(saved)?;
let targets = resolve_targets(&restored, baseline.targets())?;
let current = engine.evaluate(&restored, targets)?;
let diff = compare(&baseline, &current, &policy)?;
store.save_run(&current)?;
```

Target resolution must report missing or incompatible targets rather than silently dropping them. The baseline must refer to the same original model revision, or the comparison must explicitly identify changed inputs. Baseline selection is explicit; never automatically promote a candidate. Re-evaluation uses current code and live resources by default, not a promise of historical replay. Exact replay requires compatible historical code, inputs and recorded or retrievable external observations. Label the evaluation mode and unavailable evidence.

### Comparison semantics

Match by stable model/node identity and explicit migration mappings, not display name or traversal order. Report unchanged, changed, added, removed, incompatible, failed and unavailable values separately. Distinguish an output not recorded from a node absent in the model. Default to exact comparison for suitable types; support application-defined absolute/relative tolerances and structured comparators. Define NaN, infinity, zero and unit/type changes explicitly. A tolerance match is not proof of identical values. Preserve raw differences alongside the classification.

For selected changed outputs, traverse recorded dependencies and report the earliest **observed** divergent nodes where evidence permits. Missing historical intermediate values must be reported as unknown, not reconstructed from current code or treated as unchanged. Changed code or external data may explain differences but provenance alone does not establish causality.

**Acceptance:** save a model and baseline, change a domain function, migrate/load the original model and evaluate the same targets. Report the expected differences, preserve the baseline, and locate a changed intermediate when recorded. Test missing values, changed schema, external refresh, tolerance boundaries and failures. Verify comparison still works after clearing the engine cache and restarting the process.

## 7. Batch evaluation without a second execution engine

**Priority P1.** Build a thin application-level loop or optional helper over the same load/evaluate/compare primitives. Process many independent saved models with bounded concurrency and memory; isolate failures per model. Produce a deterministic summary keyed by model revision, baseline run and target identity. Include counts of unchanged, changed, incomparable and failed models, plus per-target differences and migration diagnostics. Allow explicit target selection and comparator policy. Do not require a separate batch scheduler, global cache, or branching API.

**Acceptance:** a corpus of saved fixtures includes unchanged results, deliberate changes, missing baselines, migration failures and external-data failures. The report accounts for every model, does not overwrite historical records, and matches sequential evaluation under equivalent observations. Measure throughput and peak memory on representative saved models before optimizing cross-model reuse.

## 8. Make model-driven UI the easy path

**Priority P1.** Keep the UI adapter separate from the core. Present a minimal happy path using existing editor and result-display helpers; advanced binding, placement and staged commands belong in later examples.

Illustrative interaction:

```rust
ui.edit_param(model.price);
ui.show_result(model.profit);
```

The lifecycle is: local widget draft → validated edit transaction → new active scenario → evaluation → render current results. Loading a saved scenario follows the same activation path as an edit. Do not create a special restoration path for each widget.

Keep incomplete text, focus, selection and layout local to the UI. Domain validation stays in Rust types; cross-field invariants belong at the transaction boundary. Define how drafts are discarded or reconciled when the active scenario changes. If evaluations run asynchronously, prevent an older execution from overwriting the display for a newer active scenario.

**Acceptance:** edit two parameters atomically, save, change them, restore, and verify both widgets and computed outputs reflect the restored scenario without manual synchronization. Include invalid drafts and out-of-order evaluation completion in tests.

### 8.1 Type-driven editors and static choices

Keep `Param<T>` generic. A UI-layer editor trait may provide default editors for primitives and domain types, with custom presentation overrides. Unit enums use a generic choice editor with variants supplied explicitly or through an existing crate such as `strum`; defer a custom derive macro until justified. Persist stable enum names (e.g. Serde renames), never ordinal indices. Enums with payloads may use custom editors that construct valid complete values with domain-defined defaults. Do not require reflection or editor traits in the engine.

### 8.2 Data-dependent selections

**Priority P1.** A selection is an ordinary parameter whose editor consumes another model output as its available choices. Do not add `SelectionParam`, `DynamicEnum`, `ChoiceNode`, or a separate resource-node hierarchy.

Illustrative model declaration (reconcile syntax with the existing API):

```rust
pub param country: CountryId;
pub param facility: Option<FacilityId>;
pub node facilities: Vec<Facility> = load_facilities(country);
pub try node selected_facility: Facility =
    resolve_facility(facility, facilities);
```

`load_facilities` may use an injected repository; its result follows the ordinary evaluation and refresh contract. `resolve_facility` reports a domain error for a missing or unavailable selection. If absence is a legitimate domain state, its output may instead be `Option<Facility>` inside the fallible result.

```mermaid
flowchart TD
    C[Country parameter] --> F[Available facilities node]
    F --> E[Selection editor]
    I[Selected facility ID parameter] --> E
    E -. explicit edit transaction .-> I
    F --> R[Resolved facility node]
    I --> R
    R --> D[Downstream calculations]
```

The dashed edge is an application command, not a computational dependency. The graph remains acyclic. The available choices, selected identity and resolved record are independently reusable values; consumers must not repeat the lookup or database query unnecessarily.

Illustrative UI API:

```rust
gw.select_param(
    model.facility,
    model.facilities,
    |facility| facility.id.clone(),
    |facility| facility.name.clone(),
);
```

The editor reads the committed parameter and the choices from the active model revision, renders labels, and commits a selected identity through the existing transaction path. Static enum choices and dynamic node-backed choices should share presentation machinery where practical. Dropdowns, radio buttons, searchable lists and multi-selection are presentation variants, not engine abstractions. Prefer stable typed IDs over labels, list indices or entire mutable database records. Duplicate IDs are ambiguous and must be rejected or reported; duplicate labels may be disambiguated by the application.

### 8.3 Selection validity and historical restoration

Default to preserving a committed selection when available choices change. This is especially important when loading historical models whose selected records no longer exist. Display the unavailable identity and expose a resolution error; do not silently substitute another record. An application may explicitly clear, replace or reject a selection through a domain transaction. If a parent and child must change together, commit them atomically. Rendering must never mutate committed state merely to make a widget appear valid.

| Choices state | Editor behavior |
|---|---|
| Ready, selected ID present | Display matching label; allow selection |
| Ready, selected ID missing | Preserve ID; display unavailable selection; allow explicit replacement |
| Ready, empty | Display no available choices; preserve committed value |
| Pending | Display loading; preserve committed value; disable stale choices by default |
| Failed | Display error and optional explicit retry; preserve committed value |
| No selection | Display placeholder; allow selection when choices are ready |

Bind results and edit commands to the active model revision. Discard late results from previous revisions; recheck the selected ID against the applicable choices at commit if the application requires membership validation. UI validation is not a substitute for domain validation: headless evaluation must expose the same missing-record semantics. Do not trigger a database refresh on every UI frame. Use ordinary demand, caching and explicit refresh rules.

Historical snapshots persist the selected ID, not the current options or dropdown index. Historical run records may retain resolved records or choice observations when required for comparison or replay. A missing current record is a meaningful difference, not a reason to rewrite a historical baseline.

**Acceptance criteria:**

- A static enum and a node-backed selection use the same transaction and restoration mechanism as ordinary parameters.
- Two editors bound to one selection reflect the same committed value after edits and model loading.
- Changing a parent parameter updates the choices without silently changing the selected identity.
- Reordering or relabeling choices does not change the selected identity; missing and duplicate IDs are handled explicitly.
- Loading an old model with a deleted record preserves its ID and produces a visible unresolved state, including in headless evaluation.
- Pending, empty and failed choice results never erase committed selections; stale asynchronous results cannot overwrite the active model.
- An instrumented choice node demonstrates reuse by the editor and downstream resolution under the documented cache policy; rendering alone causes no extra query or transaction.
- Explicit clear/replacement policies and multi-parameter edits are tested independently of widget rendering.

## 9. Make inspection and testing natural

**Priority P1.** Reuse existing graph descriptions, CLI and execution evidence. Start with a compact textual inspection API or report, not a new visual application.

For a selected node, expose its identity, type, immediate dependencies, consumers and evaluation status where available. Explain cache reuse or recomputation only when the engine has sufficient evidence; distinguish unknown from inferred causes. Offer a bounded summary for large graphs.

Create a testing guide with executable examples for pure domain functions, graph wiring, scenario results, reuse and persistence. Prefer normal Rust assertions and existing inspection APIs over a new macro DSL.

Required regression suite:

- Diamond dependency and overlapping output selections.
- Unrelated edits and reuse across successive model revisions under documented conditions.
- Randomized incremental versus fresh evaluation for deterministic graphs.
- Structural edits, identity preservation and persistence round trips.
- Failed evaluations, concurrent requests and external refresh.
- UI restoration and stale-result prevention, including static enums, dynamic choices, missing historical selections and late choice results.

**Acceptance:** a developer can diagnose why an expensive calculation ran twice using documented inspection facilities, without instrumenting engine internals.

## 10. Reduce surface area and documentation friction

**Priority P1.** Inventory public exports, examples and entry points. Classify each as essential, advanced, redundant or internal. For every redundant item, document its canonical replacement and migration impact. Do not remove distinct semantics merely to reduce type count.

Organize documentation by task:

1. Define a model with a shared intermediate value.
2. Read several outputs and demonstrate reuse.
3. Edit inputs and inspect what changed.
4. Bind an interactive UI and restore a saved scenario.
5. Record a run, reload a saved model and compare against its baseline.
6. Evaluate a corpus of saved models and inspect differences.
7. Inject external data and refresh it explicitly.
8. Compose modules and handle advanced cases.

Suggested positioning: **Composable computational models in Rust.** Define computations once; reuse, inspect, test, restore and compare their results independently.

## 11. Implementation sequence

| Step | Deliverable | Exit criterion |
|---|---|---|
| 0 | API inventory and baseline reference app | Existing capabilities mapped; duplication and friction identified |
| 1 | Canonical typed multi-output path | Shared-result tests pass; no parallel evaluation API introduced unnecessarily |
| 2 | Explicit semantic contract | Cache, scenario, execution and external observation behavior documented and tested |
| 3 | Durable run records and comparison | Historical baseline survives restart, migration and cache eviction; differences are explicit |
| 4 | UI activation and restoration path | Reference app restores inputs, outputs and data-dependent selections without bespoke synchronization |
| 5 | Inspection and testing ergonomics | Reuse can be verified using public APIs |
| 6 | Batch regression workflow | Every saved model is accounted for; failures isolated; baselines preserved |
| 7 | API consolidation and documentation | Deprecated paths have migration guidance; examples compile |

Measure before and after using the same reference application: number of public concepts required for the happy path, application-owned orchestration code, duplicated domain state, explicit cache-management calls, unnecessary evaluations, and deep copies of expensive values. Record baseline values before setting numerical targets. Run existing tests and benchmarks after each step; avoid regressions in correctness or meaningful performance.

## 12. Explicit non-goals

No scenario branching or merging expansion, speculative cross-scenario cache optimization, new batch engine, mandatory database, new expression language, separate resource-node hierarchy, generic database layer, workflow engine, mandatory observation store, custom UI language or automatic UI generator in this RFC. A visual inspector may follow once the underlying inspection experience is demonstrably useful.

## 13. Open decisions before implementation

- Which existing UI editor and binding APIs can support static and node-backed choices without duplicating transaction logic?
- Which existing selection API should become canonical, and can it already express typed multi-output reads?
- What exact guarantees does the current cache provide across scenarios, concurrent evaluations and resource scopes?
- How are partial failures and in-flight evaluations represented today?
- Which existing public types can be hidden or consolidated without losing useful semantics?
- Which existing persistence and comparison APIs already cover durable runs, target matching and typed differences?
- Which output and intermediate values should the reference application retain, and how large are its historical corpora?
- What persistence compatibility guarantees should be offered before stabilizing the API?

Resolve these through source inspection and reference-app tests, not speculative new abstractions.

## 14. Definition of done

A new user can define a model, consume several shared results, edit and restore committed inputs, inspect reuse, record a baseline, reload and compare a corpus of saved models, and test the model using a small consistent vocabulary. Advanced capabilities remain available without becoming prerequisites. The implementation is simpler where possible, and the public contract is clearer everywhere.
