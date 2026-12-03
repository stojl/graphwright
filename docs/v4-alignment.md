# Graphwright v4 alignment

The [v4 design](../graphwright-api-design-v4.md) is the specification. The
baseline was `1068283` on `main`. The worktree already replaced the earlier
design documents with v4. Rust 1.100.1 passed formatting, all-target checks,
strict Clippy, 15 integration tests, and four doctests before the refactor.

## Implementation decisions and status

| Area | Classification | Implemented behavior |
|---|---|---|
| Workspace and topology | Keep, adapt | The core and proc-macro crates share one immutable compiled representation. Typed reservations, port flattening and cycle paths remain. A process-owned graph revision ID identifies each compilation. The description fingerprint identifies recorded topology independently of input labels and descriptions. The graph exposes unique scheduler predecessors and separately keeps ordered arguments and projections. |
| Values and capabilities | Replace, adapt | Domain types explicitly implement the immutable `Value` contract. Primitives and common immutable containers have library implementations. Checked erasure, optional codecs, and typed fallible errors remain. Application codecs and typed domain comparators are registered independently. Built-in comparisons use exact value equality with a documented floating-point NaN policy. |
| Scenario state | Refactor, implement | `Engine` compiles models and owns the cache. `Scenario<M>` holds typed interfaces, configuration, graph and committed slots. Transactions stage writes, clears and resets, then validate the candidate. A missing slot differs from a present domain `None`. Readiness queries inspect potential requirements. `Session<M>` provides optional optimistic publication. |
| Cache and execution | Replace, adapt | Every successful cache entry is scoped to a model lineage and keyed by its compiled operation signature, relevant configuration, ordered dependency occurrences and execution context. Runtime IDs use a process epoch and a checked monotonic allocator. On-demand execution deduplicates canonical work within a request. Failed and blocked nodes are recorded independently of other branches. Partial runs retain their targets by default and can retain all contents or evidence. The cache has a configurable entry limit and explicit eviction. |
| Modules and collections | Adapt, implement | The macro and the builder implement a shared module declaration and binding protocol. Both use typed ports, reusable instances, constants and aliases. The macro supports lexical scope, qualified Rust operation names, explicit result types, mutually dependent modules, and forward references. Ordered and keyed projections preserve their own membership, ordering, keys and argument boundaries. Key expressions are captured once before wiring. |
| Reconciliation | Adapt | A candidate graph is compiled, matched by stable identity and schema, initialized and validated before the new scenario is returned. Committed values and missing states survive compatible edits. The report identifies rewires, changes in implementation or schema, collection changes, and metadata edits. Retired keys require deliberate restoration. Cache validity follows semantic signatures. |
| Conditional demand and audit | Implement, adapt | The compiler validates the potential DAG including every arm. The executor demands the selector and selected arm and records the actual dependencies and producer versions. Node-level diagnostics accompany values and preserve their content on reuse. Graph inspection, scenario input comparison, and execution comparison distinguish structure, implementation, outcome and value changes. Divergence frontiers use each execution's recorded edges and show evidence gaps. |
| Domain examples | Implement | The portfolio uses validated types for annual payments, rates and projection lengths and exercises cashflow projection, shared market inputs, stress, structural edits, comparison and persistence. Solar Lab uses distinct typed quantities, owns the conversion formulas and supplies display units in the browser. The reserve example unrolls keyed recurrence. The Economy/Taxation and allocation test models exercise mutual composition and aggregate redistribution, including shared dependency recalculation. The available Graphwright checkout contained the solar example and no R model source. |
| Scenario persistence | Adapt, implement | Strict artifacts carry configured module membership, lineage, model and module schema versions, committed input records, optional content-addressed external references and upgrade history. Restore assigns fresh runtime occurrences and checks membership, declared schema identities and candidate relationships. Domain codecs construct validated values, and ordinary Rust migrations interpret earlier representations. Root migrations transform saved configuration and records. Module migrations run per instance in stable order after candidate compilation. Upgrades report retained, transformed, defaulted and obsolete records. Save uses atomic file replacement. A checked-in historical fixture and reviewed manifest run in workspace CI. |
| Historical evidence | Keep, isolate | Portable snapshots and the topology, impact and comparison CLI remain available. Historical producer IDs outside a snapshot can be enumerated as external evidence. The `LiveHistory` adapter preserves event and checkpoint workflows for the solar example. It shares the compiler and executor with the snapshot API. Direct graph execution methods and the old active-state `Engine` API were removed. |
| UI and higher-level services | Implement, defer | Browser code remains in the solar example with a dev-only dependency. The executor stays synchronous and headless. Entry limits, signature precompilation, optimistic publication, and bounded parallel scenario sweeps are implemented. Within-run parallel scheduling, in-flight sharing, cooperative cancellation and byte budgets follow evidence from larger workloads. |

The implementation proceeded from graph ownership, values and full cache keys
to immutable state and validation. Module and keyed authoring expanded on those
contracts. Structural editing adopted the same reconciler before conditional
demand and configured persistence were added.

## API refinements and limits

- Aliases use `alias name: T = target`. Explicit alias types let the compiler
  reserve aliases before their targets are resolved, including through alias
  chains and across module interfaces.
- Ordered projections pass borrowed values. Both projection forms record
  member keys in their descriptors, so membership remains observable in graph
  signatures even when a projection resolves through shared aliases.
- Graphwright treats a stable key as a domain identity. A readable collection
  name also participates in the inspection path, so sibling readable paths
  must be unique. Use distinct keys when a module template changes meaning.
- A recompiled constant receives a fresh occurrence. Exact equivalence
  registration for constants is a potential optimization. The cache and
  comparison policies have separate validity rules.
- Saved execution evidence uses format 2 for comparison. Earlier snapshots can
  be inspected as historical evidence. A current comparison requires the
  declared value contracts used by the new format. Strict scenario records
  reject unknown fields, including superseded unit annotations. To bring such
  a record forward, read it with a domain-owned legacy DTO and explicitly write
  the new value schema and payload. The historical account fixture uses the
  supported scenario record shape. Earlier live checkpoints also remain
  inspectable. Reopen them with the compiler build that wrote their fingerprint.
- Custom values compare through the registered Rust comparator. A standalone
  saved comparison can decode built-in schemas. A saved comparison with
  application code can supply the graph and use its registered codecs and
  comparators. Manifests include encoded defaults and constants when available.
- The default build label is the model crate name and package version. For
  historical release comparisons, supply a build identity that covers the
  transitive implementation. Captured builder parameters must be represented
  exactly by registered operation configuration. Scenario restoration recovers
  state under the approved schema, with numerical and exact reproduction
  dependent on the recorded implementation, context and external artifacts.
- Rust operations supply typed errors with `try node` and structured successes
  with the builder reporting adapters. Reporting syntax, private result
  inference, field convenience and named or bundled ports remain optional
  ergonomic work. Conditional branches use Rust exhaustiveness checking.
- Root configuration is cloned as an isolated value before candidate edits.
  Module construction arguments can be consumed without cloning. Configuration
  and operation authors are responsible for deterministic semantics.
- Workspace CI checks one reviewed manifest and historical fixtures. Libraries
  with topology that varies across configuration should select and review
  additional representative manifests. Byte counts for arbitrary domain values
  and provenance retention across multiple separately archived executions
  require application policies.

## Section 17 acceptance evidence

| Contract | Evidence |
|---|---|
| 17.1 authoring and compiler | `module_api` covers lexical scope, declaration reordering, mutual Economy/Taxation dependencies, shared projections and compiler rejection paths. `v4_snapshots` covers macro/builder description equivalence, embedding both template types, construction-only evaluation of non-cloneable nested configuration keys, keyed cross-member alias cycles, independent projections and read-only aliases. Compile-fail doctests check type errors, private cross-module access, explicit value opt-in and illegal alias writes. |
| 17.2 state, cache and execution | `v4_snapshots` covers branch isolation, typed revision ownership, missing versus domain absence, candidate validation, ordered and repeated arguments, conditional work and evidence, cache eviction, unregistered opaque values, diagnostics and historical freshness. `module_api` exercises shared predecessor reuse and cross-group allocation. `audit` exercises context invalidation and original typed failure details. In-flight sharing and cancellation are deferred capabilities. |
| 17.3 structural reconciliation and evolution | `reconciliation` verifies retained versions, unchanged local cache reuse, aggregate invalidation, order and label changes, display-only label and description edits, retired keys, failed edits and live races. `v4_snapshots` verifies typed combined initialization, original state retention, cache-safe rewiring, and publication against the expected scenario. `v4_persistence` checks strict membership, value and missing-state restore, domain codec rejection and explicit schema migration, historical fixtures, artifact validation, duplicate records, ambiguous upgrades and atomic file replacement. |
| 17.4 incremental equivalence | Seeded tests compare cache-backed and independently cache-free evaluations through value edits, scenario forks, rewiring, collection addition and removal, reordering, cache eviction and conditional changes. They check values, diagnostics, failed and blocked outcomes, and actual dependencies. A separate bounded sweep test checks ordered case results and fresh evaluation equivalence. The release portfolio benchmark independently checks the numerical result after adding a group. |

## Validation commands

- `cargo fmt --all -- --check`
- `cargo check --locked --workspace --all-targets`
- `cargo test --locked --workspace`
- `cargo clippy --locked --workspace --all-targets -- -D warnings`
- `RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps`
- `cargo run --locked --example portfolio` and `cargo run --locked --example reserve_rollforward`
- `cargo bench --locked --bench portfolio`
- Solar Lab smoke test with HTTP 200 from its page and evaluation endpoint

The benchmark uses 30 companies and 40 groups per company. It measures
compilation, a cold request, repeated warm requests, a rate stress, full
recompilation and reconciliation, and incremental evaluation after adding one
group.

One local optimized run completed compilation in about 60 ms, cold evaluation
in 27 ms, and warm evaluation in 17 ms. After adding a group, 2,430 nodes reused
results in the 4,841-node graph. The incremental request took about 16 ms and
agreed with a clean evaluation. These timings describe one workload on the
development machine.

## Next steps

1. Profile a representative model with larger values and longer operations.
   Measure time spent in domain operations and executor overhead, cache reuse
   under overlapping requests, and memory held by the cache and retained
   executions.
2. Use those measurements to prioritize within-run parallel scheduling,
   in-flight deduplication, or byte-based retention. When adding cooperative
   cancellation, test that cancelling one request leaves shared work available
   to other requests.
3. Add reviewed manifests for more representative configurations and extend
   migration fixtures as the model and module schemas evolve.
