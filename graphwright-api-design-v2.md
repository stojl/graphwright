# Graphwright — A Module-First Computational API for Rust

**A declarative, typed modeling layer backed by an auditable computational engine**

API design proposal · Companion to [Graphwright architecture](graphwright-architecture.md) · Draft

> Modules contain. Inputs hold state. Nodes compute. References connect.
> The compiler resolves. The DAG determines execution.
> The reconciler preserves compatible state and results as structure changes.

## 1. Purpose

Graphwright should make the computational structure of an analytical application readable directly from its source code. It should be possible to understand what is calculated, which quantities depend on which others, where a calculation belongs, and how repeated components are composed, without reading the engine internals or the underlying mathematics.

The original architecture proposal defines a typed, hierarchical, incremental computational engine with first-class execution comparison and auditability. This document refines its **model-authoring API**, especially the module system, namespacing, repeated module instances, independently editable inputs, aggregation across collections, mutually dependent modules that flatten into an acyclic computational graph, and structural reactivity through reconciliation of immutable graph revisions.

The central design decision is to optimize the API for the person describing the model, not for the person implementing the runtime. Complex Rust machinery should be contained within Graphwright. The domain model should remain recognizable as a model.

All syntax and runtime interfaces in this document are proposed, not implemented or verified Rust code. The macro language is intentionally small; it is not intended to become a general-purpose programming language.

## 2. The desired experience

A complete application should be readable at the architectural level:

```rust
module! {
    pub Model(config specs: Vec<GroupSpec>) {
        pub module assumptions {
            pub input discount_rate: f64 = 0.05;
        }

        pub module market = Market();

        pub module groups = for spec in specs {
            spec.id => Group(market.forecast, assumptions.discount_rate,
                             spec.defaults)
        };

        pub module outputs {
            pub node total: f64 = sum(groups[*].value);
            pub node risk: Risk = aggregate_risk(groups[*].risk);
            pub node table: Table = create_table(groups[*].value);
        }
    }
}
```

A reader can immediately see the hierarchy, the shared assumptions, the repeated computational components and the final aggregations. The number of groups does not affect the readability of the model definition.

This is the design target. There should be no explicit graph indices, edge registration, type erasure, engine lookups, cache management, `Arc`, `RefCell`, lifetime annotations or manual interface assembly in ordinary model code.

## 3. Separate mathematics, computational structure and execution

There are three distinct levels of abstraction.

| Layer | Responsibility | Representation |
|---|---|---|
| Domain mathematics | How a quantity is calculated | Ordinary Rust functions and types |
| Computational structure | Which quantities exist and depend on each other | Declarative module definitions |
| Execution | When values are calculated, reused, stored and compared | Graphwright runtime |

A mathematical function has no knowledge of the engine:

```rust
pub fn present_value(amount: &f64, rate: &f64, years: &u32) -> f64 {
    *amount / (1.0 + *rate).powf(f64::from(*years))
}
```

The function is an ordinary Rust function and can be tested independently. The graph definition describes how it is used:

```rust
module! {
    pub DiscountedPayment() {
        pub input amount: f64 = 100.0;
        pub input rate: f64 = 0.05;
        pub input years: u32 = 10;

        pub node value: f64 = present_value(amount, rate, years);
    }
}
```

Each computational declaration communicates three things: its name, its mathematical implementation and its dependencies. Graph nodes should correspond to meaningful, inspectable domain operations, not individual arithmetic expressions.

The engine can restrict functions to their declared dependency arguments, but Rust cannot enforce arbitrary function purity. External data, random seeds, clocks and relevant configuration should be explicit inputs; hidden side effects and reads are discouraged and should be tested for.

## 4. A module-first architecture

### 4.1 The root is simply a module

There is no need for a separate authoring language for models and submodels. A model is a module used as the root of a compiled graph. Any reusable module can also be instantiated within another module.

```rust
module! {
    pub Comparison(config specs: Vec<GroupSpec>) {
        pub module baseline = Model(specs.clone());
        pub module candidate = Model(specs);

        pub node difference: f64 = subtract(
            baseline.outputs.total,
            candidate.outputs.total,
        );
    }
}
```

Here the two model instances are independent and have their own editable inputs. This is useful for side-by-side calculations within one model. It is not a replacement for the engine's whole-model, cross-execution comparison feature.

The earlier `graph!` macro remains a possible low-level convenience for constructing local graph fragments, but it is unnecessary in the preferred module-first authoring API. `module!` is the primary entry point.

### 4.2 Three ways to create a module

All of these declarations create a namespace in the same organizational tree:

```rust
// Inline organization
pub module assumptions {
    pub input rate: f64 = 0.05;
}

// One reusable instance
pub module asset = Asset(market.forecast, assumptions.rate);

// A keyed collection of reusable instances
pub module assets = for spec in specs {
    spec.id => Asset(market.forecast, assumptions.rate)
};
```

Inline modules act like named blocks. Reusable modules define computational templates with a typed interface. Collections are modules whose children are repeated instances, with typed membership and ordering metadata.

There is no need for separate user-facing concepts such as folder, group, subsystem, submodel and namespace.

### 4.3 Not everything should literally be a module

The useful distinction is between organizational entries and computational values:

- **Module:** a named container of inputs, computations and other modules.
- **Input:** a typed value supplied externally and editable through scenario state.
- **Node:** a typed value calculated from explicitly declared dependencies.

A module need not have one particular value. Treating every node as a module with a single `value` output would add unnecessary indirection (`asset.valuation.value` rather than `asset.valuation`).

Internally, the organizational tree can have a simple recursive representation such as:

```rust
enum Entry {
    Module(ModuleId),
    Input(NodeId),
    Computation(NodeId),
}
```

A separate DAG contains the input and computed nodes and their edges. Modules are not execution boundaries and do not require individual runtimes or caches.

## 5. Defining reusable modules

A module definition specifies its dependencies, local state, internal computations and public interface in one place.

```rust
module! {
    pub Market() {
        pub input historical: HistoricalData;

        node cleaned = clean_data(historical);
        node returns = calculate_returns(cleaned);

        pub node forecast: Forecast = calculate_forecast(cleaned);
        pub node volatility: Volatility = calculate_volatility(returns);
    }
}
```

The `pub` modifier exposes a member through the generated typed interface. Private nodes remain visible to the engine for inspection, caching, provenance and regression comparison; privacy is an API boundary, not a security or audit boundary.

Public computed nodes have explicit result types. Private computed nodes should rely on normal Rust inference where possible; private handles crossing generated construction-phase boundaries may need explicit types until an inference-friendly implementation is verified (see §14.2). This is a deliberate refinement of the earlier unannotated examples: a procedural macro cannot generally determine an arbitrary Rust function's return type when generating a named public struct field.

### 5.1 Incoming dependencies

```rust
module! {
    pub Asset(forecast: Forecast, rate: f64) {
        pub input terms: AssetTerms;

        node cashflows = project_cashflows(terms, forecast);

        pub node valuation: Valuation = value_asset(cashflows, rate);
    }
}
```

The module arguments `forecast` and `rate` represent handles to existing computational nodes, not their current values. The macro turns these into typed node-handle arguments internally.

The local input `terms`, by contrast, creates a new writable node owned by each asset instance.

Incoming dependencies should also be recorded as named interface bindings for graph inspection, without adding artificial computational nodes.

### 5.2 Composition

```rust
module! {
    pub Portfolio(forecast: Forecast, rate: f64) {
        pub module asset_a = Asset(forecast, rate);
        pub module asset_b = Asset(forecast, rate);

        pub node total: Valuation = combine(
            asset_a.valuation,
            asset_b.valuation,
        );

        pub node risk: Risk = assess_risk(total, forecast);
    }
}
```

```rust
module! {
    pub FixedModel() {
        pub input discount_rate: f64 = 0.05;
        pub module market = Market();
        pub module portfolio = Portfolio(market.forecast, discount_rate);

        pub node report: Report = generate_report(
            portfolio.total,
            portfolio.risk,
        );
    }
}
```

There are no manual `connect()` calls. Passing a node reference as an argument is the connection. Multiple consumers of one reference depend on the same computational node.

### 5.3 Mutually dependent modules: apparent feedback

The dependencies between modules can be cyclic even when the dependencies between individual computational nodes are acyclic. Graphwright should explicitly support this distinction. Domain organization must not be constrained by computational execution order.

Consider an economy module that calculates gross income and adjusts it for taxes, and a taxation module that calculates taxes from gross income.

```rust
module! {
    pub Economy(taxes: f64) {
        pub input assumptions: Assumptions;

        pub node gross_income: f64 = calculate_income(assumptions);
        pub node net_income: f64 = subtract(gross_income, taxes);
    }
}

module! {
    pub Taxation(income: f64) {
        pub input rate: f64 = 0.37;
        pub node taxes: f64 = calculate_tax(income, rate);
    }
}

module! {
    pub EconomicModel() {
        pub module economy = Economy(taxation.taxes);
        pub module taxation = Taxation(economy.gross_income);

        pub node report: Report = generate_report(
            economy.gross_income,
            economy.net_income,
            taxation.taxes,
        );
    }
}
```

The parent declares both module instances and their connections without needing to construct either one first. Neither reusable module knows the identity or location of the other.

At the module level, the information flow appears cyclic:

```mermaid
flowchart LR
    E[Economy] -->|Gross income| T[Taxation]
    T -->|Taxes| E
```

Expanding the modules reveals the actual computational graph:

```mermaid
flowchart TD
    subgraph E[Economy]
        A[Assumptions] --> G[Gross income]
        G --> N[Net income]
    end
    subgraph T[Taxation]
        R[Tax rate] --> X[Taxes]
    end
    G --> X
    X --> N
    G --> O[Report]
    X --> O
    N --> O
```

The flattened graph has a valid topological order: inputs, gross income, taxes, net income, report. There is no iteration and no implicit feedback solver. The executor can move between modules as dependencies require.

Changing the tax rate invalidates taxes, net income and report, but not gross income. Caching, impact analysis and earliest-divergence detection operate on the actual node DAG, not the collapsed module dependency graph.

Do not force developers to split `Economy` into artificial before-tax and after-tax modules merely to satisfy builder order. The hierarchy expresses domain ownership; the edges express computation.

### 5.4 Declarations, not instructions

The macro describes a graph rather than a sequence of Rust `let` statements. Forward references to nodes and module members are legal, subject to normal visibility and type rules.

```rust
module! {
    pub Example() {
        pub node result: f64 = multiply(a, b);

        pub input a: f64 = 10.0;
        pub input b: f64 = 20.0;
    }
}
```

The order of computational declarations does not determine execution order. No special `forward`, `recursive`, `bind`, `connect` or `defer` keyword is needed in ordinary model code.

This applies to references within a module, between sibling modules, and between a parent and its children. It does not relax lexical visibility: reusable module definitions still receive external dependencies explicitly through their arguments.

Structural configuration remains construction-time Rust data. Collection membership, instance keys and topology choices must be known before wiring computational dependencies. A reference to a runtime node is not permission to evaluate that node during construction. Forward references are a feature of the computational declaration language, not of arbitrary Rust configuration expressions.

### 5.5 Collect locally, aggregate globally, distribute locally

Repeated groups often need a shared quantity that is itself calculated from the groups' earlier results. For example, each group computes demand, a central calculation determines a common allocation fraction, and each group uses that fraction to compute its allocation. A final total aggregates the allocations.

```rust
module! {
    pub DemandGroup(fraction: f64) {
        pub input population: u32;
        pub input demand_per_person: f64;

        pub node demand: f64 = calculate_demand(
            population, demand_per_person,
        );

        pub node allocation: f64 = allocate(demand, fraction);
        pub node unmet_demand: f64 = subtract(demand, allocation);
    }
}

module! {
    pub AllocationModel(config specs: Vec<GroupSpec>) {
        pub input capacity: f64;

        pub module groups = for spec in specs {
            spec.id => DemandGroup(allocation_fraction)
        };

        pub node total_demand: f64 = sum(groups[*].demand);
        pub node allocation_fraction: f64 = proportion(
            capacity, total_demand,
        );

        pub node total_allocated: f64 = sum(groups[*].allocation);
        pub node total_unmet: f64 = sum(groups[*].unmet_demand);
    }
}
```

For this illustrative proportional allocation policy, `proportion` computes the fraction of total nonnegative demand that can be met by nonnegative capacity, bounded between zero and one (choose zero for zero demand); `allocate` multiplies each demand by that fraction. Domain validation and the allocation policy belong in the ordinary Rust functions, not in Graphwright.

```mermaid
flowchart TD
    subgraph Groups1[Group-local demand]
        A[A demand]
        B[B demand]
        C[C demand]
    end
    A --> D[Total demand]
    B --> D
    C --> D
    D --> F[Allocation fraction]
    K[Capacity] --> F
    subgraph Groups2[Group-local allocation]
        AA[A allocation]
        BB[B allocation]
        CC[C allocation]
    end
    A --> AA
    B --> BB
    C --> CC
    F --> AA
    F --> BB
    F --> CC
    AA --> Z[Total allocated]
    BB --> Z
    CC --> Z
```

The two visual bands represent different computations inside the **same** group instances, not two collections or two separate sets of modules. This simplified diagram omits the unmet-demand branch.

This pattern can repeat several times: local computation → global aggregation → local computation → global aggregation. Each group retains its stable identity, independently editable inputs and cohesive domain structure throughout.

If one group's demand changes, other groups' demand calculations can remain cached, while their allocations may need recalculation because they share the allocation fraction. Independence of local input state does not imply independence of all downstream results. Dependency closure, not module membership, determines invalidation.

### 5.6 Genuine feedback and recursive construction

Not every cyclic-looking declaration can be flattened into a DAG. Distinguish the following cases:

| Pattern | Treatment |
|---|---|
| Mutual references between module instances | Resolve ports and validate actual node edges |
| Forward references within a module | Resolve declared identities, regardless of textual order |
| Parent-child aggregation and redistribution | Expand collection projections, then validate the DAG |
| Recurrence across time | Expand a finite horizon into nodes or use an explicit projection function |
| Same-period cyclic computational dependencies | Reject unless encapsulated by explicit solver semantics |
| Recursive module instantiation | Permit only finite construction, driven by structural configuration; defer general recursion support until needed |

A genuine node cycle has no topological execution order:

```rust
node a: f64 = calculate_a(b);
node b: f64 = calculate_b(a);
```

The compiler must reject it and identify the actual participating node paths (including self-loops), rather than merely report a module-level cycle. For example:

```text
Computational cycle detected (depends-on direction):

    economy.investment
      -> economy.growth
      -> taxation.revenue
      -> economy.investment

No topological execution order exists.
Consider an explicit equilibrium solver.
```

The engine must never silently interpret a cycle as an instruction to iterate until convergence. Such a choice introduces mathematical semantics that are not present in the declaration.

Initially, put genuine iterative systems inside ordinary fallible computational functions:

```rust
module! {
    pub EquilibriumModel() {
        pub input assumptions: Assumptions;
        pub input settings: SolverSettings;

        pub try node equilibrium: Equilibrium = solve_equilibrium(
            assumptions, settings,
        );

        pub node growth: f64 = extract_growth(equilibrium);
        pub node inflation: f64 = extract_inflation(equilibrium);
    }
}
```

Initial conditions, convergence tolerances, iteration limits and any other settings affecting the result must be explicit or recorded as part of the implementation. Preserve convergence diagnostics and failure information. A future solver abstraction could expose iteration history and coupled equations, but is not necessary for the initial module API.

Temporal recurrence is different. For example, `balance[t+1] = balance[t] * (1 + rate[t]) + contribution[t]` is acyclic when expanded over a finite horizon:

```mermaid
flowchart LR
    I[Initial balance] --> B1[Balance 1]
    B1 --> B2[Balance 2]
    B2 --> B3[Balance 3]
    R1[Period 1 inputs] --> B1
    R2[Period 2 inputs] --> B2
    R3[Period 3 inputs] --> B3
```

A single ordinary function returning a time series is preferable when period-level caching and auditing are unnecessary. If individual periods must be inspectable, construct a finite collection of nodes or modules from a known horizon, with explicit dependencies on the preceding period. General recursive instantiation and special temporal syntax are not required initially; the lower-level builder can support finite expansions.

The organizational tree itself must always be finite and acyclic. Two instances referring to each other's outputs is not the same thing as two module definitions recursively instantiating each other forever.

## 6. Namespacing, scope and identity

### 6.1 Source-code namespaces versus model namespaces

Rust's module system continues to organize source code and imported definitions:

```rust
use crate::market::Market;
use crate::portfolio::Asset;
```

Graphwright's module system organizes *instances* in the computational model:

```rust
module! {
    pub InternationalModel() {
        pub module domestic = Market();
        pub module international = Market();

        pub module assets {
            pub input rate: f64 = 0.05;
            pub module bonds = Asset(domestic.forecast, rate);
            pub module equities = Asset(international.forecast, rate);
        }
    }
}
```

The resulting paths include `domestic.forecast`, `international.forecast`, `assets.bonds.valuation` and `assets.equities.valuation`. Moving a Rust definition between files should not change the identity of its instantiated computational nodes.

Definitions can be qualified with ordinary Rust paths to resolve source-level naming conflicts, for example `markets::danish::Market()`.

### 6.2 Lexical scoping

Use local names for members in the current scope and dot notation to access members of another instance.

Inline modules can reference members in enclosing lexical scopes, including forward references. Names are resolved lexically, not by textual declaration order. Reusable module definitions must receive external computational dependencies explicitly through their arguments. They cannot silently access a global graph, a parent module or a hard-coded root path.

The parent decides how its children connect. Children do not need to know about their parents.

Declare names and typed identities before binding computational dependencies. Unknown names, duplicate sibling names, incompatible types and illegal private-member accesses are errors. Forward references and mutual module references are supported; only genuine cycles in the flattened computational graph are rejected. Configuration expressions retain ordinary Rust evaluation and ownership semantics.

### 6.3 Readable paths and persistent IDs

Names are useful for humans; persistent IDs are necessary for reproducibility, comparison and restoration.

```rust
pub node valuation: Valuation @ "asset-npv" = value_asset(cashflows, rate);
```

```rust
pub module asset_a @ "asset-001" = Asset(market.forecast, rate);
```

By default, the local declaration name is the stable key. An explicit `@` annotation decouples the readable name from its stable identity. Renaming `valuation` to `net_present_value` while retaining `"asset-npv"` preserves its logical identity.

A node's persistent identity can derive from a persistent module instance identity and its stable local key. A readable path is separate metadata. Moving an entry across parents requires either preserving an independently assigned persistent identity or an explicit migration. Replacing a calculation with a logically different quantity may also require a new identity.

Transient graph indices and runtime Rust `TypeId` values are not persistent identifiers.

## 7. Module collections: spawning N groups

This is a central abstraction for real analytical applications: a dynamically sized set of independently configurable instances sharing a common computational structure.

### 7.1 Define the template once

```rust
module! {
    pub Group(
        forecast: Forecast,
        shared_rate: f64,
        config defaults: GroupDefaults,
    ) {
        pub input amount: f64 = defaults.amount;
        pub input rate_spread: f64 = defaults.rate_spread;
        pub input years: u32 = defaults.years;

        node projection = project(forecast, amount, years);
        node rate = effective_rate(shared_rate, rate_spread);

        pub node value: f64 = discount(projection, rate);
        pub node risk: Risk = calculate_risk(projection);
    }
}
```

Every group has its own amount, spread, years, projection, rate, value and risk. All groups may depend on the same forecast and base discount rate. The template and mathematical implementations are shared, while local state and intermediate results are independently identifiable.

Ordinary Rust configuration types could be:

```rust
#[derive(Clone)]
pub struct GroupDefaults {
    pub amount: f64,
    pub rate_spread: f64,
    pub years: u32,
}

#[derive(Clone)]
pub struct GroupSpec {
    pub id: String,
    pub defaults: GroupDefaults,
}
```

### 7.2 Instantiate and aggregate

```rust
module! {
    pub Model(config specs: Vec<GroupSpec>) {
        pub module assumptions {
            pub input discount_rate: f64 = 0.05;
        }

        pub module market = Market();

        pub module groups = for spec in specs {
            spec.id => Group(market.forecast, assumptions.discount_rate,
                             spec.defaults)
        };

        pub module outputs {
            pub node total: f64 = sum(groups[*].value);
            pub node risk: Risk = aggregate_risk(groups[*].risk);
            pub node table: Table = create_table(groups[*].value);
        }
    }
}
```

The `for` expression is evaluated during graph construction, not during execution. The expression before `=>` supplies the stable instance key. The expression after it specifies the module definition and its arguments.

`groups[*].value` declares a dependency on every member's public `value` node. It is a typed collection projection, not a general-purpose query over arbitrary graph paths.

```mermaid
flowchart TD
    F[Shared market forecast]
    R[Shared discount rate]
    subgraph G[groups]
        subgraph A[group_a]
            AI[Local inputs] --> AP[projection]
            AI --> AR[rate]
            AP --> AV[value]
            AR --> AV
        end
        subgraph B[group_b]
            BI[Local inputs] --> BP[projection]
            BI --> BR[rate]
            BP --> BV[value]
            BR --> BV
        end
        subgraph C[group_c]
            CI[Local inputs] --> CP[projection]
            CI --> CR[rate]
            CP --> CV[value]
            CR --> CV
        end
    end
    F --> AP
    F --> BP
    F --> CP
    R --> AR
    R --> BR
    R --> CR
    AV --> T[outputs.total]
    BV --> T
    CV --> T
```

The diagram shows the value branch; risk and table consumers are omitted for clarity. This is one DAG with independently owned group nodes and shared upstream dependencies.

### 7.3 Keyed collections, not positional identities

For three groups, the module hierarchy looks like this:

```text
model/
├── assumptions/
│   └── discount_rate
├── market/
│   ├── historical
│   ├── cleaned
│   ├── returns
│   ├── forecast
│   └── volatility
├── groups/
│   ├── group_a/
│   │   ├── amount
│   │   ├── rate_spread
│   │   ├── years
│   │   ├── projection
│   │   ├── rate
│   │   ├── value
│   │   └── risk
│   ├── group_b/
│   │   └── ...
│   └── group_c/
│       └── ...
└── outputs/
    ├── total
    ├── risk
    └── table
```

`groups.group_a.value` and `groups.group_b.value` are different nodes even though they originate from the same template.

A collection should have unique stable keys and a recorded deterministic ordering. Inserting a group before another must not change the latter's identity. Reordering is distinct from renaming or deleting an instance, and affects computations only where order matters (conservatively invalidate ordered aggregations initially).

Use a structured path representation internally, not string concatenation that could become ambiguous when user-supplied keys contain punctuation. Human-readable paths should escape such keys or support bracket notation.

### 7.4 Individual access and wildcard access

Outside the macro, the generated typed interface should behave like a keyed Rust collection:

```rust
let group = model.groups.get("group_b")?;
scenario.set(group.rate_spread, 0.02)?;

for (id, group) in model.groups.iter() {
    let value = execution.get(group.value)?;
    println!("{id}: {value:?}");
}
```

Inside the modeling language:

```rust
pub node total: f64 = sum(groups[*].value);
pub node maximum: f64 = max_value(groups[*].value);
pub node risk: Risk = aggregate_risk(groups[*].risk);
```

A wildcard expands to actual dependency IDs during construction, without implicitly adding a computational node. At execution time a typed adapter resolves those IDs into borrowed values and passes them to an ordinary mathematical function:

```rust
fn sum(values: &[&f64]) -> f64 {
    values.iter().map(|v| **v).sum()
}
```

A function can also accept multiple projections or a mixture of scalar and collection dependencies. Projections over the same collection must use the same recorded ordering.

When group identity matters, a keyed adapter is useful. For example, `keyed(groups[*].value)` could pass borrowed `(key, value)` pairs to a table-building function. The exact spelling of the keyed adapter remains an API decision. A wildcard alone supplies an ordered sequence, not group labels.

Zero instances should be valid unless a model explicitly requires a nonempty collection. Aggregators define their own empty-input behavior: a sum can return zero, while a maximum may need to return an error or `Option`. Missing or failed members must not be silently omitted from an aggregate.

Initially, restrict projections to homogeneous module collections and public, consistently typed member paths. Avoid a general-purpose graph query or implicit broadcasting language.

## 8. Configuration and independent state

A distinction between construction-time configuration and runtime input values is essential.

| Kind of change | Example | Semantics |
|---|---|---|
| Input value | Change group B's amount or rate spread | Scenario transaction and downstream invalidation |
| Methodology as data | Choose a discount method from an enum | Scenario transaction and downstream invalidation |
| Structural configuration | Add a group or change its internal topology | Compile a new graph revision |
| Implementation change | Replace a mathematical function in a software release | New implementation identity and compatible graph revision |

A parameter marked `config` is ordinary Rust construction-time data. It can determine the number of instances, choose definitions, supply stable keys or initialize input defaults. It is not a computational dependency and is not directly editable as scenario state.

Defaults supplied through configuration initialize writable input nodes. They do not overwrite existing scenario values on every execution or rebuild. If configuration data affects a computation's result, introduce it as a declared input or a recorded immutable input rather than capture it invisibly inside a function.

A methodology that does not alter topology can remain ordinary data:

```rust
module! {
    pub FlexibleAsset(forecast: Forecast) {
        pub input method: DiscountMethod;
        pub input rate: f64 = 0.05;

        pub node value: Valuation = calculate_value(forecast, rate, method);
    }
}
```

This works naturally with a dropdown in a UI. A methodology requiring a different graph structure instead belongs to structural configuration and a new graph revision.

## 9. Collections of collections

Recursive modules make multilevel aggregation straightforward. Consider a pension model with companies, employee groups and benefit schemes. Each level can have local inputs and aggregations.

```rust
module! {
    pub Company(config spec: CompanySpec) {
        pub module groups = for group in spec.groups {
            group.id.clone() => EmployeeGroup(group)
        };

        pub node liability: f64 = sum(groups[*].liability);
    }
}

module! {
    pub PensionModel(config spec: ModelSpec) {
        pub module companies = for company in spec.companies {
            company.id.clone() => Company(company)
        };

        pub node liability: f64 = sum(companies[*].liability);
    }
}
```

`EmployeeGroup`, `CompanySpec` and `ModelSpec` are domain definitions omitted here. The same collection construct can be used inside `EmployeeGroup` for benefit schemes.

```text
model/
├── companies/
│   ├── company_a/
│   │   ├── groups/
│   │   │   ├── active_employees/
│   │   │   ├── retired_employees/
│   │   │   └── deferred_members/
│   │   └── liability
│   └── company_b/
│       ├── groups/
│       │   └── ...
│       └── liability
└── liability
```

Each layer provides a meaningful place to inspect results. When the total liability changes, the auditor can navigate to a particular company, then to an employee group and finally to an individual intermediate calculation.

Avoid assuming that all aggregates are sums: a risk aggregation, for example, may require correlations, common scenarios or other explicitly declared dependencies.

## 10. Building, executing and querying a model

Construction must never evaluate computational nodes. It registers their identities, dependencies, operations and metadata, then compiles a validated immutable graph.

A proposed typed runtime interface:

```rust
let (graph, model) = Graph::build(|g| Model::build(g, specs))?;

let mut scenario = graph.scenario();
scenario.set(model.market.historical, historical_data)?;
scenario.set(model.assumptions.discount_rate, 0.05)?;

let group = model.groups.get("group_b")?;
scenario.set(group.amount, 250.0)?;
scenario.set(group.rate_spread, 0.02)?;

// Evaluate only the requested output and its ancestors.
let execution = graph.run(&scenario, model.outputs.total)?;
let total = execution.get(model.outputs.total)?;

// Evaluate all nodes for regression testing and audit.
let full = graph.run_all(&scenario)?;
```

`Graph::build` is an illustrative convenience that wraps construction and compilation. An explicit `ModelBuilder` and `compile()` can remain available at the lower level.

The returned `model` is a generated typed interface to the graph, not the current model data. The graph defines topology; the scenario contains input state; the execution contains values and provenance.

A handle must not silently resolve to a different node when used with an incompatible graph revision. Validate handle ownership and schema compatibility. Reacquire the generated interface after structural changes; use persistent IDs to rebind historical or live references deliberately. Section 11 specifies how structural edits reconcile state and caches across revisions.

## 11. UI integration and live edits

The GUI is a consumer of the same model that batch jobs, tests and command-line tools use. It should not implement computational dependencies or own authoritative model inputs.

### 11.1 Editing one group

```rust
let group = model.groups.get("group_b")?;

engine.transaction(|tx| {
    tx.set(group.rate_spread, 0.03)?;
    tx.set(group.amount, 300.0)?;
    Ok(())
})?;
```

The engine validates both changes and commits them atomically. It records the input revision and determines which downstream nodes are invalid. A live engine may schedule the affected outputs immediately or evaluate them on demand, depending on its policy.

If only group B's spread changes in the example from Section 7, its effective rate and value become dirty, as do the total and table consuming that value. Its projection, risk, and other groups remain valid, assuming the execution context and their dependencies are unchanged. Changing the shared discount rate affects all groups' effective rates and valuations. Changing the market forecast affects all projections and their downstream consumers.

### 11.2 Binding a custom UI

Illustrative UI pseudocode, independent of the GUI toolkit:

```rust
for (id, group) in model.groups.iter() {
    ui.section(id, |ui| {
        ui.input(group.amount);
        ui.input(group.rate_spread);
        ui.input(group.years);

        ui.output(group.value);
        ui.output(group.risk);
    });
}

ui.output(model.outputs.total);
```

The bindings submit commands and observe engine state. They do not store authoritative copies of input values or manually trigger dependent calculations. Temporary editing text, window layout and selected tabs remain local UI state.

A generic engineering UI can instead discover module membership and node metadata dynamically. Useful metadata includes labels, descriptions, validator identities, defaults, input/output roles and type schemas. Private computational nodes remain inspectable according to the application's access policy.

### 11.3 Adding and removing groups: structural reactivity

A live analytical application must react not only to changes in values but also to changes in the model itself. Adding a group is a **structural edit**, not an ordinary input update. It changes the desired module collection and its resolved dependency edges, but it must not reset the rest of the model.

The central idea is **structural reconciliation**: declare the desired structure, compile it, and preserve everything from the previous revision that is still compatible. Rebuilding graph metadata is not the same as recomputing mathematical results.

The `Model` definition in §7.2 already specifies how to construct groups from `specs`. No second construction procedure is needed for an Add group button. The engine changes the authoritative configuration and uses the same definition again.

Illustrative UI pseudocode:

```rust
if ui.button("Add group").clicked() {
    engine.edit(|edit| {
        edit.groups.add(new_group_spec)?;
        Ok(())
    })?;
}
```

Here `new_group_spec` contains a newly allocated persistent key and the initial defaults (see §7.1). A collection editor could also expose `remove(id)`, `rename(id, label)` and `move_before(id, other_id)` operations. Renaming changes a label, not a persistent key.

`edit.groups` is an illustrative configuration-backed editor, not the read-only generated collection of node handles. The engine should keep exactly one authoritative structural configuration. An editable collection requires an explicit mapping to that configuration: a generated editor for simple directly backed collections, or a domain-provided command for arbitrary `for` expressions. The compiler cannot in general invert a Rust expression to determine how its source configuration should be modified. The precise editor-generation API is an open implementation decision.

### 11.4 Structural reconciliation and atomic publication

Start with full topology recompilation followed by reconciliation rather than in-place graph mutation. Build a candidate revision off to the side while the existing graph remains usable.

```mermaid
flowchart TD
    C[Structural edit command] --> S[Candidate structural configuration]
    S --> B[Declare, connect, flatten and validate]
    B --> V{Valid topology?}
    V -->|No| R[Reject edit; retain current revision]
    V -->|Yes| M[Match modules and nodes by persistent identity]
    O[Current graph, scenario and caches] --> M
    M --> P[Preserve compatible inputs and results]
    M --> I[Initialize new inputs and nodes]
    M --> D[Invalidate changed computations]
    P --> T[Validate candidate state and commit atomically]
    I --> T
    D --> T
    T --> N[Publish revision and notify clients]
    N --> E[Evaluate requested dirty nodes]
```

The transaction proceeds as follows:

1. Apply commands to a candidate copy of the authoritative structural configuration. Allocate persistent keys for new instances; do not identify instances by vector position.
2. Compile the candidate topology using the ordinary phased compiler (§14.4). Resolve forward references and expand wildcard dependencies using the candidate collection membership and ordering.
3. Match old and new nodes and modules by persistent identity. Classify them as retained, added, removed or changed, and check type/schema compatibility.
4. Migrate the current scenario: retain compatible inputs, initialize newly introduced inputs, apply explicit migrations where required, and validate the resulting state. Preserve input revisions for unchanged values.
5. Establish cache eligibility for retained nodes, identify changed dependency signatures and invalidate the affected downstream closure. Newly introduced computations start unevaluated.
6. Atomically publish the new configuration, immutable graph, migrated scenario and refreshed typed interface, together with a structural change record. If compilation, migration or validation fails, publish none of them.
7. Notify subscribers of changed membership, input state and affected outputs; schedule evaluation according to the engine's demand policy. Mathematical evaluation errors after publication are execution failures, not automatically a rollback of an otherwise valid topology.

An implementation should serialize edits or use optimistic revision checks at commit time, so that a concurrently submitted input transaction is not lost during compilation. A staged edit based on an outdated revision must be retried, rebased or rejected explicitly.

### 11.5 Preserve identity, state and defaults

Assume the collection initially contains groups A, B and C. Each group has its own persistent instance key and local node keys. Adding D creates only new identities for D; it does not change A, B or C, or the identity of the aggregate.

| Node or module | Before | After adding D |
|---|---|---|
| `groups.a` | A | A |
| `groups.b` | B | B |
| `groups.c` | C | C |
| `groups.d` | Absent | D (new) |
| `outputs.total` | Model / outputs / total | Same identity, changed dependencies |

These IDs are conceptual; their internal representation can be opaque. Paths and display names are independent of identity. Inserting, reordering or renaming an instance must not silently replace it. A logically different new group must not inherit the key of a deleted group; restoring a historical group deliberately is a separate operation.

Suppose the input `rate_spread` defaults to 0.00 for a new group but users have already edited existing groups:

| Group | Before | After | Treatment |
|---|---:|---:|---|
| A | 0.5% | 0.5% | Preserve |
| B | 2.0% | 2.0% | Preserve |
| C | -0.8% | -0.8% | Preserve |
| D | — | 0.0% | Initialize |

**Defaults are initialization rules, not assignments that run every time the graph is compiled.** A changed default alone does not reset a surviving input. An explicit reset or input transaction can do that. Incompatible input schema or constraint changes require a defined migration policy, not silent coercion or data loss. Removed inputs disappear from the active scenario but can remain in historical snapshots, subject to retention policy.

### 11.6 Reuse valid computation results, not just identities

In the simple valuation model (§7.2), adding D does not change the dependencies of A, B or C. If their inputs and execution context are unchanged, their cached projections, effective rates, valuations and risk results remain valid. The shared forecast also remains valid.

```mermaid
flowchart TD
    F[Shared forecast] --> A[A value]
    F --> B[B value]
    F --> C[C value]
    F --> D[D value: new]
    A --> T[Total: invalidated]
    B --> T
    C --> T
    D --> T
    classDef retained fill:#e0eee4,stroke:#6b9b81,color:#243a2d
    classDef added fill:#dce9fa,stroke:#7195bf,color:#24354a
    classDef dirty fill:#fae8cf,stroke:#bd945e,color:#594021
    class F,A,B,C retained
    class D added
    class T dirty
```

The aggregate's persistent identity is unchanged, but its dependency signature has changed:

```text
Before: outputs.total <- [A.value, B.value, C.value]
After:  outputs.total <- [A.value, B.value, C.value, D.value]
```

The risk and table aggregates in §7.2 likewise have changed membership. Only the new group's required nodes and affected consumers need evaluation in this example. Other unrelated outputs need not run.

A cache record is eligible for reuse across revisions only if all relevant validity conditions are established:

| Condition | Why it matters |
|---|---|
| Persistent node identity | Identifies the same logical computation |
| Operation identity and implementation version | Detects changes to the calculation |
| Compatible output type/schema | Prevents invalid reuse or downcasts |
| Resolved dependency identities, ports, membership and ordering | Detects rewiring and changed collection projections |
| Dependency value revisions or exact fingerprints | Detects changes in computational inputs |
| Relevant structural configuration | Accounts for construction-time choices that affect semantics |
| Relevant execution context | Accounts for settings, seeds, external snapshots and environment where applicable |

Include keys in the signature when a keyed adapter supplies keys to the calculation. An initial implementation can conservatively invalidate ordered aggregations on reordering and mark downstream nodes dirty when an upstream signature changes. A later optimization can reuse downstream results when an exact, trustworthy value fingerprint proves that their dependencies did not actually change. Tolerance-based comparison is not a cache-validity test.

Cache eligibility should not require equality of the entire graph revision, since that would prevent reuse across otherwise harmless structural edits. Conversely, matching node IDs alone is insufficient. Preserve the provenance of the original cached execution and record its reuse by the new revision. Unavailable, failed or evicted results cannot be treated as valid cached values.

### 11.7 Structural changes in mutually dependent modules

The aggregation-and-redistribution example (§5.5) is a more interesting case. Adding a group changes total demand and may change the shared allocation fraction, which is consumed by every group. The compiler and reconciler must follow the flattened node DAG rather than invalidate entire modules or assume that existing groups are computationally independent.

```mermaid
flowchart TD
    A[A demand] --> T[Total demand]
    B[B demand] --> T
    C[C demand] --> T
    D[D demand: new] --> T
    T --> F[Allocation fraction]
    K[Capacity] --> F
    A --> AA[A allocation]
    B --> BB[B allocation]
    C --> CC[C allocation]
    D --> DD[D allocation: new]
    F --> AA
    F --> BB
    F --> CC
    F --> DD
    AA --> Z[Total allocated]
    BB --> Z
    CC --> Z
    DD --> Z
    classDef retained fill:#e0eee4,stroke:#6b9b81,color:#243a2d
    classDef added fill:#dce9fa,stroke:#7195bf,color:#24354a
    classDef dirty fill:#fae8cf,stroke:#bd945e,color:#594021
    class A,B,C,K retained
    class D,DD added
    class T,F,AA,BB,CC,Z dirty
```

A, B and C retain their input values and cached demand calculations; D's demand is new. Total demand and the allocation fraction must be reconsidered. All allocations and their consumers are potentially affected. The unmet-demand branch is omitted from the diagram. If exact dependency values are unchanged, later cache optimizations may avoid some recalculation, but correctness takes precedence.

**Modules are units of organization; nodes are units of execution and invalidation.** This principle holds even for structural edits and apparent module-level cycles.

### 11.8 Transactions, live handles and concurrent execution

Structural edits should be batchable:

```rust
engine.edit(|edit| {
    edit.groups.add(spec_a)?;
    edit.groups.add(spec_b)?;
    edit.groups.remove(old_group_id)?;
    Ok(())
})?;
```

One successful transaction produces one published structural revision, not one revision per command. Invalid topology, duplicate IDs, missing required connections or invalid migrated state reject the transaction as a whole. A failed edit leaves the previous model available. The runtime can later support combined structural and value edits as one transaction, for example to add an instance and supply required initial input values together.

The UI observes the new revision and reacquires the generated typed model interface. It should key its local per-group presentation state by persistent group ID so expansion state and selections can survive changes in membership or ordering. Persistent bindings may be rebound by identity and checked for schema compatibility; a removed or incompatible handle must report an error rather than alias a different group. Commands from stale UI views must either resolve safely against the current revision or be explicitly rejected. The read-only interface and structural editor are distinct views of the same model, not independently mutable copies.

Executions already in progress remain bound to their immutable graph and scenario snapshots:

```text
Revision 1: A, B, C     Execution 42 running on revision 1
Revision 2: A, B, C, D  Execution 43 starts on revision 2
```

Execution 42 may finish or be cancelled by policy. It must not publish stale results as authoritative values for revision 2. It may contribute compatible cache entries only after their validity is established. Old snapshots remain auditable according to retention policy.

Store structural transactions with their actor, command, old/new revisions and affected identities. Revision history can support undo and redo later; restoring a deleted group or its values requires an explicit restoration policy and must not be confused with creating an unrelated instance.

### 11.9 Two kinds of reactivity, one engine

| | Value reactivity | Structural reactivity |
|---|---|---|
| Example | Change group B's amount | Add or remove group D |
| Authoritative change | Scenario input transaction | Structural configuration transaction |
| Graph revision | Unchanged | New validated revision |
| Scenario | New input revision | Compatible state reconciled into the new graph |
| Dependency handling | Existing downstream closure | Resolve new edges and invalidate affected closure |
| Execution | Evaluate required dirty nodes | Evaluate new and required dirty nodes |

Both kinds of change are available to UI, CLI and engine-originated commands, and both are auditable. Neither requires domain code to implement its own reactive wiring or cache invalidation.

### 11.10 Implementation strategy

| Approach | Full topology recompilation + reconciliation | Incremental graph mutation/compilation |
|---|---|---|
| Rebuild metadata | Entire candidate topology | Affected portions only |
| Preserve compatible state and caches | Yes | Yes |
| Recompute all mathematical nodes | No | No |
| Validation and rollback | Straightforward with immutable candidates | More complex |
| Recommendation | Initial implementation | Optimize after measurement |

Full topology compilation still has a cost proportional to the graph and its dependency structure; do not assume it is negligible for every workload. Benchmark it against actual model sizes. The public API need not change if incremental compilation becomes worthwhile later.

The first implementation should prioritize the correctness of identity matching, input migration, cache eligibility and atomic publication. In-place mutation of a running DAG would add considerable complexity to forward references, nested collections, wildcard expansion, cycle checks and concurrent execution without improving the model-authoring API.

> Declare the desired structure, rather than instructing the engine how to mutate its existing structure.


## 12. One hierarchy for inspection, persistence and audit

The module hierarchy is valuable beyond model construction. It provides the navigation system for the entire application.

Examples of desired runtime queries:

```rust
let upstream = graph.dependencies(model.outputs.total);
let downstream = graph.downstream(group.rate_spread.node());

let baseline = graph.run_all(&scenario)?;
scenario.set(group.rate_spread, 0.04)?;
let candidate = graph.run_all(&scenario)?;

let differences = baseline.compare(&candidate)?;
let divergences = differences.first_divergences();
```

The module system should also expose a module handle or ID for subtree operations, without introducing a second naming system. A generated module interface could provide `module_id()` for these operations.

```rust
let report = baseline.compare_module(&candidate, model.groups.module_id())?;
```

Comparison must align nodes by persistent identity rather than relying on current paths or positions. The report can distinguish changed values, differences within tolerance, additions/removals, schema incompatibilities, errors and unavailable results. Type-specific comparison policies remain essential for heterogeneous outputs.

The graph inspector should allow modules to be expanded or collapsed, show dependencies crossing module boundaries, inspect internal values and display cache and provenance information. A collapsed module view is a visualization of the node DAG, not a separate execution graph. In particular, contracting groups of nodes into a single visual module can introduce apparent module-level cycles even when the underlying node DAG is acyclic. These are valid models, not compiler errors; expanding the modules must reveal the actual dependency paths (see §5.3).

Illustrative CLI usage:

```bash
graphwright inspect groups.group_b
graphwright inspect groups.group_b.value
graphwright impact assumptions.discount_rate
graphwright diff baseline candidate --module groups.group_b
graphwright graph --format dot
```

Preserve the original architecture's independent model, scenario and execution revisions, versioned schemas, implementation identity, dependency provenance and comparison policies. A structural specification, an input scenario and an execution snapshot are different artifacts.

## 13. The small modeling language

The preferred authoring surface consists of these constructs:

| Syntax | Meaning |
|---|---|
| `module! { pub M(...) { ... } }` | Define a reusable module |
| `input x: T;` | Declare externally supplied state |
| `input x: T = expr;` | Declare state with a construction-time default |
| `node x = f(a, b);` | Declare a private computation with inferred result type |
| `pub node x: T = f(a, b);` | Declare a typed public computational output |
| `try node x = f(a, b);` | Declare a fallible computation |
| `module x { ... }` | Declare an inline namespace |
| `module x = M(a, b);` | Instantiate a reusable module |
| `module xs = for spec in specs { spec.id => M(...) };` | Instantiate a keyed collection |
| `x.y` | Reference a member of an instance |
| `xs[*].y` | Reference a member across all instances |
| `config x: T` | Accept ordinary construction-time data |
| `pub` | Expose a member through the generated interface |
| `@ "stable-key"` | Override the default persistent key |

Public fallible nodes also carry the successful result type, for example:

```rust
pub try node solution: Solution = solve_equilibrium(cashflows);
```

The mathematical function returns `Result<Solution, SolverError>`. The engine records failures and blocks dependent computations rather than silently providing stale results. A normal node returning a `Result` as a domain value is a different declaration; the explicit `try` modifier determines engine error handling.

Computational declarations support forward references without new keywords; the compiler resolves them before validating the node DAG. The exact grammar can be refined during prototyping. Initially, dependency arguments should be restricted to named handles, member paths and explicit collection projections. Arbitrary Rust expressions are allowed for construction-time configuration/defaults, not for untracked runtime dependency reads. Ordinary mathematical Rust functions are unrestricted by the macro grammar.

## 14. How the Rust implementation could work

### 14.1 Typed handles over a heterogeneous runtime

```rust
pub struct Node<T> {
    id: NodeId,
    marker: PhantomData<fn() -> T>,
}

pub struct Input<T> {
    node: Node<T>,
}
```

These handles identify computational values but do not contain the values themselves. The eventual handle representation should include or otherwise validate graph ownership. Implement `Copy` and `Clone` without imposing those requirements on the domain value `T`, if the selected identifier representation allows it.

The engine can use type erasure (such as `Arc<dyn Any + Send + Sync>`) to store heterogeneous values, plus typed adapters and checked downcasting at execution time. Persistent schemas and codecs require a registry separate from runtime `TypeId`.

### 14.2 The generated module interface

For example:

```rust
module! {
    pub Market() {
        pub input historical: HistoricalData;
        node cleaned = clean_data(historical);
        pub node forecast: Forecast = calculate_forecast(cleaned);
    }
}
```

Could generate an interface and two internal construction phases conceptually like the following (illustrative builder methods, not an implemented API):

```rust
pub struct Market {
    pub historical: Input<HistoricalData>,
    pub forecast: Node<Forecast>,
    module_id: ModuleId,
}

// Internal handles, including private nodes needed for wiring.
struct MarketDeclared {
    interface: Market,
    cleaned: Node<CleanedData>,
}

impl Market {
    fn declare(g: &mut Scope<'_>) -> Result<MarketDeclared, BuildError> {
        let interface = Market {
            historical: g.input::<HistoricalData>("historical")?,
            forecast: g.reserve::<Forecast>("forecast")?,
            module_id: g.module_id(),
        };
        let cleaned = g.reserve::<CleanedData>("cleaned")?;
        Ok(MarketDeclared { interface, cleaned })
    }

    fn wire(g: &mut Scope<'_>, d: &MarketDeclared) -> Result<(), BuildError> {
        g.define1(d.cleaned, d.interface.historical.node(), clean_data)?;
        g.define1(d.interface.forecast, d.cleaned, calculate_forecast)?;
        Ok(())
    }

    pub fn module_id(&self) -> ModuleId {
        self.module_id
    }
}
```

The public interface is available before its computations are wired, which is essential for mutual module references. `reserve` creates a typed node identity; `define1` attaches its dependencies and operation. Neither evaluates a computational value.

This example names `CleanedData` in an internal struct for clarity. A procedural macro cannot discover that type from an arbitrary function signature. The implementation must therefore prototype inference-friendly local reserved handles and wiring callbacks, or require explicit result types for private nodes whose handles must cross construction phases. Public result types remain explicit. Do not promise unrestricted private-node inference until this has been verified in Rust.

The generated root `build` convenience can wrap the declaration and wiring phases and return the public interface after successful construction. Nested modules use the phased protocol rather than completing a child before its siblings exist.

The macro removes repetitive interface declarations, lifetimes, builder calls, error propagation and return-value assembly. The generated concrete fields are intended to support Rust type checking and IDE autocomplete (actual IDE behavior should be tested).

An inline public module requires a generated named interface type too. A public collection can use a generated `ModuleCollection<Group>` type with keyed lookup and iteration. Explicit public output types make these interface-generation steps tractable.

### 14.3 Registration and adapters

Start with a small typed builder that can reserve identities and define zero-, one-, two- and several-argument computations. A one-step convenience for already available dependencies may look like:

```rust
pub fn compute2<A, B, O, F>(
    &mut self,
    key: &str,
    a: Node<A>,
    b: Node<B>,
    function: F,
) -> Result<Node<O>, BuildError>
where
    A: Value,
    B: Value,
    O: Value,
    F: Fn(&A, &B) -> O + Send + Sync + 'static;
```

The registration function records dependency IDs and wraps the typed function in an erased execution adapter. Internally, the equivalent two-phase `reserve::<O>` and `define2` operations must support attaching a definition to an already declared output handle. The repetitive functions can be generated internally. Favor simple domain code over elegant but unnecessarily complicated generic internals.

Collection projections need adapters that expand ordered dependency IDs and assemble borrowed slices at execution time. Mixed scalar/collection arguments and multiple collections must also be supported. A small dependency-adapter abstraction (for example typed single and many descriptors) may become preferable to generating every combination of arity and collection shape; prototype this before committing to an internal trait design.

Input handles can be converted to read-only node handles by the macro and/or typed registration traits. The type checker should enforce dependency and output compatibility. Diagnostics should point back to the model declaration where practical.

### 14.4 Module construction and namespacing

A declaration such as:

```rust
pub module economy = Economy(taxation.taxes);
pub module taxation = Taxation(economy.gross_income);
```

cannot expand into sequential, fully completing `Economy::build` and `Taxation::build` calls. Instead, construction separates allocating identities from registering edges.

```mermaid
flowchart TD
    C[Structural configuration] --> D[Declare finite module tree and typed identities]
    D --> W[Wire operations and bind incoming ports]
    W --> F[Resolve aliases and expand collection dependencies]
    F --> V[Validate flattened node DAG]
    V --> G[Immutable compiled graph]
    G --> X[Execute against scenario]
```

1. **Declare:** Evaluate structural configuration and allocate the finite organizational tree, stable module and node identities, public interfaces, and typed incoming port placeholders. For collections, enumerate keys in the recorded order and make the collection's member interfaces available before resolving computational arguments.
2. **Wire:** Resolve lexical references, bind incoming ports to existing typed node identities (including forward references) and register computational operations and argument dependencies. No value reads are allowed.
3. **Flatten:** Resolve port aliases to their ultimate computational node identities and expand wildcard projections into ordered dependency edges. Ports are interface metadata, not extra cached values or execution nodes. Preserve mappings back to the original module bindings for inspection.
4. **Validate:** Reject unknown or unbound references, alias cycles without an underlying value, duplicate keys, type mismatches, missing or multiply defined reserved nodes, and actual computational cycles. Topologically sort the flattened node graph; do not topologically sort modules as a prerequisite. Required scenario input values are checked when preparing execution, not assumed to be available at structural compilation.
5. **Execute:** Publish the immutable graph only after validation succeeds. Execute and cache individual nodes in dependency order against the selected scenario revision.

The declaration phase must not need a computational argument's current value or an already completed sibling module. Structural configuration expressions and defaults must be evaluable independently; ordinary Rust ownership rules still apply. The implementation may use typed unbound ports, deferred wiring callbacks or a typed intermediate representation. These are internal alternatives, not extra user-facing syntax.

As a minimal implementation, explicitly typed reserved handles can prove the declare/wire protocol first. Then add inference for private declarations, nested interfaces and collection expansion. The lower-level builder should expose equivalent reservation and definition operations for advanced users.

Compilation should retain the association between each computational node, its owning module instance, its definition and its original interface bindings. Report cycles using readable node paths and, when practical, the source spans of the declarations. Strongly connected components or a DFS cycle trace can locate real cycles after alias resolution.

The graph compiler is responsible for making the declarative API possible; the executor remains a conventional DAG executor.

### 14.5 Keep the macro a declarative front end

Avoid transforming arbitrary Rust function bodies into computational graphs. That would turn Graphwright into a compiler for a subset of Rust and make control flow, captures, error handling and hidden dependencies much harder to reason about.

The preferred syntax calls named mathematical functions with visible dependencies. Do not rely on reactive `.get()` calls inside arbitrary closures, overloaded arithmetic on graph handles or hidden root lookups. A small explicit dependency language is more aligned with the purpose of the project.

Maintain a conventional builder escape hatch for unusual dynamic construction or cases the macro does not yet support. It must produce the same validated representation as the declarative API, not a separate execution system.

### 14.6 A reconciler between compilation and execution

Keep graph compilation independent of scenario migration and cache management. The compiler returns a validated candidate topology; the reconciler compares it with the current revision, prepares compatible state and cache mappings, and supplies a candidate runtime revision for atomic publication (§11.4–11.10).

```mermaid
flowchart TD
    M[Declarative module definitions] --> C[Graph compiler]
    S[Structural configuration] --> C
    C --> R[Graph reconciler]
    O[Current immutable revision, state and caches] --> R
    R --> P[Atomic revision publication]
    P --> D[Immutable computational DAG and scenario]
    D --> E[Incremental executor]
```

A stable-ID index maps identities to revision-local graph indices. Reconciliation can use that index, resolved operation/dependency signatures and input schemas to match entries without retaining stale references into the previous topology. Build fresh revision-local dependency lists and share compatible immutable values, for example through `Arc`, inside the runtime. Do not expose revision-local indices or ownership machinery to the model author.

The edit interface operates on configuration, not the DAG. For directly backed collections, a typed editor can be generated or implemented using the model's configuration schema; other structural transformations require explicit domain commands. Both use the same compile/reconcile/publish path. The exact editor types, cache signature representation and concurrency protocol need prototyping.

## 15. Persistence and implementation identity

The same declarative model can construct a graph dynamically from a serializable structural specification. Initially, persist the configuration plus the identity/version of the Rust model definition; reconstruct the graph using compatible compiled code. This is simpler than attempting to serialize arbitrary Rust functions or closures. Persist structural revisions and scenario revisions distinctly but record their association, along with structural edit history, identity mappings and migration decisions. Cache reuse across structural revisions must retain original result provenance (§11.6).

If future requirements include editing and executing arbitrary compositions without recompiling Rust code, introduce a registry of named, versioned module and computation implementations with explicit serialized bindings. The current macro is compatible with that direction, but does not itself solve it.

For cache correctness and auditability, function pointers and Rust source names alone are not sufficient long-term implementation identifiers. Record a build version and registered operation/schema versions, as appropriate. Reusing an old identity for a fundamentally different computation should be an explicit, reviewed migration decision.

## 16. Suggested implementation sequence

The first milestone should be a vertical slice proving that the desired API is practical, not a complete generalized graph engine.

| Stage | Deliverable | Acceptance criterion |
|---|---|---|
| 1 | Minimal typed builder and executor | Reserve and define typed nodes, validate flattened DAG, reject true cycles, evaluate shared nodes once |
| 2 | `module!` with inputs, nodes, forward references and public interfaces | A real domain model can be written without manual handle structs; declaration order does not determine execution order |
| 3 | Nested modules, phased construction, lexical scoping and stable IDs | Mutual module references flatten into a valid DAG; identical local names coexist in separate instances |
| 4 | Keyed module collections and wildcard projections | N independently configurable groups with typed fan-in, stable ordering and aggregate-then-redistribute dependencies |
| 5 | Scenarios, snapshots and comparisons | Historical intermediate and final results can be aligned and compared |
| 6 | Incremental evaluation and transactions | Editing one group does not recompute unrelated nodes; full runs agree with incremental runs |
| 7 | Structural reconciliation and transactions | Adding/removing a group preserves compatible state and valid caches; changed wildcard edges invalidate only affected nodes; invalid edits roll back |
| 8 | UI bindings and graph inspector | UI and headless clients use the same commands, queries and model metadata |

This is an API-focused sequencing refinement of the original architecture roadmap, not a replacement for its audit, regression, persistence or reproducibility requirements. Capture basic provenance and execution counts from the beginning.

### Proof-of-concept acceptance checklist

- [ ] Define a reusable module with public and private nodes in one declaration.
- [ ] Use ordinary Rust functions for the mathematics and test them independently.
- [ ] Create a root module with an inline namespace and nested reusable instances.
- [ ] Resolve a forward reference to a later input or node without evaluating during construction.
- [ ] Compile the mutually dependent Economy and Taxation modules and verify the actual node-level topological order.
- [ ] Reorder computational declarations and verify equivalent resolved topology and stable identities.
- [ ] Reject a true node cycle, a self-loop and an unresolved port alias cycle with useful diagnostics.
- [ ] Change the tax rate and verify gross income remains cached while net income and report are invalidated.
- [ ] Spawn a keyed collection of N groups with different defaults.
- [ ] Share an expensive upstream computation across all groups.
- [ ] Aggregate scalar and heterogeneous group outputs through typed wildcard projections.
- [ ] Aggregate group demand, redistribute a common allocation fraction to those same instances, and aggregate allocations; verify cross-group invalidation and capacity conservation for the illustrative policy.
- [ ] Verify deterministic collection ordering and behavior for an empty collection.
- [ ] Edit group B's inputs and verify that unaffected groups retain their values and cached results.
- [ ] Edit a shared input and verify the appropriate cross-module invalidation.
- [ ] Add a group after manually editing existing inputs; verify only new inputs receive defaults and all surviving compatible inputs retain values and revisions.
- [ ] Verify adding a group expands wildcard dependencies and reuses unaffected local/shared computations while invalidating dependent aggregates; compare against a clean full execution.
- [ ] Add a group to the aggregate-and-redistribute model; verify existing demand caches survive and shared allocation consumers are invalidated correctly.
- [ ] Remove, rename and reorder groups; verify stable identities, historical records, deterministic projection ordering and correct invalidation of ordered aggregates.
- [ ] Change a dependency edge, operation version or relevant configuration without changing a node ID; verify stale cached values are not reused.
- [ ] Batch several structural edits; verify atomic publication of a single revision and complete rollback on invalid topology or incompatible state migration.
- [ ] Edit inputs concurrently with a structural transaction; verify no committed input update is lost.
- [ ] Complete an old execution after a new revision is published; verify it cannot overwrite the current results and only compatible cache entries can be reused.
- [ ] Refresh or rebind typed UI handles after structural edits; verify removed or incompatible handles fail safely.
- [ ] Reject invalid topology, type mismatches, missing required inputs and duplicate keys.
- [ ] Compare full and incremental executions, including private intermediate nodes.
- [ ] Save and restore a scenario and compare two software/model revisions.
- [ ] Verify that UI bindings need no custom computational dependency logic.
- [ ] Ask a domain developer unfamiliar with the runtime to explain the model's information flow from its source.

## 17. Open design decisions

The following choices remain proposals and should be tested against a representative subset of the existing R application:

- Exact macro grammar, diagnostic quality, generated interface types and Rust IDE support.
- Typed reservation and wiring strategy, inference for private nodes across phases, alias resolution and useful source-level cycle diagnostics.
- Whether finite recursive instantiation or explicit temporal/solver constructs are needed beyond ordinary Rust functions and the builder escape hatch.
- Whether named module arguments should complement positional arguments for large interfaces.
- The internal typed adapter design for mixed scalar and collection dependencies.
- Keyed projection syntax and ordering semantics for aggregations.
- How structural conditional composition and more complex dynamic construction fit the builder escape hatch.
- Input metadata syntax, validation, defaults and state migration policy.
- Persistent identity assignment for module moves, replacements and retired keys.
- Operation registry and serialization format for future runtime-editable compositions.
- Configuration-backed collection editor generation versus explicit domain commands; typed handle rebinding, conflict resolution for concurrent edits and undo/redo restoration semantics.
- Cache signature/version policies across structural revisions, exact-value reuse optimizations and migration validation rules.
- Graph and snapshot size, compilation performance, concurrency, error reporting, caching and audit retention requirements.

These are implementation and policy decisions, not reasons to expose more machinery in ordinary model code. The modeling syntax should expand only in response to demonstrated domain needs.

## 18. Conclusion

Graphwright should be a **declarative computational modeling layer embedded in Rust, backed by an auditable execution engine**.

A module is the universal organizational unit. It can contain local inputs, meaningful computations, nested modules and keyed collections of independently configurable instances. Dependencies connect those values across namespaces, while wildcard projections make aggregation across repeated structures explicit and concise. Forward references and mutual module dependencies let the hierarchy reflect domain ownership, even when execution must move back and forth across module boundaries. The compiler resolves the declarations into a validated node DAG; actual computational feedback requires explicit mathematical solver semantics.

Mathematical functions remain ordinary Rust. Scenarios hold authoritative state. Executions record what happened. Stable identities support persistence, impact analysis and differential debugging. The UI is simply another client of the same model. Structural reactivity follows the same declarative philosophy: compile the desired topology, reconcile compatible state and cached computations, and publish a new immutable revision atomically. Adding or removing groups must never reset unrelated state or force unrelated computations to rerun.

The goal is not merely to write less code. It is to make the code communicate the computational structure without requiring the reader to understand the infrastructure.

> Someone unfamiliar with Graphwright should be able to read a model definition and understand its information flow. Someone unfamiliar with the mathematics should still be able to understand its computational structure.

That is the acceptance criterion for every addition to the public API. The organization of a computational model should never be constrained by the order in which its calculations must be performed.
