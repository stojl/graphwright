# Graphwright — Core API Design v4

**A module-first, typed computational modeling layer for Rust, with incremental execution and auditable state.**

Status: design proposal, superseding `graphwright-api-design-v3.md` for the core API. All API signatures and macro syntax are proposed; they are not claims of implemented or compiled Rust code.

> Modules contain. Inputs hold state. Nodes compute. References connect.  
> Values are immutable. Executions are isolated. Results carry provenance.  
> The compiler resolves. The DAG determines execution. The reconciler preserves compatible state.

## 1. Purpose and scope

Graphwright makes the computational structure of an analytical application readable directly from its Rust source. It should be possible to understand what is calculated, which quantities depend on which others, where a calculation belongs, and how repeated components are composed, without reading the engine internals or the underlying mathematics.

The library is intended for models such as pension liabilities, financial projections, allocation systems and economic calculations, where independently editable assumptions, repeated entities, reproducible scenarios and explanations of differences matter.

**Graphwright understands computational structure, not the meaning of computational values.** Ordinary Rust domain types and functions define units, dimensions, currencies, value ranges and individual value invariants. Prefer strongly typed newtypes with validated constructors and deserialization. Express conversions in ordinary Rust domain functions. An exchange rate used in a currency conversion is an explicit dependency of that operation.

Three layers remain distinct:

| Layer | Responsibility | Representation |
|---|---|---|
| Domain mathematics | What values mean, which individual values are valid and how quantities are calculated | Ordinary Rust functions and types |
| Computational structure | Which quantities exist and how they depend on each other | Declarative modules or typed builder |
| Execution | When values are evaluated, reused, retained and compared | Graphwright core |

### 1.1 Scope decisions

The initial product is a **headless library**, not a UI framework. The core includes typed model construction, structural and cross-input validation, execution, immutable scenarios, incremental caching, structural reconciliation, graph inspection and execution comparison. Persistence and migration contracts are defined now but their full tooling follows a working core. Scenario sweeps are a thin service on top of the core.

No egui integration, Studio, widget bindings, generic form generators or rendering lifecycle are required for v4. A future UI can consume snapshots and submit the same commands as tests or CLI clients without special execution semantics.

The following are explicitly not initial goals: arbitrary Rust-to-graph compilation, general dynamic dependency discovery, implicit feedback iteration, distributed execution, arbitrary user-programmable serialized graphs, automatic differentiation, a general query language or a migration DSL.

### 1.2 Design invariants

| Invariant | Contract |
|---|---|
| Identity | A persistent identity never silently becomes a different logical entity. |
| Immutability | Published computational values do not observably mutate. |
| Dependency completeness | Every semantic dependency is a declared argument, recorded immutable configuration or explicitly tracked context. |
| Snapshot isolation | An evaluation observes one immutable graph/scenario pair. |
| Cache soundness | A reused value is valid under the operation's declared reproducibility and cache contract. |
| Atomicity | A failed state or structural transaction publishes no candidate state. |
| Freshness | Results are tagged with their originating snapshot; old results cannot be mistaken for current ones. |
| Reconciliation | Compatible surviving inputs retain committed values, not newly evaluated defaults. |
| Failure isolation | Independent requested branches may finish despite other branches failing. |
| Auditability | Every retained result identifies its origin, operation, inputs and dependency versions. |
| Front-end equivalence | Macro and builder produce the same validated representation. |
| Incremental equivalence | Cached and clean executions agree for deterministic operations in the same relevant context. |

The guarantees depend on the domain author honoring the documented value and operation contracts. Rust alone cannot prove mathematical purity or absence of interior mutation.

## 2. The desired authoring experience

A complete model reads like a description of its information flow:

```rust
module! {
    pub Portfolio(config specs: Vec<GroupSpec>) {
        pub module assumptions {
            pub input discount_rate: DiscountRate =
                DiscountRate::from_fraction(0.05).expect("valid default discount rate");
        }

        pub module market = Market();

        pub module groups = for spec in specs {
            spec.id.clone() => Group(
                market.forecast,
                assumptions.discount_rate,
                spec.defaults,
            )
        };

        pub module outputs {
            pub try node total: CurrencyAmount = sum_amounts(groups[*].value);
            pub node risk: Risk = aggregate_risk(keyed(groups[*].risk));
            pub node table: Table = create_table(keyed(groups[*].value));
        }
    }
}
```

The `Group`, `Market` and mathematical functions are ordinary domain definitions. No graph indices, cache keys, edge registrations, engine lookups, lifetimes or manual handle assembly should appear in normal model declarations.

A mathematical function has no knowledge of the runtime:

```rust
fn present_value(
    amount: &CurrencyAmount,
    rate: &DiscountRate,
    years: &Years,
) -> CurrencyAmount {
    let factor = (1.0 + rate.as_fraction()).powf(-years.as_f64());
    amount.scaled_by(factor)
}

module! {
    pub DiscountedPayment() {
        pub input amount: CurrencyAmount = CurrencyAmount::usd_cents(10_000);
        pub input rate: DiscountRate =
            DiscountRate::from_fraction(0.05).expect("valid default discount rate");
        pub input years: Years = Years::whole(10);
        pub node value: CurrencyAmount = present_value(amount, rate, years);
    }
}
```

`CurrencyAmount::scaled_by` preserves the amount's currency and applies the domain's rounding policy. Nodes should represent meaningful, inspectable operations rather than every primitive arithmetic expression. A normal function may contain loops, conditionals, linear algebra or a numerical solver.

## 3. The object model and public API

### 3.1 Core objects

| Object | Role | Lifetime / mutability |
|---|---|---|
| `ModelDefinition` | Rust template and phased construction protocol | Compiled code |
| `Graph` | Validated flattened DAG, organizational tree and metadata | Immutable, revision-owned |
| `Node<T>` | Typed read-only handle to one computational value | Bound to one graph revision |
| `Input<T>` | Typed handle permitting staged writes to an input | Bound to one graph revision |
| `Scenario<M>` | Graph, generated typed interface, structural configuration and committed inputs | Immutable snapshot |
| `Transaction<M>` | Candidate input edits against a graph | Temporary, mutable |
| `Engine` | Evaluation, cache, compilation and reconciliation services | Shared runtime |
| `Execution` | Outcomes and provenance for an evaluation request | Immutable once returned |
| `ExecutionSnapshot` | Explicitly retained/persistable execution evidence | Immutable |
| `Session<M>` | Optional authoritative active scenario with optimistic publication | Mutable pointer to an immutable snapshot |

A scenario is never edited in place. A transaction produces another scenario. Several scenarios may share one compiled graph and immutable values. Structural edits produce a candidate graph revision. Neither an execution nor the cache owns authoritative input state.

```mermaid
flowchart TD
    D[Model definition and configuration] --> C[Compiler]
    C --> G[Immutable graph and typed interface]
    G --> S[Immutable scenario]
    I[Input state] --> S
    S --> E[Evaluation request]
    E --> X[Execution outcomes and provenance]
    X --> R[Retained snapshot]
    S --> T[Transaction or structural reconciliation]
    T --> S2[New immutable scenario]
    S2 -. optional publication .-> L[Session]
```

### 3.2 A normal headless workflow

The generated root interface is also the Rust type parameter identifying its model definition; the exact trait implementation is internal to the macro and builder protocol.

```rust
let engine = Engine::new();
let initial = engine.create::<Portfolio>(specs)?;
let discount_rate = DiscountRate::from_fraction(0.05)?;
let rate_spread = RateSpread::from_fraction(0.02)?;

let baseline = engine.edit(&initial, |tx| {
    let historical = tx.model().market.historical;
    let discount = tx.model().assumptions.discount_rate;
    let group = tx.model().groups.get("group_b")?;
    let amount = group.amount;
    let spread = group.rate_spread;

    tx.set(historical, historical_data)?;
    tx.set(discount, discount_rate)?;
    tx.set(amount, CurrencyAmount::usd_cents(25_000))?;
    tx.set(spread, rate_spread)?;
    Ok(())
})?;

let total = baseline.model().outputs.total;
let execution = engine.evaluate(&baseline, total)?;
let value: &CurrencyAmount = execution.get(total)?;

let lower_discount_rate = DiscountRate::from_fraction(0.04)?;
let candidate = engine.edit(&baseline, |tx| {
    let rate = tx.model().assumptions.discount_rate;
    tx.set(rate, lower_discount_rate)?;
    Ok(())
})?;

let before = engine.run_all(&baseline)?;
let after = engine.run_all(&candidate)?;
let differences = before.compare(&after)?;
```

`create` compiles and initializes a scenario; missing required inputs are represented explicitly. `edit` changes only inputs, retaining the graph and interface. `evaluate` requests one target and its needed ancestors. `run_all` requests every canonical node, including private nodes. Node-level failures are returned as execution outcomes rather than discarding successful independent results; an outer `Err` is for invalid requests or runtime/infrastructure failures.

A multi-target request is built explicitly:

```rust
let m = baseline.model();
let targets = Targets::new()
    .with(m.outputs.total)
    .with(m.outputs.risk);
let execution = engine.evaluate_targets(&baseline, targets)?;
```

All targets must belong to the scenario's graph. A heterogeneous target list erases types only internally. Values are retrieved through typed handles.

### 3.3 Indicative API surface

```rust
impl Engine {
    pub fn create<M: ModelDefinition>(
        &self, config: M::Config,
    ) -> Result<Scenario<M>, CreateError>;

    pub fn edit<M: ModelDefinition>(
        &self, base: &Scenario<M>,
        change: impl FnOnce(&mut Transaction<M>) -> Result<(), EditError>,
    ) -> Result<Scenario<M>, EditError>;

    pub fn reconfigure<M: ModelDefinition>(
        &self, base: &Scenario<M>,
        configure: impl FnOnce(&mut M::Config) -> Result<(), EditError>,
        initialize: impl FnOnce(&mut Transaction<M>) -> Result<(), EditError>,
    ) -> Result<Scenario<M>, EditError>;

    pub fn evaluate<M: ModelDefinition, T: Value>(
        &self, scenario: &Scenario<M>, target: Node<T>,
    ) -> Result<Execution, RunError>;

    pub fn evaluate_targets<M: ModelDefinition>(
        &self, scenario: &Scenario<M>, targets: Targets,
    ) -> Result<Execution, RunError>;

    pub fn run_all<M: ModelDefinition>(
        &self, scenario: &Scenario<M>,
    ) -> Result<Execution, RunError>;
}
```

This is the intended shape, not an exhaustive trait or error definition. Public errors should be structured, with conversions between lower-level build, lookup and candidate validation errors. The engine is the single public execution entry point; `Graph` provides inspection rather than competing execution methods. `Scenario::model()`, `Scenario::graph()`, `Scenario::config()` and `Scenario::id()` expose read-only views. Cloning a scenario shares its immutable internals.

## 4. Values, handles and operation contracts

### 4.1 Values are semantically immutable

Initial marker contract:

```rust
pub trait Value: Send + Sync + 'static {}
```

Require explicit opt-in (possibly via a derive) for domain types, with library implementations for common primitives and containers whose elements satisfy the contract. Do not blanket-implement this marker for all `Send + Sync` types: thread safety does not imply semantic immutability. This is a safe trait documenting a correctness contract, not an `unsafe` trait or a proof of purity.

Once committed or published, a value's observable computational content must never change. Shared ownership of immutable arrays and matrices is welcome; interior mutability that changes domain data, external mutable references or lazy caches that change mathematical meaning are not. A logically invisible synchronized memoization cache can be acceptable if it cannot affect the value's semantics or determinism.

Internally store values with shared ownership, for example `Arc<dyn Any + Send + Sync>`. Nodes consume borrowed values; outputs are owned values. Do not require `Clone`, equality, hashing, serialization or display on all values. Register these independently when needed:

| Capability | Use |
|---|---|
| Runtime type descriptor | Checked typed retrieval and adapters |
| Stable schema ID and codec | Persistence and migration |
| Exact fingerprint/equality | Optional value-version reuse |
| Comparison policy | Numerical and domain-aware regression comparison |
| Size estimation | Cache budgeting |
| Inspection/display | Headless reporting, future clients |

For example, the portfolio's domain code can define `DiscountRate` with a private representation and a fallible constructor. `Probability` can have the same representation and bounds while remaining a distinct Rust type.

```rust
#[derive(Clone, Copy)]
pub struct DiscountRate(f64);

#[derive(Debug)]
pub struct InvalidDiscountRate;

impl DiscountRate {
    pub fn from_fraction(value: f64) -> Result<Self, InvalidDiscountRate> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(InvalidDiscountRate)
        }
    }

    pub fn as_fraction(&self) -> f64 {
        self.0
    }
}
```

Defaults, configuration, imports, computations and edits use the same domain construction rules. Graphwright stores and passes the resulting `T` through typed handles.

### 4.2 Handles and ownership

```rust
pub struct Node<T> {
    graph: GraphRevisionId,
    slot: NodeIndex,
    marker: PhantomData<fn(T) -> T>,
}

pub struct Input<T> {
    node: Node<T>,
}
```

Fields are private; construction is controlled by the builder. `Node<T>` and `Input<T>` can be `Copy`/`Clone` without requiring `T: Copy`/`Clone`. The invariant phantom type is intentional for typed identity. Every boundary validates graph ownership and expected type. An input may be read through `input.node()`; a computed node cannot be converted into a writable input. A constant is read-only.

A handle is revision-local. Two value-only scenarios sharing a graph accept the same handles. A structurally rebuilt graph requires its newly generated handles. For deliberate cross-revision binding, use persistent IDs plus an expected kind and a declared schema where applicable.

```rust
let stable = baseline.graph().persistent_id(baseline.model().outputs.total)?;
let rebound = changed.graph().resolve_node::<CurrencyAmount>(stable)?;
```

`resolve_node` checks existence and runtime type. Persisted or cross-schema bindings additionally require declared schema compatibility or an explicit migration. Domain code determines compatibility when the value contract changes.

### 4.3 Operations are deterministic relative to explicit dependencies

Ordinary operations accept borrowed dependency values, return owned values and must not mutate authoritative state. No hidden file reads, network requests, mutable global RNGs, clock reads, environment variables or untracked captures. The engine passes only declared values, but cannot prevent arbitrary Rust code from violating the contract.

Use explicit nodes for external snapshots, seeds and mathematical settings. A cancellation/progress context, if supported later, is operational only; it must not affect a successful mathematical result. If context can affect a value, model it as data or include its identity in the operation validity contract.

Initial operations are cacheable and deterministic within a recorded implementation and numerical context. An explicitly non-cacheable operation may be supported by the builder for exceptional uses; it must produce fresh value versions and must not be presented as reproducible merely because its inputs are recorded. Hidden external side effects remain outside the intended domain contract.

An operation identity records the logical operation, its version and a conservative implementation/build identity. Function names, pointers, Rust `TypeId` and hashing only a function body are insufficient: helper functions, constants, dependencies and compiler options can change semantics.

## 5. The module language

### 5.1 Modules organize; nodes compute

A module is a named container of inputs, constants, computations, aliases and submodules. It is not a value, cache, runtime or execution boundary. A collection is a module containing keyed instances of a common template. The root is simply a module used as the model definition.

```rust
module! {
    pub Market() {
        pub input historical: HistoricalData;
        node cleaned: CleanedData = clean_data(historical);
        node returns: Returns = calculate_returns(cleaned);
        pub node forecast: Forecast = calculate_forecast(cleaned);
        pub node volatility: Volatility = calculate_volatility(returns);
    }
}

module! {
    pub Asset(forecast: Forecast, rate: DiscountRate) {
        pub input terms: AssetTerms;
        node cashflows: Cashflows = project_cashflows(terms, forecast);
        pub node valuation: Valuation = value_asset(cashflows, rate);
    }
}
```

Incoming computational arguments are typed references to existing values, not copied current values. `terms` is a new independent input for each instance. The compiler records named incoming bindings without introducing extra executable nodes.

`pub` exposes a member through the generated typed interface; private members remain inspectable by the core. Rust source namespaces organize definitions; Graphwright namespaces organize instances. A private entry is not a security or audit boundary.

Require explicit types on **all** computed nodes in the initial macro. Optional inference for private declarations is a later ergonomic refinement after proving the phased construction implementation.

### 5.2 Inline, reusable and repeated instances

```rust
module! {
    pub Model(config specs: Vec<AssetSpec>) {
        pub module assumptions {
            pub input rate: DiscountRate =
                DiscountRate::from_fraction(0.05).expect("valid default discount rate");
        }
        pub module market = Market();
        pub module assets = for spec in specs {
            spec.id.clone() => ConfiguredAsset(
                market.forecast, assumptions.rate, spec.defaults
            )
        };
        pub node total: Valuation = combine_many(assets[*].valuation);
    }
}
```

All three forms use the same organizational tree. Multiple instances of one template have independent local inputs and outputs, but can share upstream nodes.

### 5.3 Scope, forward references and mutual dependencies

Local names resolve lexically. Inline modules may see enclosing scope members, even later declarations. Reusable modules receive dependencies explicitly and cannot look up a parent or global graph. The parent decides how children connect. Cross-instance references respect public visibility.

```rust
module! {
    pub Economy(taxes: CurrencyAmount) {
        pub input assumptions: Assumptions;
        pub node gross_income: CurrencyAmount = calculate_income(assumptions);
        pub try node net_income: CurrencyAmount = subtract_amounts(gross_income, taxes);
    }
}
module! {
    pub Taxation(income: CurrencyAmount) {
        pub input rate: TaxRate =
            TaxRate::from_fraction(0.37).expect("valid default tax rate");
        pub node taxes: CurrencyAmount = calculate_tax(income, rate);
    }
}
module! {
    pub EconomicModel() {
        pub module economy = Economy(taxation.taxes);
        pub module taxation = Taxation(economy.gross_income);
        pub node report: Report = generate_report(
            economy.gross_income, economy.net_income, taxation.taxes
        );
    }
}
```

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
    N --> O
    X --> O
```

The collapsed module graph may be cyclic; the flattened node DAG must not be. There is no implicit iteration. Changing the tax rate does not invalidate gross income. Reordering declarations cannot change resolved computational topology or logical identities, except where explicit structural collection ordering is changed.

### 5.4 Configuration, inputs and constants

| Concept | Meaning |
|---|---|
| `config` parameter | Construction-time Rust data determining structure, keys and defaults |
| `input` | Scenario-owned, writable value, possibly missing |
| `constant` | Immutable computational value derived during construction, read-only within a graph revision |
| `node` | Computed value, evaluated only on demand |

```rust
module! {
    pub Bond(config spec: BondSpec, curve: YieldCurve) {
        pub constant maturity: Years = spec.maturity;
        pub input notional: CurrencyAmount = spec.initial_notional;
        pub node value: CurrencyAmount = price_bond(notional, maturity, curve);
    }
}
```

A constant is a recorded source node, with a value version and provenance. Changes to its value invalidate dependent computations across graph revisions. Unlike an input default, it is recalculated from candidate configuration on every compilation. A changed input default alone does not overwrite existing scenario state. Configuration that affects mathematical results must become an input/constant or be recorded as an explicit operation parameter, never silently captured.

Structural configuration and defaults must be deterministic and side-effect-free with respect to construction. Computational references cannot be read during construction. Configuration expressions must be evaluated once per relevant declaration per compilation, not once in declare and again in wire. Collection order is recorded, not inferred from randomized map iteration.

### 5.5 True cycles and recurrence

Reject cycles in the actual potential node DAG, including self-loops and alias cycles that resolve to no value. Error diagnostics show readable node paths and, when practical, source spans. A compiler must never interpret a cycle as an implicit fixed-point algorithm.

Use an explicit fallible mathematical solver:

```rust
module! {
    pub EquilibriumModel() {
        pub input assumptions: Assumptions;
        pub input settings: SolverSettings;
        pub try node equilibrium: Equilibrium = solve_equilibrium(
            assumptions, settings
        );
        pub node growth: GrowthRate = extract_growth(equilibrium);
    }
}
```

Settings include initial conditions, tolerances and iteration limits. Retain convergence diagnostics. A finite temporal recurrence can be unrolled via keyed members or the builder. A single function returning a time series is preferable when period-level audit and caching are not needed. General recursive module instantiation is deferred; the organizational tree is always finite.

## 6. Collections and richer dependency patterns

### 6.1 Independent instances and nested collections

```rust
module! {
    pub Group(forecast: Forecast, shared_rate: DiscountRate,
              config defaults: GroupDefaults) {
        pub input amount: CurrencyAmount = defaults.amount;
        pub input rate_spread: RateSpread = defaults.rate_spread;
        pub input years: Years = defaults.years;
        node projection: Projection = project(forecast, amount, years);
        try node rate: DiscountRate = effective_rate(shared_rate, rate_spread);
        pub node value: CurrencyAmount = discount(projection, rate);
        pub node risk: Risk = calculate_risk(projection);
    }
}
```

The domain function `effective_rate` applies a `RateSpread` and constructs a `DiscountRate`. A result outside the domain type's bounds produces a node error through the ordinary fallible operation contract.

Stable collection keys are unique within their collection. Initially use an owned string key with exact equality; later typed key adapters can be layered over it. Order is independent of identity. Insertions, moves and label changes do not reassign existing keys. Keys are not display labels. Use structured path segments and escaping for user keys containing punctuation.

Collections of collections use the same construct:

```rust
module! {
    pub Company(config spec: CompanySpec) {
        pub module groups = for group in spec.groups {
            group.id.clone() => EmployeeGroup(group)
        };
        pub try node liability: CurrencyAmount = sum_amounts(groups[*].liability);
    }
}
module! {
    pub PensionModel(config spec: ModelSpec) {
        pub module companies = for company in spec.companies {
            company.id.clone() => Company(company)
        };
        pub try node liability: CurrencyAmount = sum_amounts(companies[*].liability);
    }
}
```

The generated interface provides deterministic keyed lookup and iteration, not mutable membership:

```rust
let group = scenario.model().groups.get("group_b")?;
for (key, group) in scenario.model().groups.iter() {
    // Handles, not current values.
    let node = group.value;
}
```

### 6.2 Ordered and keyed projections

`groups[*].value` expands to the ordered values of every member's public `value` node. It is an argument descriptor, not a separate cached node. The argument adapter constructs borrowed values at execution time.

```rust
fn sum_amounts(values: &[&CurrencyAmount]) -> Result<CurrencyAmount, AmountError> {
    values
        .iter()
        .try_fold(CurrencyAmount::usd_cents(0), |total, amount| {
            total.checked_add(amount)
        })
}

fn create_table(values: &[(&str, &CurrencyAmount)]) -> Table {
    // Domain reporting logic.
    todo!()
}
```

`sum_amounts` starts with zero USD and delegates currency compatibility and overflow checks to `CurrencyAmount::checked_add`.

`keyed(groups[*].value)` supplies an ordered sequence of stable keys and borrowed values. Both forms are part of the target API. Multiple projections from one collection align in the same recorded order. Different collections do **not** implicitly align, zip or join. Use keyed projections and let the domain function define missing/duplicate key handling and join rules.

```rust
pub node surplus: CurrencyAmount = calculate_surplus(
    keyed(assets[*].value), keyed(liabilities[*].value)
);
```

Empty collections are valid unless explicitly constrained. The aggregation decides its empty-input semantics. A missing or failed member blocks an ordinary projection consumer; members are never silently dropped. Domain-level absence can instead be an explicit `Option<T>` value. Keep projections homogeneous and restrict them initially to one wildcard and statically named public member paths. Compose nested aggregates rather than add general graph query syntax.

Argument descriptors preserve position, scalar/projection boundaries, multiplicity, membership, order and keys where delivered to a function. Deduplicating scheduler edges must not deduplicate or reorder function arguments.

### 6.3 Keyed member references

A construction-time key expression can select a particular member's handle. This is distinct from a runtime node whose value happens to be a key.

```rust
pub module subsidiaries = for spec in subsidiary_specs {
    spec.id.clone() => Subsidiary(
        parents[spec.parent_id].capital, spec.defaults
    )
};
```

The same mechanism can refer to members of the collection currently being declared, because all identities exist before wiring. A missing key is a build error; a genuine cycle is a cycle error. Evaluate or retain key expressions once while the relevant configuration is available. The runtime cannot change dependency topology through a computed key.

A temporal model with a special first-period input and predecessor links can use the builder initially. Structural selection of a predecessor handle, optional parent and heterogeneous instance templates should be expressible through the builder before deciding additional macro grammar.

### 6.4 Collect, aggregate, redistribute

```rust
module! {
    pub DemandGroup(fraction: AllocationFraction) {
        pub input population: u32;
        pub input demand_per_person: DemandPerPerson;
        pub node demand: Demand = calculate_demand(population, demand_per_person);
        pub node allocation: Demand = allocate(demand, fraction);
        pub node unmet: Demand = subtract_demand(demand, allocation);
    }
}
module! {
    pub AllocationModel(config specs: Vec<GroupSpec>) {
        pub input capacity: Capacity;
        pub module groups = for spec in specs {
            spec.id => DemandGroup(allocation_fraction)
        };
        pub node total_demand: Demand = sum_demand(groups[*].demand);
        pub node allocation_fraction: AllocationFraction = proportion(capacity, total_demand);
        pub node total_allocated: Demand = sum_demand(groups[*].allocation);
        pub node total_unmet: Demand = sum_demand(groups[*].unmet);
    }
}
```

```mermaid
flowchart TD
    A[A demand] --> T[Total demand]
    B[B demand] --> T
    T --> F[Allocation fraction]
    K[Capacity] --> F
    A --> AA[A allocation]
    B --> BB[B allocation]
    F --> AA
    F --> BB
    AA --> Z[Total allocated]
    BB --> Z
```

The two local calculations for each group belong to the same instance. The domain types enforce nonnegative demand and capacity and restrict `AllocationFraction` to `[0, 1]`. The domain function `proportion` defines the proportional allocation policy, including the convention for zero demand. Adding C retains A and B's demand caches but changes total demand and potentially every allocation. Modules are not invalidation boundaries.

### 6.5 Conditional dependencies

An ordinary call `select(method, traditional, stochastic)` demands all three arguments. It must not be interpreted as lazy branching. Expensive alternatives or branches requiring unavailable inputs need explicit conditional demand.

Target syntax (after the static executor is proven):

```rust
module! {
    pub Pension() {
        pub input method: PensionMethod;
        pub input assumptions: Assumptions;
        pub input simulation: SimulationSettings;
        node traditional: Liability = calculate_traditional(assumptions);
        node stochastic: Liability = calculate_stochastic(assumptions, simulation);

        pub node liability: Liability = match method {
            PensionMethod::Traditional => traditional,
            PensionMethod::Stochastic => stochastic,
        };
    }
}
```

The compiler records selector plus all possible branches, and validates the complete potential DAG. The executor first demands the selector, then only the selected branch. A missing or failed inactive branch does not block the selector result. It can still be demanded independently, e.g. by `run_all` or another consumer.

Initially support exhaustive boolean/enum matches with no guards or arbitrary expression bodies; each arm references a handle of the same output type. Use Rust to check selector types and exhaustiveness. The conditional node is a distinct logical node with its own provenance, but may share the selected immutable value rather than clone it.

Record the actual selected arm, selector version and selected value version. The cache key also includes the conditional operation's static branch map. Inactive branch value changes do not affect the actual key, although the first invalidator may conservatively reconsider potential descendants. A change to the static branch map may invalidate the conditional node even if the current choice is unchanged.

Distinguish potential dependency queries from actual execution dependencies. The former explain possible impact; the latter explain what was used for a particular result. `run_all` intentionally requests all nodes, including otherwise inactive alternatives; failure in an independently demanded inactive branch does not make the selected result fail.

### 6.6 Aliases, multi-output results and dependency bundles

An operation can produce a structured result once. Extract individual independently inspectable outputs through ordinary functions initially:

```rust
node projection: Projection = calculate_projection(assumptions);
pub node liability: CurrencyAmount = extract_liability(projection);
pub node duration: DurationYears = extract_duration(projection);
```

Possible later convenience syntax is `pub node liability: CurrencyAmount = field(projection, liability);`. A field projection is a real computational node with its own identity and result, not a second projection calculation. It must return an owned value (copy/clone or shared immutable domain data); borrowed subfields cannot escape into the `'static` cache. Exact-value version reuse may eventually keep downstream computations cached when an extracted field remains unchanged.

A public alias, by contrast, exposes an existing node without adding an operation:

```rust
module! {
    pub PortfolioView(forecast: Forecast) {
        module assets = Assets(forecast);
        pub alias value = assets.total;
    }
}
```

An alias has an organizational path and points to a canonical value identity. It does not get its own cached result or comparison entry. Aliases expose read-only handles even if they refer to inputs; writable input ownership remains with the owning module. Alias paths are inspection metadata, and alias resolution precedes DAG validation.

Large module interfaces may benefit from typed bundles of handles:

```rust
pub struct MarketPorts {
    pub forecast: Node<Forecast>,
    pub volatility: Node<Volatility>,
    pub rates: Node<YieldCurve>,
}
```

The builder should permit such interfaces, including different module implementations supplying the same bundle. Each computational dependency is still explicit; a bundle is not an opaque graph value or runtime lookup. Defer bundle macro syntax, named arguments and generalized module traits until actual models demonstrate the best ergonomics. Avoid inheritance and implicit module-wide dependencies.

## 7. Identity, schema and graph compilation

### 7.1 Identity is not a path or a revision counter

Use distinct identities for distinct purposes:

| Identifier | Meaning |
|---|---|
| `ModelDefinitionId` | Stable identity of the root template family |
| `ModelLineageId` | Identity namespace for a configured model and its scenario branches |
| `ModuleDefinitionId` | Stable identity of a reusable module template |
| `PersistentModuleId` | Logical module instance within a lineage |
| `PersistentNodeId` | Logical canonical source or computed value within a lineage |
| `GraphRevisionId` | Unique identity of one immutable compiled topology |
| `ScenarioId` | Unique identity of one immutable scenario snapshot |
| `ValueVersionId` | Unique immutable value occurrence, shareable across compatible snapshots |
| `ExecutionId` | Identity of one execution request |
| `OperationVersion` | Logical operation plus registered implementation/build information |
| `SchemaId` | Stable, versioned identity for a domain-declared value or configuration contract |

A lineage is created deliberately with a new model and retained across branches, structural edits and restore. Independently created models must not accidentally share cache namespaces. Comparison across independent lineages may use an explicit alignment policy based on model definition and relative stable keys; it is not automatic identity equivalence. Loading a saved scenario preserves its lineage and logical IDs, but does not restore process-local graph slots or trust serialized cache identities as proof of validity.

Use a module's parent persistent identity and stable local key to derive hierarchical identities. An explicit stable key decouples source names from identity and appears after the name and before the type.

```rust
pub input discount_rate @ "discount-rate": DiscountRate =
    DiscountRate::from_fraction(0.05).expect("valid default discount rate");
pub node valuation @ "asset-npv": Valuation = value_asset(cashflows, rate);
pub module bonds @ "bonds-001" = BondPortfolio(curve);
```

Without an explicit stable key the declaration name is the key. A collection instance uses its stable instance key, not its index. Moving across parents, changing a domain contract, replacing a template or changing an entry's kind requires compatibility review or a migration. Graphwright matches schema IDs and applies declared compatibility rules. Domain code determines how changes in meaning, representation or invariants affect compatibility and supplies any required migration. Avoid key reuse for unrelated entities. Allocate new dynamic instance IDs in authoritative configuration and retain enough lineage information to distinguish deletion from deliberate historical restoration.

Human-readable paths are metadata and may change independently. Represent paths as structured segments with escaped collection keys. Runtime `TypeId`, pointers, graph indices, source spans and build-local counters are never persistent identifiers. A stable-ID index checks collisions and uniqueness; no silent identity merging.

### 7.2 Phased construction protocol

```mermaid
flowchart TD
    C[Structural configuration] --> D[Declare finite tree and reserve typed identities]
    D --> W[Bind ports and define operations]
    W --> F[Resolve aliases and expand projections]
    F --> V[Validate potential node DAG]
    V --> G[Immutable compiled graph]
    G --> R[Initialize or reconcile scenario]
```

1. **Declare:** evaluate configuration, reserve source and computed nodes, generate typed interfaces, allocate typed incoming port placeholders, capture structural key expressions and per-instance construction state. Enumerate entire collections before wiring member dependencies.
2. **Wire:** bind ports and register operations using resolved handles. Never evaluate computational values. Store ordered argument descriptors including projections and conditional arms.
3. **Flatten:** resolve alias and port chains to canonical nodes, expand collection descriptors, retain module/port metadata, and construct adjacency lists separately from operation argument descriptors.
4. **Validate:** check duplicate keys, graph ownership, entry kinds, visibility, types, missing/multiple definitions, invalid ports, alias cycles, unresolved keys and actual cycles in the complete potential DAG. Topologically sort canonical nodes; do not sort modules as execution units. Validate finite construction limits.
5. **Freeze:** publish a validated immutable graph to the candidate scenario initializer/reconciler. No value evaluation is part of graph compilation.

Use explicit result types in generated declaration state. A procedural macro cannot discover arbitrary Rust return types when generating named fields. Configuration data moved during declaration must not be needed a second time during wiring: retain only the structural key/port descriptors and necessary owned construction state. Test with non-`Copy` and non-`Clone` nested construction-time values. Snapshot editing may require a separate root-config duplication strategy (see §8); it does not imply all per-instance configuration arguments must be cloneable.

Build diagnostics should include model/module paths, original declaration spans where practical, and specific port/type/key mismatches. Static Rust type failures and runtime graph validation failures are separate. A failed builder must not leak usable handles to a partially compiled topology.

### 7.3 First-class typed builder

The low-level builder is the semantic reference implementation, not a second-class escape hatch. It must support the same identities, modules, ports, metadata, projections, operations and validation as the macro. Builder-authored modules can be nested in macro-authored modules and vice versa through a common construction protocol.

Illustrative forward wiring without macro syntax:

```rust
let expected = scope.reserve::<CurrencyAmount>("expected-annual-salary")?;
let initial_salary = AnnualSalary::from_usd_cents(6_000_000)?;
let employment_probability = Probability::from_fraction(0.8)?;
let salary = scope.input_with_default("annual-salary", initial_salary)?;
let probability = scope.input_with_default("employment-probability", employment_probability)?;
scope.define2(expected, salary.node(), probability.node(), expected_annual_salary)?;
```

An operation registration might be:

```rust
fn define2<A, B, O, F>(
    &mut self, out: Node<O>, a: Node<A>, b: Node<B>, function: F,
) -> Result<(), BuildError>
where
    A: Value,
    B: Value,
    O: Value,
    F: Fn(&A, &B) -> O + Send + Sync + 'static;
```

Start with fixed arity typed registration (including zero arguments) and generated adapters. For arbitrary scalar/collection mixtures, use typed argument descriptors, e.g. `Single<T>`, `Many<T>` and `KeyedMany<T>`. Prototype a borrowed argument adapter design (possibly generic associated types) before freezing a public trait. Keep type erasure inside the execution adapter, not in user math. Duplicate dependencies are valid arguments even if scheduling uses unique predecessor edges.

The full protocol must allow typed ports and deferred wiring across module boundaries, not merely one-step sequential construction. Generated interfaces are concrete named types with public typed fields, including `ModuleCollection<Group>`, and module IDs for subtree inspection. The builder should be able to implement equivalent named interfaces manually. Do not promise private-node inference, perfect IDE support or unrestricted recursive construction before verifying them in Rust.

## 8. Scenario state, validation and transactions

### 8.1 Immutable scenarios and missing values

A scenario is a coherent snapshot of structural configuration, immutable graph and generated interface, committed input records, lineage and revision metadata. It references its graph's immutable constants; it never stores derived values as authoritative inputs. A scenario can be incomplete.

An input slot has two states: `Missing` or `Present(value, value_version)`. Missing is different from a present domain `Option<T>::None`. A model can be created before all datasets are imported. Missing inputs block only requested dependent computations. `Scenario::readiness(targets)` may report known missing dependencies; for conditional demand it should distinguish potential requirements from actually selected requirements and must not run arbitrary computations merely to produce a readiness report.

A value transaction can explicitly clear a slot where the model permits incomplete state. A separate completeness check can be required by a workflow before saving a finalized scenario or publishing a formal result. No placeholder zero or stale value stands in for missing data.

Defaults initialize new slots once. Surviving slots retain their committed state, including explicit missing state; a new default must not silently fill or reset them. Reset is an explicit transaction using the current graph revision's declared default, with an error when no default exists (clearing is separate).

Root configuration must support deterministic reconstruction and an isolated candidate copy. A simple initial `ModelDefinition::Config: Clone + Send + Sync + 'static` bound is acceptable if `Clone` provides logically independent immutable data for candidate edits. Later persistent configuration structures or registered copy strategies can relax that bound. Config is subject to the same no-hidden-mutation rule as values.

### 8.2 Validation layers

| Layer | Timing | Outcome |
|---|---|---|
| Structural validation | Graph compilation | Invalid topology rejected |
| Individual value invariants (domain type) | Domain construction and deserialization | Invalid values fail to construct |
| Cross-input / cross-configuration validation | Entire candidate transaction | Inconsistent committed state rejected |
| Readiness/completeness | Workflow or evaluation demand | Missing inputs identified, requested branches blocked |
| Mathematical feasibility | During execution | Affected computation fails or returns diagnostics |

A retirement model can define a `RetirementAge` newtype whose constructor accepts ages from 18 through 100. A cross-input validator checks that the retirement age is at most the maximum age, even when each age is valid on its own.

```rust
module! {
    pub Retirement() {
        pub input retirement_age: RetirementAge;
        pub input maximum_age: Age;
        validate ages = validate_ages(retirement_age, maximum_age);
    }
}
```

`validate_ages` is an ordinary fallible function over borrowed values. Graphwright runs these functions to check relationships among inputs, configuration and structural facts. Initially validators may depend only on inputs, constants and explicitly declared structural facts. A validator executes against the complete candidate state after staged writes and reconciliation. A missing dependency leaves validation pending. An execution reports relevant pending validations and missing inputs. A strict finalized-state workflow can reject any pending validators.

If a rule must handle absence explicitly, register an absence-aware validator with a distinct contract. Validate membership rules such as a required nonempty collection structurally. Use typed projections of candidate input values for cross-input rules such as weights summing to one. Return all useful violations with affected paths and rule identifiers and leave candidate values as staged.

### 8.3 Value-only edits

```rust
let rate_spread = RateSpread::from_fraction(0.03)?;
let next = engine.edit(&baseline, |tx| {
    let group = tx.model().groups.get("group_b")?;
    let amount = group.amount;
    let spread = group.rate_spread;
    tx.set(amount, CurrencyAmount::usd_cents(30_000))?;
    tx.set(spread, rate_spread)?;
    Ok(())
})?;
```

`Transaction::set` accepts a value of type `T` for an `Input<T>` and checks handle ownership and writability. The caller constructs the domain value before staging it. A transaction checks cross-input and cross-configuration rules against the whole candidate. If any validation fails, no new scenario is returned. The original remains intact. A newly assigned value gets a fresh globally unambiguous value version even if equal to the old value, unless a registered exact equivalence mechanism establishes reuse. Unchanged slots retain their version IDs. No global mutable dirty flag is shared between scenario branches.

### 8.4 Unified structural and value transaction

Use one atomic transaction with an explicit configuration phase followed by candidate input edits. This avoids inventing typed handles for nodes that do not yet exist or requiring a collection expression to be invertible.

```rust
let changed = engine.reconfigure(
    &baseline,
    |specs| {
        specs.push(new_group_spec);
        Ok(())
    },
    |tx| {
        // tx.model() now refers to the compiled candidate graph.
        let group = tx.model().groups.get("group_d")?;
        let amount = group.amount;
        let years = group.years;
        tx.set(amount, CurrencyAmount::usd_cents(50_000))?;
        tx.set(years, Years::whole(25))?;
        Ok(())
    },
)?;
```

The second closure can initialize required new inputs and repair surviving values in the same transaction. The first implementation should require explicit domain configuration commands; do not generate collection editors by trying to invert arbitrary `for` expressions. Batching additions/removals/changes results in one candidate graph and scenario publication.

Protocol: copy configuration, apply commands, compile candidate topology, reconcile surviving input slots, apply explicit migrations/initializations and staged input edits, validate final state, then return one new immutable scenario. Compilation errors, migration errors, or candidate validation errors return no scenario. Mathematical evaluation errors after the commit do not roll back valid state. Schema-incompatible values require explicit migration or replacement; they must never be treated as compatible by default. A migration or repair step must run before final state validation.

### 8.5 Optional live session and concurrency

The engine itself can remain stateless with respect to the active scenario. Concurrent callers may intentionally branch from the same base. A `Session<M>` is a separate optional owner of the current scenario pointer, not a second state store. Its publication command compares an expected `ScenarioId` with the current one and atomically replaces the whole snapshot on success.

```rust
let base = session.snapshot();
let discount_rate = DiscountRate::from_fraction(0.06)?;
let candidate = engine.edit(&base, |tx| {
    let rate = tx.model().assumptions.discount_rate;
    tx.set(rate, discount_rate)?;
    Ok(())
})?;
session.commit(base.id(), candidate)?;
```

Reject stale publication explicitly; callers may retry/rebase with a domain-specific policy. Never automatically lose a concurrent committed edit. A session must accept only a compatible lineage/model; historical restore is a separate explicit command when identity namespaces differ. Every execution retains its captured scenario even if the session advances. Results are authoritative for that scenario, not whichever revision happens to be current. Session observers can receive version-tagged change records later without changing the execution contract.

## 9. Structural reconciliation

### 9.1 Recompile topology, preserve compatible state

Start with full topology compilation of the desired configuration. Reconcile by persistent identities using new revision-local graph indices, rather than mutating an existing live DAG. Separate compiler from reconciler and executor.

```mermaid
flowchart TD
    A[Base graph and scenario] --> R[Reconciler]
    B[Candidate configuration] --> C[Compile candidate graph]
    C --> R
    R --> S[Match logical IDs and schemas]
    S --> T[Preserve or migrate inputs; establish source versions]
    T --> U[Apply candidate input edits]
    U --> V{Validate final state}
    V -->|Reject| X[Base remains unchanged]
    V -->|Accept| Y[New immutable scenario]
    Y --> E[Demand-driven evaluation]
```

Retained inputs with compatible kind, type and declared schema preserve their values and versions. New inputs initialize from typed defaults or remain missing. Removed values disappear from the active scenario but remain accessible through retained historical snapshots. Domain code supplies compatibility decisions or explicit migrations when a value contract changes. The final candidate is checked against its cross-input and structural rules. Changed defaults alone never change surviving input state.

For retained constants, exact trusted equivalence can preserve their value version; without it assign a fresh version conservatively. Changing a config field that is not exposed as a computational constant and has no effect on operation signatures must not force all mathematical nodes to run again.

Classify retained, added, removed, rewired, schema-changed, implementation-changed and metadata-only entries. Record membership/order changes. Reconciliation establishes compatible source values and operation descriptors; computed cache reuse follows the same key checks as ordinary evaluation. It does not declare a result valid merely because the node's ID survived.

### 9.2 Example: adding a group

Before: `groups = [A, B, C]`. After: `[A, B, C, D]`.

| Quantity | Expected treatment |
|---|---|
| A/B/C inputs | Retain values and versions |
| A/B/C local projections and values | Reuse if exact dependency and operation keys still match |
| Shared forecast | Reuse if unchanged |
| D inputs | Initialize defaults or explicit candidate writes |
| D computations | Evaluate when demanded |
| Total, risk and table | New argument descriptors; reconsider |
| Unrelated outputs | Do not evaluate unless requested |

In the aggregate-and-redistribute pattern, local demands for A/B/C remain eligible for reuse, but the total demand, allocation fraction and downstream allocations have changed dependency signatures or versions. Reordering conservatively invalidates ordered aggregates, not each group's local calculations. Changes to informational labels and descriptions are metadata-only changes.

### 9.3 Why full topology compilation is acceptable initially

Metadata rebuilding and mathematical recomputation are different costs. Full compile + reconcile simplifies cycle detection, aliases, structural validation, atomicity and concurrent execution. Measure graph size and edge count, compilation latency, reconciliation and cache hit ratios on real models. Optimize incremental compilation only after measuring a bottleneck. Public semantics should not depend on the implementation strategy.

## 10. Incremental execution and cache correctness

### 10.1 Evaluation algorithm

An execution request contains an immutable scenario, a set of requested canonical nodes and a retention policy. For ordinary nodes recursively demand or schedule the required predecessors, gather outcomes and arguments, check a cache key and execute a cache miss. For a conditional node demand the selector first, then the active branch. Independent requested branches may run even if one branch fails. Deduplicate identical required canonical nodes within a run.

The first executor can be single-threaded and deterministic in scheduling. Parallel scheduling of independent ready nodes is an optimization, not a semantic change. The graph includes forward/reverse adjacency and argument descriptors; a demand-driven executor may memoize outcomes without maintaining global dirty state. Graph revisions and scenario IDs are not unconditional cache-key components: value-only scenario branches and harmless structural edits can share results when validity is established.

### 10.2 Value versions are not local counters

A scenario fork can produce two different values with the same branch-local revision number. Therefore all immutable value versions must be unique within the cache's validity scope, e.g. an engine epoch plus a monotonic counter, or another collision-checked unique identity. Sharing a value across scenarios shares its version; independent writes produce distinct versions. On import, assign fresh runtime versions unless proven equivalent by trusted canonical data. Never assume that a persisted revision counter or a value's pointer address establishes identity.

Computed values also receive unique versions. A cache hit returns the original immutable value and version. If a recomputation produces an identical value, a later exact-equivalence optimization may preserve a previous version while recording the new computation event. Approximate/tolerance comparison is not sufficient for cache validity.

### 10.3 The cache key is a structured semantic signature

Illustrative representation:

```rust
struct CacheKey {
    node: PersistentNodeId,       // includes lineage scope
    operation: OperationVersion,
    output_schema: SchemaIdOrRuntimeType,
    definition: OperationSignature,
    arguments: Vec<ArgumentVersion>,
    context: ExecutionContextId,
}
```

`OperationSignature` includes the resolved static argument descriptors, registered parameters and relevant configuration, including ordered collection membership and branch maps. `ArgumentVersion` preserves argument position, scalar versus projection, canonical dependency identity and value version, and ordered keys where supplied to the function. For a conditional operation it includes the selector and active arm, not inactive branch value versions. Hashing may index entries, but equality must be based on the full key or a documented collision-safe verification mechanism.

`subtract(a, b)`, `subtract(b, a)` and `subtract(a, a)` are distinct calls. A single projection of two values is different from two scalar arguments. Deduplicated scheduler edges cannot serve as the cache signature.

Conservative initial policies:

- Use a build identity that covers relevant transitive code and numerical dependencies. Invalidate across differing builds by default; do not infer compatibility from an unchanged function name.
- Include all recorded execution context in the key initially; refine to per-operation relevance only when safe.
- Preserve source versions across compatible edits, not because IDs match alone.
- Cache successful results only; failed, blocked or cancelled outcomes are not valid values. A later policy may cache explicitly deterministic failures, but retry semantics must be defined.
- Do not require content hashing for all values. Optional exact fingerprinting must define canonical representation, NaN and signed-zero treatment, and equivalence relevant to downstream computation. A digest collision cannot silently equate values.
- No cross-process computed cache reuse initially. Persisted results are audit artifacts, not trusted cache entries.

Cache correctness is relative to the operation contract. Hidden reads or mutable values can invalidate the reasoning. Non-cacheable operations, if enabled, run at most once per execution for a canonical node and produce a fresh version; dependent computations use that new version.

### 10.4 Reuse across scenario branches and graph revisions

Suppose a baseline is forked into rate 4% and rate 6% scenarios. Both retain identical historical market data and forecast computation keys. Those can share values and provenance; rate-dependent operations have different keys. Neither branch overwrites the other. The same applies to adding a group with unchanged dependencies for existing groups.

Cache entries retain the provenance of their original producer. Each consumer execution records a reuse event pointing to that producer. A late execution from an old scenario may populate the shared cache under its own valid key; a newer scenario can reuse that result only if its key matches. It cannot publish the result as an unqualified current value.

### 10.5 Scheduling and cancellation

A synchronous evaluation API is sufficient first. Add bounded parallel execution later using ready-node scheduling with stable dependency order. A long-running synchronous mathematical function cannot generally be interrupted safely. Distinguish cancellation of queued work from cooperative cancellation inside an operation. Never use thread termination as an ordinary cancellation mechanism. A canceled execution may return already completed node outcomes; it cannot publish incomplete values as ready.

For future background evaluation expose policies orthogonal to the graph: on-demand, manual, latest-only (coalesce obsolete pending requests), and every-revision. Deduplicate compatible in-flight work by the full cache key where useful. A request releasing interest must not cancel work still needed by another requester. Preserve scenario isolation, bound worker pools, and avoid unbounded nested parallelism with numerical libraries. None of these requires UI-specific dependencies.

## 11. Outcomes, diagnostics and retention

### 11.1 Distinguish execution outcome from freshness

A finalized execution returns a per-node outcome. Pending/running states belong to a future execution job view, not to a completed historical record. Illustrative states:

```rust
pub enum Outcome<T> {
    NotRequested,
    MissingInput,
    Ready(T),
    Failed(NodeError),
    Blocked(BlockReason),
    Cancelled,
    Evicted(ValueSummary),
}
```

A typed read may expose `Outcome<&T>` or an equivalent borrowed view. `Execution::get` succeeds only for ready retained values. Read errors distinguish wrong graph/type from missing, failed, blocked, not requested or evicted. `Evicted` means evidence of a successful value exists but its contents were not retained, not that the computation failed. Freshness is relative to a scenario ID, not an outcome variant. A historical ready result remains ready for its historical scenario.

Failure propagation is local to dependency closure. A blocked node records the original failure/missing-input cause(s) with dependency paths; it is not reported as a second independent mathematical failure. Aggregate operations do not silently discard unavailable members. An explicit `Option<T>` or domain status value is different from a failed engine node.

`try node` adapts `Result<T,E>` into engine success/failure. Ordinary `node` may return `Result` as a domain value only when that type satisfies `Value`; it is not automatically interpreted as an engine error. Register or adapt structured error information (`code`, message, source, typed/domain details where supported). The executor may catch unwind panics at an operation boundary as an unexpected node failure only when unwinding is enabled and safe to recover; aborts, allocation failure and process-level faults are not recoverable by this contract. Do not hold shared runtime locks while calling domain functions. Retry creates another execution; no successful value is synthesized from a failed attempt.

### 11.2 Warnings and successful results

Mathematical success can include caveats (extrapolation, sparse data, convergence warnings). Add optional structured diagnostics:

```rust
pub struct Computed<T> {
    pub value: T,
    pub diagnostics: Vec<Diagnostic>,
}
```

A reporting adapter unwraps `Computed<T>` (or `Result<Computed<T>, E>`) into a canonical `T` plus structured provenance. Initially use explicit builder registration or ordinary diagnostic-bearing domain result structs; target macro forms `report node` and `try report node` can follow. Warnings are retained and shown alongside results but do not block consumers. If downstream mathematics must react to a diagnostic, make it part of the explicit domain value or a declared dependency. Operational timing/cache events are distinct from domain diagnostics.

### 11.3 Retention is separate from caching

| Storage | Purpose | Policy |
|---|---|---|
| Scenario source values | Authoritative input and constants | Retained by snapshot |
| In-flight dependencies | Values needed by active evaluations | Pinned until no longer needed |
| Runtime cache | Optimization | Bounded, evictable |
| Execution values | Typed retrieval and comparison | Explicit retention policy |
| Audit metadata | Origin, versions, outcomes, diagnostics | Independently retainable |
| External artifact store | Large persisted immutable values | Content-addressed or immutable references |

Default evaluation retains requested target values, with provenance for all demanded nodes. `run_all` retains all values by default for regression comparison. Provide a configurable request/retention API later: retain targets, all, selected modules/nodes, or evidence only. A retained execution owns immutable value references independently of cache eviction. Cache budgets cannot guarantee total memory bounds if callers retain large snapshots; expose accounting and document the limitation. An artifact or digest may provide evidence without permitting full numerical comparison. Missing data must not be described as equal.

## 12. Inspection, comparison and reproducibility

### 12.1 One hierarchy, two graph views

Graph inspection follows the module tree and canonical DAG. Provide typed and erased read-only queries:

```rust
let m = baseline.model();
let upstream = baseline.graph().dependencies(m.outputs.total)?;
let downstream = baseline.graph().downstream(m.assumptions.discount_rate.node())?;
let local = baseline.graph().inspect_module(m.groups.module_id())?;
```

Define direct versus transitive queries explicitly, and expose potential versus actual execution dependencies. The graph shows potential edges, original incoming port bindings, alias paths, ordered projections and cross-module boundaries; the execution records actual demand, conditional choices and producer provenance. A collapsed module graph may contain apparent cycles and is a visualization, not an execution graph. Private nodes remain inspectable; applications can enforce separate access policies if needed.

Optional labels and descriptions are informational metadata for inspection and reporting. Graphwright excludes them from persistent identity, schema compatibility, dependency resolution, validation and cache signatures. Model data such as a name used to compute a table belongs in an explicit typed input or constant.

### 12.2 Provenance record

For each demanded canonical node, retain at least: persistent identity and originating graph/scenario/execution; operation/build/schema identity; resolved argument descriptors; dependency value versions and producer references; relevant context; outcome and diagnostics; whether computed or reused, and original producer if reused. Timing, CPU usage, estimated size and worker information are optional operational evidence. Input/constant records identify their source and import/migration history where applicable.

A successful execution should be explainable even if values have been evicted. However, metadata alone cannot recreate a result or prove numerical equality. Preserve enough referenced provenance to avoid dangling producer references in persisted audit artifacts; either retain a closed provenance subset or explicitly mark missing historical evidence.

### 12.3 Comparison

Compare scenario configuration and inputs separately from execution results. Align canonical nodes by persistent identity within a lineage, or by an explicit cross-lineage/migration alignment. Distinguish added, removed, renamed, schema-incompatible, unavailable and changed entries. Alias entries are not duplicate computational results.

```rust
let inputs = baseline.compare(&candidate)?;
let before = engine.run_all(&baseline)?;
let after = engine.run_all(&candidate)?;
let diff = before.compare(&after)?;
let first = diff.first_divergences();
```

Comparison is type-specific: exact equality for appropriate discrete values; absolute/relative tolerances for floating-point values; key/time alignment and element summaries for arrays, tables and domain types. Domain code supplies comparison policies for its types, including how to interpret amounts or rates. Specify NaN, infinity, signed zero, missing data and tolerance boundary policies where applicable. Register comparison independently of persistence. A codec describes the wire representation and does not imply a comparison rule for the decoded value. Unregistered types report unavailable. The built-in floating-point comparator uses exact numeric equality, treats signed zeros as equal, and groups NaNs for reporting. Domain comparators may choose other rules or tolerances. Comparison results are excluded from cache equivalence.

Classify independently: input change, structural/argument change, implementation/context change, value divergence, diagnostic/outcome change, and unexplained divergence. A changed input is a candidate cause, not proof of attribution. An unexplained divergence is meaningful only if comparable dependencies, operation, context and recorded evidence are sufficiently complete.

Define `first_divergences()` as a frontier of observed differences: on a chosen graph/demand view, return divergent comparable nodes with no observed divergent comparable ancestor, and report gaps where unavailable or incompatible ancestors prevent stronger claims. Distinguish source-level changes from computed differences. For changed topology, compute frontiers on each graph separately; the union of two acyclic graphs may itself be cyclic. Report basis and alignment rather than inventing one global topological order. First observed divergences are not causal proof. Controlled counterfactual evaluations can isolate assumption versus methodology effects later.

Subtree comparisons filter by logical module IDs; if a result depends on nodes outside that subtree, retain links to external causes. Do not pretend module boundaries isolate computation.

### 12.4 Reproducibility levels

| Level | Meaning |
|---|---|
| Recoverable state | Configuration and inputs can be restored under a compatible schema |
| Logical reproduction | Same declared model/implementation, explicit data and settings are used |
| Numerical reproduction | Results satisfy an agreed comparison policy |
| Exact reproduction | Results match bitwise or under a registered exact semantic equivalence, where supported |

Exact reproduction requires the appropriate historical implementation, transitive libraries, numerical settings, architecture/compiler behavior and immutable input artifacts. The runtime cannot guarantee that arbitrary Rust or external numerical libraries are deterministic. Do not claim exact reproduction merely from loading a scenario. Record relevant context conservatively and document unsupported guarantees.

For stochastic models use explicit seeds and stable stream derivation from persistent logical instance/operation identities and simulation indices, not scheduling order. Scenario sweeps can intentionally use common random numbers when that is the domain policy. Adding an unrelated group or changing execution order must not silently change existing streams. Record RNG algorithm/version as part of implementation/context. Floating-point reduction order is semantically relevant; deterministic collection order alone does not ensure deterministic parallel floating-point math inside domain functions.

## 13. Persistence, external data and model evolution

These are core-compatible contracts, not prerequisites for the first executable prototype. Implement basic scenario persistence and explicit migrations after in-memory snapshot/reconciliation semantics are proven.

### 13.1 Scenario versus execution artifacts

Persist structural configuration, model and lineage identities, schema/format versions, stable module/entry IDs, committed input records (including missing states), external artifact references and migration provenance. Derived values are not authoritative scenario state. Persist an execution snapshot separately with retained results and provenance. Runtime slots, function pointers and erased closures are never serialized as executable code.

Illustrative versioned JSON:

```json
{
  "format_version": 1,
  "model_definition": "portfolio",
  "model_schema_version": 2,
  "lineage": "portfolio-instance-001",
  "implementation_id": "portfolio-build-2026-12",
  "configuration": {"groups": [{"id": "g001", "label": "Active members"}]},
  "inputs": [
    {"id": ["groups", "g001", "rate-spread"], "schema": "rate-spread/v1",
     "state": "present", "value": 0.02}
  ]
}
```

This is a fragment, not a finalized wire format. The full format also preserves definition versions, instance identity metadata and relevant source provenance. Persistent types require stable schema IDs and registered codecs (initially Serde-based). Computed types need codecs only where their values are persisted.

Domain codecs deserialize through validated constructors or equivalent checked conversions, including for domain values nested in configuration and retained execution results. For example, a Serde `try_from` conversion for `DiscountRate` can delegate to `DiscountRate::from_fraction`. Graphwright checks the artifact structure and declared schema compatibility, delegates decoding to the registered codecs and reports codec errors without publishing a scenario.

Saving should use atomic replacement or a new versioned artifact. Malformed files, unknown future versions, mismatched identities and missing required artifacts fail explicitly.

### 13.2 Restore and migration

```rust
let saved = store.load("baseline.json")?;
let restored = engine.restore::<Portfolio>(&saved, RestorePolicy::Strict)?;
// Or inspect a proposed upgrade without touching an active session.
let upgraded = engine.upgrade::<Portfolio>(&saved)?;
let candidate = engine.restore::<Portfolio>(&upgraded.scenario, RestorePolicy::Strict)?;
```

Restore compiles the saved configuration and initializes exactly the saved committed slots, rather than reconciling unrelated currently active values into the restored scenario. Strict restoration rejects implicit defaults, discarded records or unapproved schema migrations. It may report implementation differences when the state contract is compatible. Historical reproduction is a separate policy requiring the historical implementation and relevant execution context. Explicit missing state can round-trip even under strict restoration; a finalized-state policy is separate.

| Change | Required policy |
|---|---|
| Add/remove a computed node | State may remain compatible; numerical results may change |
| Change implementation | Invalidate cross-build cache by default; report difference |
| Add input with approved default | Explicit upgrade initializes and reports it |
| Add required input without default | Explicit migration/value or recorded incomplete state if policy permits |
| Rename with retained stable key | Preserve identity; Rust source compatibility is separate |
| Move across parents | Explicit identity mapping or retained independent identity |
| Remove input | Report obsolete data; preserve original artifact |
| Change a Rust type or its domain contract | Domain code declares compatibility or supplies an explicit migration |
| Split/merge modules or collections | Structural migration of config, inputs and identities |

Start with registered ordinary Rust migration functions keyed by stable model/module definition and source/target schema versions. Migrations act on saved records and versioned DTOs, not historical execution. They are deterministic, fallible, independently testable, and must not invent domain data. Plan structural config migration before compiling the candidate, then coordinate instance-local and cross-module transforms in deterministic order. Reject missing or ambiguous paths, conflicting mappings and duplicate destinations. Keep original saves immutable; generate an upgrade report listing retained, transformed, defaulted, obsolete and unresolved records, ID mappings, structural and implementation changes. The migration DSL is deferred.

Graphwright selects migration steps using declared identities and versions. Domain migration code interprets old records and constructs valid values for the target schema. For example, if a new `RateSpread` schema stores basis points, the migration interprets the old fractional representation and applies the domain's conversion and rounding policy explicitly. Restore checks cross-input and structural rules after decoding or migrating the candidate.

Generate manifests and compare versions in CI. A manifest records schema IDs, keys, types, declared defaults, cross-input and structural validation rules, and operation/dependency information. Test multiple representative configurations and historical fixtures; one instantiated manifest is not proof of compatibility for every possible configuration. File-format, model/module schema, value schema, Rust source API, build identity and numerical compatibility are distinct axes.

### 13.3 External data ingestion

Keep acquisition outside the graph executor. An importer fetches and validates data from files, databases or APIs, constructs an immutable value or artifact using the domain type's validation, records source/version/checksum and commits an input transaction. Refreshing a dataset creates a new scenario rather than mutating data seen by an old execution. The same model then works with live imports, frozen historical snapshots and test fixtures.

For large data, persist an immutable reference plus format, schema, fingerprint and provenance, or capture bytes. A mutable filesystem path or URL alone is not adequate for reproduction. Validate artifact identity and availability on import/restore; missing data is explicit. Credentials and access tokens are not mathematical inputs to be persisted in scenarios. Protect sensitive input artifacts and diagnostic logs at the application boundary.

## 14. Analytical workflows

Scenario branching and immutable executions make sensitivity analysis a service rather than a new language feature. This example starts from the populated portfolio baseline in §3.2.

```rust
let rate = baseline.model().assumptions.discount_rate;
let total = baseline.model().outputs.total;
let cases = [0.02, 0.03, 0.04, 0.05, 0.06];

let mut results = Vec::new();
for fraction in cases {
    let discount_rate = DiscountRate::from_fraction(fraction)?;
    let candidate = engine.edit(&baseline, |tx| {
        tx.set(rate, discount_rate)?;
        Ok(())
    })?;
    let execution = engine.evaluate(&candidate, total)?;
    results.push((discount_rate, execution));
}
```

This uses value-only branches of the same graph, so handles remain valid. For structural alternatives, reacquire targets from each candidate's typed interface. A later `sweep` service can build these cases, execute in bounded parallelism and return case-keyed outcomes and provenance. Decide explicitly whether invalid cases fail the batch or are reported individually. Retain the requested quantities, not every intermediate by default. Common upstream computations can share cache keys across branches. Optimization, stress tests, Monte Carlo experiments and controlled assumption/methodology comparisons can use these APIs without special node types. A model that needs a simulation dimension as an inspectable graph collection can still use finite keyed expansion.

## 15. Language reference and implementation priorities

| Construct | Meaning | Priority |
|---|---|---|
| `module! { pub M(...) { ... } }` | Reusable template | Initial macro |
| `input x: T;` / `= expr;` | Writable source with Rust type `T` and an optional default of that type | Initial |
| `constant x: T = expr;` | Read-only recorded source | Initial |
| `node x: T = f(a, b);` | Typed ordinary operation | Initial |
| `try node x: T = f(a);` | Fallible operation | Initial |
| `module x { ... }` | Inline namespace | Initial |
| `module x = M(...);` | Reusable instance | Initial |
| `module xs = for spec in specs { key => M(...) };` | Keyed collection | Initial |
| `x.y`, `xs[key].y` | Public member, construction-time keyed member | Initial collection support |
| `xs[*].y`, `keyed(xs[*].y)` | Ordered and keyed argument projections | Initial collection support |
| `config x: T` | Construction-time parameter | Initial |
| `pub`, `@ "stable-key"` | API visibility and persistent key | Initial |
| `validate name = f(a, b);` | Relationship check over candidate inputs, constants or structural facts | Core milestone |
| `pub alias x = y.z;` | Read-only alias, no new operation | Core milestone |
| `node x: T = match selector { ... };` | Explicit lazy conditional dependency | After static executor |
| `field(result, member)` | Generated owned field extraction | Later convenience |
| `report node`, `try report node` | Structured diagnostic adaptation | Later convenience |
| Typed port bundle syntax / named arguments | Interface composition | Prototype later |
| Private inferred types | Ergonomic shorthand | Prototype later |

The grammar is deliberately not general Rust. Named operation calls may use Rust-qualified function paths. Runtime arguments are named handles, member references and explicit argument descriptors, not arbitrary Rust expressions or hidden `.get()` calls. Ordinary Rust expressions are allowed for construction-time configuration, keys and defaults. Conditional matches are explicit special forms. The builder remains the escape hatch for more complex static construction and adapter patterns.

## 16. Core implementation plan

The first deliverable should be a working vertical slice, not a feature-complete modeling platform.

| Stage | Deliverable | Exit criterion |
|---|---|---|
| 1 | Typed builder, immutable value store, handle ownership, reservation/wiring, static DAG executor | Shared predecessors execute once, cycles rejected, typed partial execution correct |
| 2 | Scenario snapshots, typed staged writes, whole-candidate cross-input validation, provenance, conservative cache keys | Invalid relationships reject edits atomically; independent branches cannot collide; cached and fresh runs agree |
| 3 | Module compiler and small macro | Explicitly typed nodes, inline/reusable modules, forward references, mutual module wiring; normal domain source readable |
| 4 | Keyed collections and adapters | Nested collections, ordered/keyed fan-in, member-to-member dependencies, aggregate/redistribute all work |
| 5 | Reconfiguration and reconciliation | Add/remove/reorder/rewire; combined config + value edits atomic; compatible values/caches retained |
| 6 | Conditional demand, richer inspection and comparison | Inactive failures isolated, actual versus potential dependencies visible, comparison frontiers defined |
| 7 | Port representative R model; profiling and ergonomics | Real model authoring and headless workflows demonstrate value; measure topology, CPU, memory and cache reuse |
| 8 | Versioned scenario store, domain codecs and explicit migration registry | Round-trip, validated decoding, historical fixtures, upgrade reports and failure atomicity |
| 9 | Bounded parallelism, cancellation, retention budgets and analytical services | Scheduling independent of correctness; concurrent branches and sweeps work without unbounded cache retention |

Build basic retention/error semantics and instrumentation in stages 1–2; stage 9 adds policies and optimization, not first definitions. Port a small real domain slice as early as stages 3–4 as well; stage 7 is the broader validation milestone. A live session can be added after transactions and reconciliation without a GUI. No UI/Studio milestone is included in this roadmap.

### 16.1 Suggested crate boundaries

Start small: `graphwright` for the headless core and public facade, `graphwright-macros` for procedural macros. Internal modules can separate graph IR, compiler, values, transactions, cache, execution, inspection and comparison. Persistence and analysis can start as modules or optional features and become `graphwright-store` and `graphwright-analysis` only when separation provides value. A proc macro may generate calls to the facade without depending on the runtime implementation crate, avoiding dependency cycles. The core must not require a GUI, a database or any specific domain mathematics. A future adapter consumes the public headless API.

## 17. Acceptance tests and conformance

Use domain tests for mathematics, constructors and validated deserialization, compile-fail tests for Rust handle/interface contracts, graph fixtures for compiler diagnostics, property-based tests for state transitions, and regression fixtures for persisted model versions.

### 17.1 Authoring and compiler

- [ ] Typed builder and macro produce equivalent normalized graphs for the same model.
- [ ] Public/private interfaces, lexical scope and namespaced identity work for inline and reusable modules.
- [ ] Forward references and mutual Economy/Taxation references compile without evaluating values.
- [ ] Actual cycles, self-loops, unresolved aliases, unbound ports and missing/multiple definitions are rejected with paths.
- [ ] Computational declaration reordering preserves graph semantics and IDs.
- [ ] A non-cloneable nested configuration value can be consumed without evaluating the structural expression twice.
- [ ] Wrong types, cross-graph handles, illegal writes and private references fail appropriately.
- [ ] A `Probability` or raw `f64` cannot be wired or written where `DiscountRate` is required, even when the underlying number is the same.
- [ ] Keyed collections reject duplicate/missing keys, preserve order and support empty collections and nested modules.
- [ ] Cross-member and aggregate-then-redistribute graphs compile; a true cross-member cycle is rejected.
- [ ] Multiple projections preserve argument order, keys, multiplicity and boundaries; distinct collections never implicitly align.
- [ ] Aliases do not add computations or duplicate canonical comparison entries.

### 17.2 State, cache and execution

- [ ] Two independent branches at the same local revision count never reuse incompatible results.
- [ ] Changed value versions, swapped arguments, repeated arguments, changed keyed membership and operation/build/context changes invalidate the appropriate keys.
- [ ] Shared upstream operations execute once per request and can be reused across compatible scenarios.
- [ ] Editing one group's spread leaves its risk/projection and unrelated groups eligible for reuse.
- [ ] Shared input edits reach all actual downstream dependencies.
- [ ] Missing inputs block only dependent requested branches; missing is distinct from `Option::None`.
- [ ] A domain constructor rejects an out-of-range `DiscountRate` before an edit can stage it.
- [ ] Cross-input validation accepts coordinated edits whose final candidate is consistent and rejects an inconsistent pair of individually valid inputs without modifying the base.
- [ ] Failure does not suppress independent branches; blocked outcomes identify original causes; retry is explicit.
- [ ] Conditional selection ignores missing/failed inactive branches unless separately demanded; actual dependency provenance records the selection.
- [ ] Cache eviction cannot remove a value still pinned by a retained execution; evidence-only snapshots report unavailable contents honestly.
- [ ] Historical executions remain stable after new scenarios are created; a late result cannot overwrite another scenario.
- [ ] Concurrent identical demands are deduplicated when in-flight sharing is enabled; canceling one consumer does not cancel other demand.

### 17.3 Structural reconciliation and evolution

- [ ] Adding D after editing A/B/C preserves surviving input values and versions; only new inputs initialize.
- [ ] Adding D preserves unaffected local/shared computations but invalidates changed aggregate signatures.
- [ ] In aggregate/redistribute models, surviving demand caches remain eligible, while allocation consumers are reconsidered.
- [ ] A combined transaction can add a required-input group and initialize it before final validation.
- [ ] Remove, reorder, label rename and stable-key source rename preserve correct identities; retired keys cannot silently represent unrelated entities.
- [ ] Label and description edits are visible in inspection and excluded from dependencies, validation, schema compatibility and cache signatures.
- [ ] Defaults changing do not reset retained values or missing states; constants changing invalidate dependent computations.
- [ ] Rewired edges with the same node ID do not reuse stale results.
- [ ] Invalid configuration, migration or validation returns no new scenario and changes no active state.
- [ ] Concurrent session publication rejects stale bases; historical scenarios retain their own graph/interfaces.
- [ ] Scenario round-trip restores exact committed membership, IDs, values and missing states rather than unrelated live inputs.
- [ ] An otherwise well-formed scenario containing an invalid serialized `DiscountRate` fails through its domain codec without publishing a candidate.
- [ ] Strict restore rejects a changed value schema without declared compatibility even when the wire type is unchanged. An explicit domain migration can construct a valid target value and record the transformation.
- [ ] Historical migrations preserve unaffected state, report defaults/obsolete values and reject ambiguous paths without changing originals.

### 17.4 General correctness properties

Generate random finite typed graphs or a small typed test IR, random scenario branches, input edits and structural mutations. After each valid transition compare incremental results with a clean execution using a fresh cache, the same captured configuration and operation/context contract. Compare successful values and meaningful failure/blocked states. Check retained identity/state invariants and cache-key separation. Generate invalid edits and verify atomic failure. Test deterministic collection ordering and seeded stochastic submodels across execution orders and group insertion. Use concurrency tests for session CAS and in-flight scheduling, and benchmark realistic graph sizes and large numerical values.

A conformance property is stronger than a handful of examples: **for cacheable deterministic operations, incremental evaluation is observationally equivalent to clean evaluation of the same scenario under the same context.** Define the observation to include mathematical values, domain diagnostics and failure semantics, excluding operational timing/cache metadata.

## 18. Open implementation questions

The contracts above are deliberate design choices, but several Rust and workload-dependent details require prototyping:

- Phased generated interface/port implementation, deferred wiring state ownership, source spans and IDE support.
- Adapter traits for borrowed scalar/keyed/collection arguments without arity explosion or excessive allocation.
- Root configuration duplication and persistence bounds versus owned non-cloneable construction arguments.
- Stable lineage/key allocation, retired-key tracking and exact schema compatibility registry APIs.
- Structured argument-key representation, context versioning, cache memory accounting and optional exact equivalence.
- Ergonomics of cross-input validators, diagnostic adapters, typed bundles, named module arguments and field projection convenience.
- Fallible errors and panic policy; cancellation and parallel scheduler semantics under real numerical workloads.
- Retention format, provenance closure, historical artifact availability and model migration ordering.
- Realistic graph sizes, compilation/reconciliation cost, cache effectiveness and model source readability.

Do not expand the DSL until a representative model demonstrates that ordinary Rust functions, typed builder operations and the existing explicit dependency forms are insufficient.

## 19. Conclusion

Graphwright is a declarative computational modeling layer, not a programming language for mathematics. Modules express domain ownership. Values and explicit dependencies form a finite validated DAG. Scenarios hold immutable authoritative state. The executor evaluates only requested computations, reuses results under sound cache keys and records what happened. Structural changes recompile the desired topology and reconcile compatible state rather than mutating the running graph. Stable identities support comparison, persistence and evolution.

The initial objective is a robust headless core that makes realistic analytical models easy to read, execute, test, change and audit. UI is a future client of that core, not a source of its semantics.

> Someone unfamiliar with Graphwright should be able to understand the information flow from a model declaration. Someone inspecting an execution should be able to identify which declared values and implementation produced each retained result.

That is the acceptance criterion for additions to the public API.
