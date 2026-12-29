# Graphwright reference

[Design RFC](archive/graphwright-elegance-v3.md) · [Task guide](../README.md) · [Executable saved-model corpus](../examples/saved_models.rs)

## API inventory

| Classification | Public surface | Role |
|---|---|---|
| Essential | `Param`, `Node`, `module!`, `ModuleDefinition`, `Scenario`, `Engine`, `Transaction`, `Execution`, `Value`, `Result`, `Error` | Declare a model, edit its committed state and read several typed results. |
| Essential for saved models | `#[derive(Value)]` with a schema, `ScenarioArtifact`, `Engine::{save,restore,record_run,rerun}`, `Snapshot`, `RunComparison`, JSON readers and writers | Persist model state and observations separately. Compare against an explicitly selected baseline. |
| Essential for egui apps | `Host`, `ModelUi`, its text, checkbox and selection editors, `ParamEditor` and `show_result` | Render and edit the active committed state through one view. |
| Publishing | `Publish`, `PublishKey`, `PublishedShape`, `PublishedValue`, `PublishedPath`, `publish::Segment` | Declare local result sets, discover fields, request selected results and read live or archived projections. |
| Advanced authoring | `Graph`, `GraphBuilder`, `ModuleId`, `NodeId`, `ModuleCollection`, `ModuleEntry`, `KeyedList`, `Projection`, `KeyedProjection`, `Arguments`, `Dependency`, builder options, diagnostics and `Computed<T>` | Build or inspect dynamic structure, attach operation diagnostics and project collections. `Computed<T>` wraps one operation's value and diagnostics inside the ordinary computation model. |
| Advanced evaluation | `ExecutionContext`, `Targets`, `ExecutionSettings`, `Retention`, sweep cases, cache statistics, graph and result IDs, parameter readiness and state, `Scenario::get_json`, `Transaction::{set_json,clear_id,reset_id}` | Inject application resources, select outputs programmatically and control retention or inspection. A scenario sweep retains the distinct semantics of branching from one model. |
| Advanced migration and audit | Manifests, entry and parameter records, registries and drafts, migration and restore policies, `UpgradeReport`, `RerunOptions`, `Rerun`, `SavedRun`, `RunMode`, `Report`, `NodeDifference`, outcome and provenance objects | Preserve historical schemas and identities, resolve a current schema, and inspect implementation or evidence changes. |
| Advanced UI integration | `graphwright-session` views, commands, demand and scheduler types, egui `Bindings`, `Binding`, editor, placeholder and collection types | Integrate coherent results and native widgets into a custom host. |
| Adapter-facing | `RetainedCache`, `ReuseVerifier`, `VerifiedResult`, `EvaluationPool`, `EvaluationScope`, `PendingEvaluation`, `ScopedEvaluation`, builder and macro bridge items marked `doc(hidden)` | Share the headless evaluator with the separate scheduler and expand typed modules. |
| Internal | Cache keys and entries, request bookkeeping, erased values and codecs, graph slots and targets, drafts and widget feedback, worker jobs and publication | Keep implementation state behind typed entry points. |

### Removed or consolidated APIs

| Previous API | Current API and migration |
|---|---|
| `#[graph(output = ...)]`, `NodeOptions::output`, `NodeDescription::output` | Use a module's `publish { ... }` block or `GraphBuilder::publish` and inspect `ModuleDescription::published`. Existing archives and descriptions ignore the retired flag. Newly compiled graph fingerprints change. Saved model state and historical requested targets remain independent of publication. |
| `GraphBuilder::collection_interfaces(&collection, interfaces)` with bare interfaces | Supply `(member_key, interface)` pairs. Use the same key as in `builder.module`. The builder matches by key and preserves declaration order. The `module!` syntax is unchanged. |
| `Engine::evaluate_targets(&scenario, targets)` | Pass `targets` to `Engine::evaluate`. It also accepts handles, tuples and a borrowed projection. Code wrapping a generic `Into<Node<T>>` can use `let node: Node<T> = handle.into()` before evaluation. |
| `Engine::evaluate_with_settings` | Use `Engine::evaluate_with(&scenario, targets, settings, Retention::Targets)` to retain the previous behavior. |
| Core `Session`, `LiveHistory` and live checkpoints | Hold a `Scenario` and call `Engine::{edit,evaluate}`, or use `graphwright_session::Session` for background evaluation. Save models with `Engine::save` and runs with `Execution::archive`. |
| `Execution::snapshot()` | Use `archive()` when exporting values and `evidence()` or `record()` when inspecting a run without encoding its values. |
| `PersistedValue`, `register` in `module!`, `GraphBuilder::{register,register_codec}` | Derive `graphwright::Value`. A type with `#[graph(schema = "…")]` brings its codec to every graph that declares it. Implement `Value::codec` for generic types and custom encodings. |
| `define_report`, `try_define_report`, `try_define_error_report` | Use `define`, `try_define` or `try_define_error`. Each accepts a value or a `Computed<T>`. |
| egui `Frame`, `with_ui`, layout adapters and `gw.ui` | `ModelUi` is the only handle. Use native egui containers and pass the current `ui` to each control. |
| `text_editors!`, `DefaultEditor`, `edit_param(s)` | Choose the editor at the call: `gw.text`, `gw.checkbox`, `gw.select` or `gw.editor(param)`. |
| `GraphBuilder::register_comparator`, `Snapshot::compare_using`, `RunComparison::graph` | Pass `Comparators` in `Comparison` or `RunComparison`. |
| `memory_usage` and size estimators | Removed. `Engine::cached_entry_count` reports the cache size, and execution records show what was reused. |
| `ScenarioArtifact::import_v1` | Removed with model format 1. |

Model format 2 and execution evidence format 3 are readable. A historical evidence file produced without saved-model metadata can still be inspected with the general snapshot API. Establish a revision-bound baseline with `record_run` before using `rerun` or `compare_run`. Domain codecs and stable keys remain application contracts. The workforce tests and model fixtures cover old module schema upgrades.

The minimal example and workforce app cover ordinary rendering, restoration and selection. The corpus example covers recording, migration and historical comparison. The portfolio, reserve rollforward and solar lab remain advanced examples for structural edits and keyed composition. The CLI's `inspect`, `impact`, `diff` and `graph` commands consume saved descriptions and evidence.

## Cache and observations

| Operation | Effect |
|---|---|
| Edit | Create a new scenario. Unchanged inputs retain their occurrences. |
| Refresh | Invalidate a computation in a new scenario. Its affected consumers must resolve a compatible dependency version on subsequent demand. |
| Evict | Release engine references. The next evaluation can make new observations. Pinned executions continue exposing the original values and evidence. |
| Restore | Reconstruct the saved topology and committed state with fresh runtime occurrences. Choose a migration if the current model uses a different schema. |
| Historical retrieval or replay | Retrieve verified archived values. Exact replay also requires historical code and observations with a compatible application resource policy. |

Cache entries live in a bounded store partitioned by lineage. When it is full, the least recently used results are evicted first. Everything the evaluation storing new results used stays, so an evaluation of more nodes than the capacity can exceed it. A later, smaller evaluation that stores a result brings the cache back to size. A hit matches the node identity, compatible compiled operation, actual dependencies and their versions, settings, resource scope, explicit invalidation generation and conditional branch. Only a scoped worker pool coalesces in-flight requests. Standalone calls each capture available entries and may execute the same miss concurrently. Each completed execution holds one coherent value occurrence per demanded node. Domain errors are local to the failed operation and its dependents. Independent successes can be published and retained.

A refresh affects new scenarios. Old executions and archived observations stay fixed. A resource binding identifies an application-supplied backend and visibility scope. Use separate contexts for different tenants. A live repository can change between calls, including within one evaluation. The application supplies any wider snapshot isolation and handles external writes outside repeatable evaluation.

The archive stores actual dependencies, observed versions and producing executions where known. `Retention::Selected` preserves only requested targets and selected intermediates from the demanded subgraph. Discarding a value or its producer archive can leave an evidence gap. Source provenance and implementation labels can identify relevant changes without establishing causality.

## Reference application baseline

This section records the state at the time of the v3 alignment. The API has since changed as described above.

The starting native minimal app used one typed model, `Engine`, `Host`, parameter editors and a single result widget. Its render closure made three Graphwright calls after retrieving the model (`scroll_area`, `edit_params`, `show_result`). It kept zero duplicate committed values and made zero explicit cache-management calls. The workforce app already reused its directory across unrelated edits, maintained local invalid drafts and invalidated the directory through an explicit command. It rendered stored IDs as labels and had no headless resolution output for deleted records. The headless portfolio benchmark provided the baseline for evaluation time, reuse and shared payload retention. Its source and fixture sizes are the same in both runs.

The updated minimal render still needs the same concepts and calls. The workforce app declares one resolving node and two selector projections for IDs and labels. It still has zero duplicate committed input fields and one explicit directory refresh action. Archived runs add an application-owned model file and a run file, with zero cache-management calls on the recording or comparison path. The diamond regression observes one repository call for both outputs, zero further calls for an unrelated edit or a later consumer, one call per explicit refresh or post-eviction miss, and zero deep clones when sharing a retained result through `Arc`.

### Measurements

The portfolio benchmark used isolated optimized builds of `11ea526` and the aligned worktree on the same host with Rust 1.100.1. The table shows medians of five alternating runs of each build. Both produced 4,841 nodes, 7,241 potential edges and 2,430 reused nodes after structural addition.

| Portfolio measurement | Before | After |
|---|---:|---:|
| Cold evaluation | 34.94 ms | 28.62 ms |
| Warm evaluation | 26.29 ms | 25.82 ms |
| Incremental evaluation after addition | 21.82 ms | 20.89 ms |
| Overlapping cold evaluations of 24 series of 2 MiB | 26.61 ms | 26.30 ms |
| Peak RSS of the benchmark process | 192,692 KiB | 192,716 KiB |

Both builds observed 48 computations across the concurrent standalone cold requests and 24 warm hits. Estimated bytes stayed at 50,332,032 for the cache and 50,332,224 for each retained execution. A simultaneous cold miss can compute twice across independent evaluations while each execution shares its own dependencies.

The optimized corpus example generated 100 saved models, each with 128 ledger lines, in a separate process. Sequential checking processed 12.3 models/s with 4,476 KiB peak RSS. Four workers processed 16.1 models/s with 14,832 KiB peak RSS. The reports were byte-identical and all 80 original baseline files were byte-identical after both runs. Each report counted 20 unchanged, 20 changed, 20 incomparable and 40 failed models. The failures were split between rejected migrations and external-data errors. A third check selected only the total and used an absolute tolerance of 0.125. It moved the 20 changed models into the unchanged count and kept their per-target `WithinTolerance` classifications and raw differences.
