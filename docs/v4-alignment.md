# Graphwright v4 alignment

This document tracks the implementation against the revised [v4 design](../graphwright-api-design-v4.md).

## Implementation

| Area | Behavior |
|---|---|
| Parameter ownership | `param` declares one writable `Param<T>` in its module instance. Root, inline, reusable and keyed instances use the same canonical slot representation. Incoming ports and aliases are read-only handles to the original slot or operation. Scenario edits preserve unchanged parameter versions and distinguish missing from a present domain `None`. |
| Authoring and compilation | The macro and builder share the phased module protocol, typed reservations, port flattening and DAG validation. Computed functions accept borrowed typed arguments and return owned `Value` types. Ordered and keyed projections preserve argument boundaries and member order. The macro uses `const` for a reconstructible value and explicit types for aliases and computed declarations. |
| Application resources | `Engine::with_context` supplies typed resources to the builder during compilation and restore. Ordinary operation registrations capture these handles and the cache records the opaque context identity. Results from a resource-backed operation and a mathematical operation use the same executor, cache, failure and retention rules. A compiled graph keeps its resource bindings when it runs on another engine. |
| Transactions and invalidation | `Transaction::invalidate` and `invalidate_id` stage an invalidation on a canonical computed node. A committed request changes that node's cache generation. The next eligible demand executes the operation and gives the result a fresh version. Dependents use that version through ordinary lookup. Unrelated nodes, inactive branches and previously published scenarios retain their own cache eligibility. `LiveTransaction` exposes the same invalidation controls. |
| Reconciliation | Structural edits recompile the topology, reconcile compatible parameter values, missing states and computed generations, and apply staged edits before publication. Application transaction closures can check the candidate and reject it atomically. Changed argument signatures or operation bindings select different cache keys. Retired IDs require explicit restoration. Recompiling a constant conservatively assigns a fresh value version. |
| Model persistence | Format 2 contains structural configuration, a record for each owned parameter, persistent module and canonical entry identities, retirement records, and schema, build and migration metadata. Strict restore recompiles topology, restores the exact committed parameter states, and starts with fresh runtime value versions and a fresh cache generation. `ScenarioArtifact::import_v1` extracts historical committed state and identities for restore or schema upgrade. Domain codecs validate persisted values. The retired artifact-import transaction and verified acquisition restore APIs have been removed. |
| Migration and inspection | Model and instance-local Rust migrations retain checked schema transformations, defaults, obsolete entries, identity mappings and structural changes. Upgrade reports use the saved identity inventory. `ModelManifest::compare_topology` compares review manifests for dependency, schema and operation changes. Manifests can include encoded defaults and constants. Graph inspection shows potential dependencies and execution evidence shows the dependencies actually demanded. |
| Retention and historical reads | Successful cache entries are bounded by count and can be evicted. Executions retain selected immutable values independently, and evidence-only records preserve outcomes and provenance. Snapshot format 3 identifies inline archived results by execution, canonical node, producer, value version, schema and content fingerprint. `Snapshot::archived_value` returns the verified payload or an explicit absence when contents are unavailable. A rerun is a separate execution and may see different external data. |
| Existing workflows | Immutable scenario branches, optimistic sessions, conditional demand, structured diagnostics, value comparison, provenance, CLI inspection, live event history, checkpoints and bounded scenario sweeps remain available. Live history checkpoints intentionally capture execution evidence separately from ordinary model state. The portfolio, reserve and Solar Lab examples use the revised parameter API. |

## API and implementation limits

- Model authors declare mutable assumptions as parameters and preserve semantic immutability of published values. Construction expressions and defaults run during compilation. Domain types, application commands and fallible operations define value and relationship checks. Operations can observe external state at execution time. A change to a reader's backend or access semantics calls for a new construction context binding.
- A captured builder callable is scoped to one compiled graph by default. Cross-revision reuse requires a declared `operation_binding`. Record captured model settings through dependencies or `operation_configuration`. A compile-time build identity supplied by the release process supports historical build checks.
- Parameter codecs and configuration codecs serve ordinary model persistence. Schema registration and comparison are independent capabilities. Computed values and reconstructible constants can run without codecs. Encodable retained values are available for optional snapshot archiving. Inline fingerprints check integrity against the recorded identity. Application-managed large-value archives and authenticated evidence storage remain extensions.
- Model saves have an explicit format 1 import path for historical migrations. Older snapshots can be inspected as evidence. Current snapshot comparison and verified inline retrieval use the current value evidence. Legacy live checkpoints can be reopened with the build that created their graph fingerprints.
- The executor is synchronous within a request by default. Concurrent requests and bounded sweeps are supported. In-flight sharing, cancellation, byte-based budgets, field extraction syntax, inferred alias types, and named or bundled ports remain deferred. The implementation uses dependency versions for propagation. Early cutoff on equal results and parallel evaluation within a request have since been added as opt-in features.

## Acceptance evidence

| Specification | Verification |
|---|---|
| §17.1 Authoring and ownership | `module_api` and `v4_snapshots` cover compiler validation, module and builder equivalence, keyed order, alias and port resolution and phased declaration. The compile diagnostics suite and doctests check type, visibility and writable-handle contracts. `v4_acquisition` verifies one parameter per owning instance and canonical shared identity and versions through multiple receivers. It also executes one reusable receiver with each dependency origin. |
| §17.2 State, acquisition and invalidation | `v4_acquisition` uses counted reads and mutable test data to verify lazy conditional demand, dependency and resource key separation, ordinary failures and retry, invalidation with unchanged dependencies, reuse on other branches, repeat and sibling generations, rejected edits, historical values after eviction, archive verification, and a late older execution. `v4_snapshots`, `audit` and the conformance suites exercise missing state, atomic rejection of a candidate, outcome isolation, typed errors, inspection and recorded differences. |
| §17.3 Reconciliation and persistence | `v4_acquisition` verifies a new keyed module stays idle until demanded, surviving results are reused, and warm-cache restore starts cold even for zero-dependency operations. It inspects the exact owned parameter records and excluded data with opaque constant and computed types. `reconciliation` and `v4_persistence` check strict restore, fixtures, checked codecs, explicit schema upgrades, retired identities, membership and atomic file replacement. |
| §17.4 Correctness properties and workload | Seeded tests compare cached, clean and independently calculated observations after branches, writes, evictions, structural mutations and invalidations. They check values, dependencies, diagnostics and failure states. Workload tests cover portfolio math and seeded simulation. The portfolio benchmark measures cold and warm execution, stress, and adding a group. |

## Validation

- `cargo fmt --all -- --check`
- `cargo check --locked --workspace --all-targets`
- `cargo test --locked --workspace`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps`
- Portfolio and reserve examples, Solar Lab HTTP smoke test, and the portfolio benchmark

The workspace run passed 84 integration tests and nine doctests. The portfolio
benchmark reused 2,430 results in the 4,841-node graph after adding a group and
checked the incremental result against a clean execution. The Solar Lab smoke
test served the page and ran both baseline and edited scenarios through the
HTTP endpoint.
