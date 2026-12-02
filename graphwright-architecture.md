# Graphwright

**An auditable, modular computational engine for Rust**

Architecture proposal and implementation roadmap · Working name · Draft

## 1. Purpose and motivation

Graphwright is a proposed typed, hierarchical, incremental computational engine with first-class support for auditability and execution comparison. It is motivated by experience developing a complex analytical application in R and Shiny, where heterogeneous outputs share substantial intermediate computations. As the application grew, it became difficult to determine whether calculations were duplicated, where new functionality belonged, which outputs a change could affect, and whether results remained consistent after modifications.

Shiny provides reactive dependency tracking and caching, but does not inherently enforce separation of computational logic, application state, presentation and side effects. Rust alone does not solve these architectural problems either.

The central idea is to make computational structure an explicit, machine-readable artifact. The graph is both an execution mechanism and a means of understanding the application. The primary goal is controlling the complexity of change; performance and UI reactivity are secondary benefits.

## 2. Requirements

- Execute all computations without a graphical interface.
- Support heterogeneous, strongly typed inputs, intermediate values and outputs.
- Declare computational dependencies explicitly and inspect them before execution.
- Organize nodes into a logical hierarchy with stable identities.
- Compose reusable, nested computational modules and dynamically instantiate them.
- Avoid redundant execution of shared nodes within a valid execution context.
- Save, restore and reproduce scenarios, including model structure where necessary.
- Compare intermediate and final results across scenarios and software versions.
- Identify potential impacts, actual differences and earliest observed divergences.
- Support independent mathematical, structural, regression and execution tests.
- Allow UI and engine-originated input updates through one authoritative state interface.
- Preserve provenance, implementation versions and relevant execution context.

## 3. Architecture

```mermaid
flowchart TD
    GUI[Optional GUI] --> API[Commands, queries, subscriptions]
    CLI[CLI / batch jobs] --> API
    TEST[Tests / audit tools] --> API
    API --> ENGINE[Graphwright runtime]
    MODEL[Domain models and typed computations] --> ENGINE
    ENGINE --> GRAPH[Graph and module system]
    ENGINE --> EXEC[Execution and cache]
    ENGINE --> STATE[Scenarios and transactions]
    ENGINE --> COMP[Comparison and impact analysis]
    ENGINE --> AUDIT[Provenance and audit records]
    ENGINE --> STORE[Persistence]
```

The runtime must not depend on GUI libraries. Domain computations should remain ordinary Rust functions and types. The UI, CLI, automated tests and possible Python/R bindings are clients of the same engine.

### 3.1 Two complementary structures

The organizational tree represents ownership, naming, module nesting and navigation. The computational directed acyclic graph (DAG) represents actual dependencies, which can cross tree boundaries.

```text
model/
├── assumptions/
│   ├── interest_rate
│   └── inflation
├── market/
│   ├── historical_data
│   └── forecast
├── assets/
│   ├── asset_a/
│   │   ├── cash_flows
│   │   └── valuation
│   └── asset_b/
│       ├── cash_flows
│       └── valuation
├── risk/
│   └── distribution
└── outputs/
    ├── summary
    ├── detailed_table
    └── forecast_series
```

```mermaid
flowchart LR
    Data --> Forecast
    Forecast --> CashFlows
    Rate --> Valuation
    CashFlows --> Valuation
    Forecast --> Risk
    CashFlows --> Risk
    Valuation --> Summary
    Risk --> Summary
    Forecast --> Series
    CashFlows --> Table
```

The outputs need not share a data structure. They need a consistent system of identity, organization and comparison. A shared node can feed multiple branches without being duplicated in the execution graph.

### 3.2 Core entities

| Entity | Responsibility |
|---|---|
| Node | Typed input or computed value |
| Edge | Explicit dependency, including input position or port |
| Module definition | Reusable computational template with typed interface |
| Module instance | Particular occurrence with stable identity |
| Model | Composition of nodes, modules and connections |
| Compiled graph | Validated, immutable execution topology |
| Scenario | Input values, assumptions and external data references |
| Execution | Results, diagnostics, provenance and execution context |

Model, scenario and execution revisions must be independently identifiable. Multiple scenarios can run against the same compiled model.

## 4. Typed nodes and explicit dependencies

Nodes may produce scalars, dates, matrices, tables, time series, distributions or arbitrary domain-specific Rust types. The engine manages their lifecycle without needing to understand their mathematical meaning.

Illustrative API (not implemented):

```rust
let market: Node<MarketData> = graph.input("market_data");
let assumptions: Node<Assumptions> = graph.input("assumptions");
let forecast: Node<Forecast> = graph.compute(
    "forecast", (market, assumptions), calculate_forecast,
);
let risk: Node<RiskAssessment> = graph.compute(
    "risk", (forecast,), assess_risk,
);
let valuation: Node<Valuation> = graph.compute(
    "valuation", (forecast, assumptions), calculate_valuation,
);
```

Use typed handles such as `Node<T>` with internal type erasure (for example `Arc<dyn Any + Send + Sync>`), checked downcasting and typed dependency adapters. A type registry can supply stable schema identifiers, codecs and comparators where persistence is needed. Rust `TypeId` is useful at runtime but should not serve as a persistent schema identifier.

Computation functions should receive only their declared dependencies, not unrestricted engine access. Avoid hidden reads of clocks, global state, files, databases or configuration. Capture external data and relevant settings as inputs. Rust cannot enforce arbitrary function purity; API restrictions, review and tests are needed.

Node granularity should reflect meaningful, reusable, independently testable domain operations rather than every arithmetic expression.

### 4.1 Stable identity

Every node has a persistent ID and readable hierarchical path. A suitable identity can be derived from a persistent module instance ID and stable local node key. Do not generate fresh IDs on every compilation or use graph indices as persistent identities. Renaming or moving a node should preserve its identity where its logical meaning remains the same. Explicit migrations should handle replacements, splits and merges.

## 5. Modules and dynamic construction

A module is a reusable subgraph with typed public input/output ports, internal nodes and optionally nested modules. Internal structure remains inspectable for audit purposes. Multiple instances share a definition but have independent identities and state.

```rust
let mut model = ModelBuilder::new("portfolio");
let a = model.instantiate::<Asset>("asset_a");
let b = model.instantiate::<Asset>("asset_b");
let portfolio = model.instantiate::<Portfolio>("portfolio");
model.connect(a.valuation(), portfolio.assets());
model.connect(b.valuation(), portfolio.assets());
let graph = model.compile()?;
```

The compiler validates required connections, types, identities and cycles, and produces a flattened DAG with mappings back to module instances and definitions.

### 5.1 Dynamic construction, static execution

```mermaid
flowchart TD
    Definition[Dynamic model definition] --> Compile[Instantiate, compile and validate]
    Compile --> Graph[Immutable graph revision]
    Graph --> Run[Execute against scenario]
    Run --> Record[Auditable execution record]
```

Support explicit structural edits: adding/removing modules, changing connections, replacing methodologies and conditional composition. Each edit produces a new validated graph revision. Value changes are distinct from structural changes.

If input values determine structure (e.g. number of assets), consider a separate structural compilation stage whose inputs and decisions are recorded. Initially avoid arbitrary graph mutation during execution. If feedback loops are needed, encapsulate iterative solvers as explicit nodes with convergence diagnostics and recorded settings.

Prefer Rust-defined computational primitives combined through serializable model composition. Avoid creating a general-purpose programming language prematurely.

## 6. Execution and state

Start with a deterministic sequential topological executor. Compute each required node once per execution and reuse it across consumers. Add incremental invalidation and demand-driven evaluation after correctness is established.

- Memoization: reuse valid results for the same node and execution context.
- Incremental computation: invalidate downstream nodes when relevant inputs change.
- Demand-driven execution: evaluate only the ancestors of requested outputs.
- Parallel execution: later schedule independent ready nodes, deduplicating concurrent requests for the same node.

Cache validity must account for node identity, implementation version, dependency identities and revisions or fingerprints, and relevant execution settings. Initially use in-memory revision tracking. Later consider content-addressed persistent caching. Equivalent arbitrary functions cannot generally be detected automatically; developers must explicitly share nodes.

Track status (not evaluated, valid, dirty, running, failed, blocked), errors, execution counts, durations and cache hits. Never silently substitute stale values after failures. Large values need configurable retention and eviction.

### 6.1 Transactions and observable state

The engine owns authoritative input values. All clients submit validated commands. Batch changes and scenario restoration should be atomic and trigger a single revision update.

```rust
engine.transaction(|state| {
    state.set(nodes::DISCOUNT_RATE, 0.05)?;
    state.set(nodes::INFLATION, 0.02)?;
    Ok(())
})?;
```

Engine-originated input updates should also be explicit, attributed transactions, not hidden mutations of dependencies by computation nodes. UI notifications should identify changed nodes and revisions. Long-running executions should be tied to immutable input and graph revisions; stale results must not overwrite newer state.

## 7. Auditability and reproducibility

| Dimension | Question |
|---|---|
| Structural lineage | What does this result depend on? |
| Value provenance | Which exact dependency values produced it? |
| Change history | Who or what changed an input, and when? |
| Implementation identity | Which methodology and software version were used? |
| Execution history | Was the node evaluated, reused, failed or skipped? |
| Impact analysis | What could change if this node changes? |
| Differential analysis | Where did two executions first diverge? |
| Reproducibility | Can the execution be reconstructed? |

An execution record should reference the graph revision, scenario revision, engine/build version, relevant environment, external data snapshots, random seeds, solver settings, results and dependency revisions. Preserve cached-result provenance as well as fresh execution provenance.

Exact bitwise reproducibility may depend on numerical libraries, hardware, parallel reductions and floating-point settings. Distinguish it from reproducibility within approved numerical tolerances. Regulatory audit requirements may additionally demand access control, retention, append-only or tamper-evident records and approval workflows; these requirements are not yet established.

## 8. Whole-model comparison and regression testing

Comparison is a core feature, not an afterthought. Run the same scenario against a baseline and candidate model, align corresponding nodes by persistent identity and compare intermediate and final values. Also compare graph structure, inputs, implementation versions and execution statuses separately.

```rust
let baseline = Snapshot::load("baseline")?;
let candidate = model.run(&scenario)?;
let differences = baseline.compare(&candidate);
```

The comparison should identify unchanged values, differences within tolerance, material changes, added/removed nodes, incompatible schemas and unavailable or failed values. Missing data must not be reported as equality.

### 8.1 Heterogeneous comparison

Standardize the representation of differences, not the representation of computational values.

| Value type | Comparison policy |
|---|---|
| Integers, booleans | Exact equality |
| Floating-point | Absolute/relative tolerances; explicit NaN/infinity handling |
| Time series | Timestamp alignment and numerical differences |
| Tables | Schema, row keys, missing rows and cell differences |
| Matrices | Shape, element differences and norms |
| Distributions | Quantiles, moments or statistical distance |
| Structured objects | Recursive field comparisons |
| Text | Textual or structural differences |
| Charts | Underlying data and visualization specification |

```rust
trait Compare {
    fn compare(&self, baseline: &Self,
               policy: &ComparisonPolicy) -> Difference;
}
```

Use type-specific and node-specific policies, version them, and preserve raw differences where useful. A common hierarchical `Difference` representation can report changes in fields, rows or series without forcing values into one universal format. Exact fingerprints can accelerate equality checks, but cannot replace tolerance-aware comparison.

### 8.2 Dependency-aware testing

For a fixed deterministic graph and unchanged execution context, when only selected inputs change, observed changes should be contained in the union of their downstream dependency closures (including the changed inputs themselves).

```text
Observed changed nodes ⊆ Potentially affected nodes
```

Nodes inside the closure may change, but are not required to. A change outside it suggests an undeclared dependency, nondeterminism, incorrect identity mapping or execution bug. When comparing structural or implementation changes, account for changed nodes and edges in both graph revisions.

Run dependency tests using fresh full executions as well as incremental executions. Otherwise stale caches can conceal hidden dependencies. Compare incremental results with a clean full recomputation as an independent cache-correctness test.

### 8.3 Differential debugging

Traverse the graph to identify earliest observed divergent nodes: changed nodes with no observed changed ancestors. There may be multiple independent divergences. This localizes investigation but does not prove root cause, particularly if intermediate values were not retained or differences fall below tolerances.

Illustrative report:

```text
Scenario: reference_01 (identical inputs)
142 unchanged; 5 modified; 0 added/removed
market.forecast              12 of 120 values changed
assets.asset_a.cash_flows    8 cells changed
assets.asset_a.valuation     1,250,000 -> 1,262,500
risk.distribution            mean +1.2%
outputs.summary              3 fields changed
Earliest observed divergence: market.forecast
```

### 8.4 Testing strategy

| Test | Purpose |
|---|---|
| Unit | Independent mathematical correctness |
| Node | Typed inputs, outputs and error behavior |
| Module | Reusable subgraph behavior and interface |
| Structural | Graph validity, connections and cycles |
| Golden master / snapshot | Approved reference results |
| Differential | Compare versions or R and Rust implementations |
| Metamorphic / property-based | Expected relationships under input transformations |
| Dependency | Unrelated outputs remain unchanged |
| Execution | Shared nodes execute once; cache invalidation is correct |
| Reproducibility | Historical execution can be reconstructed |

Regression testing establishes consistency, not correctness. Approved baselines may contain errors. Use independent mathematical reference cases and review baseline changes explicitly.

## 9. UI integration

The UI is a projection of engine state, not the owner of the computational model. Widgets bind to stable node identities. User edits submit commands; engine changes and scenario restoration are reflected through queries or subscriptions. Temporary editing text, tabs and layout remain local UI state.

```rust
ui.parameter(&engine, nodes::DISCOUNT_RATE);
ui.output(&engine, nodes::VALUATION);
ui.chart(&engine, nodes::FORECAST);
```

Expose input labels, descriptions, types, defaults and validator identities. This enables schema-driven parameter editors while allowing custom widgets for complex types. Keep visual presentation separate from domain metadata.

A graph inspector should support module expansion/collapse, upstream and downstream traversal, value inspection, provenance, execution counts, timings, structural diffs and highlighting changed nodes. For large graphs, focus on selected subgraphs rather than rendering everything at once.

Initially consider egui for engineering tools and parameter editing. Slint, Iced, Dioxus or Tauri may suit later presentation requirements. The core engine must remain independent of this choice.

## 10. Persistence and versioning

Persist model definitions, scenarios, execution snapshots, audit records, comparison reports and UI preferences as distinct artifacts. Use schema versions and explicit migrations. A scenario references the compatible model revision and persistent input IDs, with readable paths for diagnostics.

Start with JSON metadata and scenarios plus type-specific formats for large values. Consider SQLite for indexing history and audit records, and content-addressed storage for large artifacts. Store enough intermediate results for regression scenarios and configure retention for routine runs. A hash alone cannot reconstruct a discarded value.

## 11. Rust technology choices

| Library / tool | Role |
|---|---|
| petgraph | DAG representation, traversal, topological sorting, cycle detection |
| serde / serde_json | Serialization and metadata |
| uuid | Persistent identifiers |
| thiserror | Structured errors |
| insta | Snapshot testing and review |
| approx | Numerical comparisons |
| proptest | Property-based tests |
| similar | Text/sequence differences |
| clap | CLI |
| tracing | Execution instrumentation (not a substitute for audit storage) |
| schemars | Parameter schemas |
| Graphviz / DOT | Graph export and inspection |
| egui | Optional engineering GUI |
| blake3 | Content fingerprints |
| rayon | Later parallel execution |
| rusqlite | Later persistent history |
| PyO3 / extendr | Optional Python/R integration |

Investigate Salsa for incremental computation, but initially own the explicit graph, module, identity and audit semantics. Library selections are provisional and have not been benchmarked or checked for current compatibility.

## 12. Suggested workspace

```text
workspace/
├── crates/
│   ├── graphwright-core/
│   │   └── src/  # graph, node, identity, module, model,
│   │             # scenario, execution, cache, transaction, provenance
│   ├── graphwright-compare/
│   ├── graphwright-persistence/
│   ├── graphwright-cli/
│   ├── graphwright-ui/
│   └── domain-models/
│       └── src/  # computations, types, modules, models
├── tests/
│   ├── scenarios/
│   ├── reference_results/
│   └── regression/
└── Cargo.toml
```

Begin with fewer crates if practical; split interfaces as they stabilize. Keep domain models and GUI dependencies outside the core.

Desired CLI (illustrative):

```bash
graphwright run --scenario reference.json
graphwright snapshot baseline
graphwright diff baseline current
graphwright diff baseline current --trace-divergence
graphwright impact assumptions.interest_rate
graphwright graph --format dot
```

## 13. Implementation roadmap

| Stage | Deliverable | Acceptance gate |
|---|---|---|
| 1. Minimal graph | Typed heterogeneous nodes, explicit edges, stable IDs, sequential execution | Headless model runs; shared node evaluated once; cycles rejected |
| 2. Snapshots and comparison | Scenario persistence, codecs, type-specific comparison | R/Rust reference results compared systematically |
| 3. Modules | Nested instances, typed ports, compilation | Two reusable instances compose correctly with stable IDs |
| 4. Incremental runtime | Transactions, revisions, invalidation, demand-driven evaluation | Incremental results equal fresh full runs |
| 5. Audit and inspection | Provenance, structural diff, impact and divergence reports | Explain a deliberate methodology change |
| 6. GUI | Parameter binding, scenario restore, graph inspector | UI and headless clients use identical engine semantics |
| 7. Scaling | Parallel scheduling, persistent caches, richer models and bindings | Benchmark and validate against actual workloads |

Capture basic provenance and execution counts from stage 1; stage 5 expands these into richer audit tools. Regression testing deliberately precedes GUI development and advanced performance optimization.

### 13.1 First proof of concept

Select a representative slice of the existing R application: roughly 5–10 inputs, 10–20 intermediate nodes, at least three heterogeneous output types, one expensive shared calculation, one module instantiated twice and several historical scenarios. These counts are suggested starting points, not fixed requirements.

Acceptance checklist:

- [ ] Construct a typed computational graph with explicit dependencies.
- [ ] Execute it without any UI and export its graph.
- [ ] Save and restore a scenario atomically.
- [ ] Capture intermediate and final results with stable identities.
- [ ] Compare Rust results with the existing R reference implementation.
- [ ] Introduce a deliberate methodology change and identify downstream differences.
- [ ] Verify unrelated nodes remain unchanged in fresh executions.
- [ ] Verify shared nodes execute once per valid context.
- [ ] Instantiate a reusable module twice and compare corresponding outputs.
- [ ] Compare incremental execution against full recomputation.
- [ ] Bind a numerical UI widget to an engine input and verify updates in both directions.

### 13.2 Migration from R

Export representative input scenarios and intermediate/final values from the R prototype, together with type, unit, identity and relevant environment information. Establish explicit R-to-Rust node mappings and numerical comparison policies. Port ordinary computational functions first, then compose them in Graphwright. Review discrepancies with domain experts rather than automatically approving new baselines. Retain the R reference until the migrated model has passed independent validation.

## 14. Risks and open decisions

| Risk / decision | Proposed mitigation or starting point |
|---|---|
| Excessive graph granularity | Meaningful domain-level computations |
| Overengineering | Prove abstractions on real domain models before generalizing |
| Hidden dependencies | Restricted evaluation interface, fresh-run dependency tests |
| Unstable identities | Persistent IDs and explicit migrations |
| Heterogeneous serialization | Type registry and versioned codecs |
| Comparison ambiguity | Domain-specific, versioned policies |
| Memory and snapshot size | Configurable retention, artifact storage and eviction |
| Dynamic graph mutation | Immutable execution revisions |
| Cycles and iterative systems | Reject cycles initially; explicit solver nodes if needed |
| Nondeterminism | Capture seeds, environment and external data |
| Side effects | Separate external actions from pure computations |
| Incorrect baselines | Independent mathematical validation and approval |
| UI coupling | Enforce headless core at crate dependency level |
| Audit requirements | Clarify regulatory, security and retention obligations |

Open questions include actual graph size, value sizes, execution latency requirements, frequency of structural edits, whether input values determine topology, feedback loops, stochastic computations, external data sources, exact reproducibility requirements and desired runtime model editing. These should be investigated using the existing R prototype before finalizing runtime semantics.

## 15. Architectural references

Study OpenMDAO and Modelica for hierarchical computational composition; Bazel and Nix for dependency-driven execution and reproducibility; Salsa for incremental computation; Simulink and LabVIEW for reusable subsystems; Dagster for lineage; Git for reviewable changes; Excel and Shiny for reactive calculation; LLVM MLIR for hierarchical representations and lowering. These are conceptual references, not claims that any one system satisfies all requirements.

## 16. Conclusion

Graphwright should make it possible to execute a model, understand its structure, compose modules, reproduce previous executions, compare heterogeneous results and establish the consequences of changes. The GUI is only one consumer of the engine.

The first priorities are **typed nodes, explicit dependencies, stable identities and execution comparison**. Demonstrate these against a representative subset of the existing R model before investing in sophisticated UI, parallel execution or a generalized modeling language.

The proposed APIs are conceptual and untested. This document is based on the described application rather than an inspection of its source code. It assumes predominantly deterministic, acyclic computations within each execution revision; that assumption and the suggested implementation choices require validation. Graphwright is a working name whose crate and trademark availability have not been verified.
