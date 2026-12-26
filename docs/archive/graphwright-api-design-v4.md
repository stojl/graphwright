# Graphwright — Core API Design v4

**A module-first, typed computational modeling layer for Rust, with incremental execution and auditable state.**

Status: design proposal, superseding `graphwright-api-design-v3.md` for the core API. All API signatures and macro syntax are proposed; they are not claims of implemented or compiled Rust code.

The candidate validator proposals in this document are historical. The current API puts domain checks in types, application commands, and fallible operations. [Current domain checks](../advanced.md#domain-checks)

> Save what the user specifies. Execute what the model requires.

## 1. Purpose and scope

Graphwright makes the computational structure of an analytical application readable directly from its Rust source. It should be possible to understand what is calculated, which quantities depend on which others, where a calculation belongs, and how repeated components are composed, without reading the engine internals or the underlying mathematics.

The library is intended for models such as pension liabilities, financial projections, allocation systems and economic calculations, where independently editable assumptions, repeated entities, reproducible scenarios and explanations of differences matter.

**Graphwright understands computational structure, not the meaning or origin of computational values.** Ordinary Rust domain types and functions define units, dimensions, currencies, value ranges and individual value invariants. Prefer strongly typed newtypes with validated constructors and deserialization where required. Express conversions in ordinary Rust domain functions. An exchange rate used in a currency conversion is an explicit dependency of that operation regardless of where it comes from.

Three layers remain distinct:

| Layer | Responsibility | Representation |
|---|---|---|
| Application and domain code | What values mean, how they are acquired, which are valid and how quantities are calculated | Ordinary Rust functions and types |
| Computational structure | Which quantities exist and how they depend on each other | Declarative modules or typed builder |
| Execution | When values are evaluated, reused, retained and compared | Graphwright core |

### 1.1 Scope decisions

The initial product is a **headless library**, not a UI framework. The core includes typed model construction, structural and cross-parameter validation, execution, immutable scenarios, incremental caching, structural reconciliation, graph inspection and execution comparison. Persistence and migration contracts are defined now but their full tooling follows a working core. Scenario sweeps are a thin service on top of the core.

No egui integration, Studio, widget bindings, generic form generators or rendering lifecycle are required for v4. A future UI can consume snapshots and submit the same commands as tests or CLI clients without special execution semantics.

The following are explicitly not initial goals: arbitrary Rust-to-graph compilation, general dynamic dependency discovery, implicit feedback iteration, distributed execution, arbitrary user-programmable serialized graphs, automatic differentiation, a general query language or a migration DSL.

### 1.2 Design invariants

| Invariant | Contract |
|---|---|
| Identity | A persistent identity never silently becomes a different logical entity. |
| Immutability | Published computational values do not observably mutate. |
| Dependency completeness | Model data enters through declared arguments, recorded immutable configuration or explicitly tracked context. Operations may observe outside state during execution, and the engine tracks the versions of the values they publish. |
| Snapshot isolation | An evaluation observes one immutable graph/scenario pair. |
| Cache soundness | A reused result matches the node's resolved arguments, operation, relevant context and invalidation generation. |
| Atomicity | A failed state or structural transaction publishes no candidate state. |
| Execution identity | Recorded outcomes belong to one execution and its captured scenario. Historical reads preserve the recorded outcome and value identity. |
| Ownership | Each parameter declaration owns one slot per module instance. Arguments and aliases resolve to the original value. |
| Reconciliation | Compatible surviving parameters retain their committed state, including explicit missing state. |
| Persistence | Ordinary model saves contain structural configuration, owned parameters and the identities and versions needed to restore them. |
| Failure isolation | Independent requested branches may finish despite other branches failing. |
| Auditability | Every retained result identifies its origin, operation, resolved arguments and dependency versions. |
| Front-end equivalence | Macro and builder produce the same validated representation. |
| Incremental equivalence | Cached and clean executions agree for deterministic operations in the same relevant context. |

The guarantees depend on the domain author honoring the documented value and operation contracts. Rust alone cannot prove mathematical purity or absence of interior mutation.

## 2. The desired authoring experience

A complete model reads like a description of its information flow:

```rust
module! {
    pub Portfolio(config specs: Vec<GroupSpec>) {
        pub module assumptions {
            pub param discount_rate: DiscountRate =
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
        pub param amount: CurrencyAmount = CurrencyAmount::usd_cents(10_000);
        pub param rate: DiscountRate =
            DiscountRate::from_fraction(0.05).expect("valid default discount rate");
        pub param years: Years = Years::whole(10);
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
| `Param<T>` | Typed handle for staged edits to an owned parameter | Bound to one graph revision |
| `Scenario<M>` | Graph, generated typed interface, structural configuration, committed parameters and node invalidation generations | Immutable snapshot |
| `Transaction<M>` | Staged parameter edits and node invalidations against a candidate graph | Temporary, mutable |
| `Engine` | Evaluation, cache, compilation and reconciliation services | Shared runtime |
| `Execution` | Outcomes and provenance for an evaluation request | Immutable once returned |
| `ExecutionSnapshot` | Optionally archived execution evidence and retained values | Immutable |
| `Session<M>` | Optional authoritative active scenario with optimistic publication | Mutable pointer to an immutable snapshot |

A scenario is never edited in place. A transaction produces another scenario. Several scenarios may share one compiled graph and immutable values. Structural edits produce a candidate graph revision. Neither an execution nor the cache owns authoritative parameter state.

```mermaid
flowchart TD
    D[Model definition and configuration] --> C[Compiler]
    C --> G[Immutable graph and typed interface]
    G --> S[Immutable scenario]
    I[Parameter state and node invalidation generations] --> S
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
    let market = tx.model().market.market_id;
    let as_of = tx.model().market.as_of;
    let discount = tx.model().assumptions.discount_rate;
    let group = tx.model().groups.get("group_b")?;
    let amount = group.amount;
    let spread = group.rate_spread;

    tx.set(market, market_id)?;
    tx.set(as_of, valuation_date)?;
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

`create` compiles and initializes a scenario with explicit missing states for unset required parameters. `edit` stages parameter writes and node invalidations while retaining the graph and interface. Evaluation starts only on demand. `evaluate` requests one target and its needed ancestors. `run_all` requests every canonical value, including private declarations. Node-level failures are execution outcomes that preserve successful independent results. The outer `Err` reports invalid requests or runtime infrastructure failures.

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
    pub fn new() -> Self;

    pub fn with_context(context: ExecutionContext) -> Self;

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

impl<M: ModelDefinition> Transaction<M> {
    pub fn set<T: Value>(&mut self, param: Param<T>, value: T) -> Result<(), EditError>;

    pub fn invalidate<T: Value>(&mut self, node: Node<T>) -> Result<(), EditError>;

    pub fn invalidate_id(&mut self, node: PersistentNodeId) -> Result<(), EditError>;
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
| Stable schema ID | Compatibility across graph revisions and persisted versions where applicable |
| Serialization codec | Persistent configuration and parameters, plus values explicitly selected for archival |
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

Defaults, configuration, computed values and edits use the same domain construction rules. Graphwright stores and passes the resulting `T` through typed handles.

### 4.2 Handles and ownership

```rust
pub struct Node<T> {
    graph: GraphRevisionId,
    slot: NodeIndex,
    marker: PhantomData<fn(T) -> T>,
}

pub struct Param<T> {
    node: Node<T>,
}
```

Fields are private and the builder controls construction. `Node<T>` and `Param<T>` can be `Copy`/`Clone` without requiring `T: Copy`/`Clone`. The invariant phantom type is intentional for typed identity. Every boundary validates graph ownership and expected type. The owning declaration exposes a writable `Param<T>` subject to visibility, and `param.node()` projects its read-only view. Constants, computed nodes, aliases and incoming bindings expose read-only handles. Transaction operations additionally check the canonical entry kind.

A handle is revision-local. Two value-only scenarios sharing a graph accept the same handles. A structurally rebuilt graph requires its newly generated handles. For deliberate cross-revision binding, use persistent IDs plus an expected kind and a declared schema where applicable.

```rust
let stable = baseline.graph().persistent_id(baseline.model().outputs.total)?;
let rebound = changed.graph().resolve_node::<CurrencyAmount>(stable)?;
```

`resolve_node` checks existence and runtime type. Persisted or cross-schema bindings additionally require declared schema compatibility or an explicit migration. Domain code determines compatibility when the value contract changes.

### 4.3 Operations and application resources

Ordinary Rust operations borrow their declared dependency values and publish owned, semantically immutable values. They can do mathematics, read from outside systems or transform prior results. File, database and API clients, credentials, I/O implementations and domain validation belong to application code. Graphwright schedules each operation through the same DAG, demand, error and cache mechanisms.

Declare model-controlled choices such as dataset selectors, as-of dates, solver settings and seeds through typed dependencies or recorded operation configuration. An operation may observe external state at the time it runs. The returned value represents that observation and may differ on a later invocation under the same key. All successful results are eligible for ordinary cache reuse. Use explicit invalidation when the caller requires a new observation. Operations must tolerate retries and reuse and must leave committed state and published values immutable. Applications should perform writes to outside systems through their own service workflows because demand and cache reuse make operation invocation counts unsuitable for side effects.

`Engine::with_context` supplies immutable, typed application resource bindings to model construction. Builder registrations can resolve and capture a binding once when wiring an ordinary operation, as in §7.3. The captured handle supplies a capability such as a database reader or a test fixture reader. The operation retains the binding and records its opaque context identity. Connection pooling and credential renewal can occur behind the handle while preserving the same visibility and read semantics. A change to the selected backend, visibility scope, numerical settings or other semantics requires compiling with a new binding and context identity. Changes to records on the same backend are observed when the operation next executes. Keep mutable model settings and untracked captures out of the resource implementation. Resource handles, secrets and connections stay in application setup.

Construction and restore bind resources without invoking operations. Each graph retains the bindings it was compiled with, so evaluating it through an engine with a different construction context cannot change an existing operation's binding. A cancellation/progress context, if supported later, may communicate operational state. Any setting that can change the successful result belongs in explicit data or recorded context.

An operation identity records the logical operation, its version and a conservative implementation/build identity covering relevant helper functions, constants, dependencies and compiler options.

## 5. The module language

### 5.1 Modules organize; nodes compute

A module is a named container of parameters, constants, computations, aliases and submodules. It is not a value, cache, runtime or execution boundary. A collection is a module containing keyed instances of a common template. The root is simply a module used as the model definition.

```rust
module! {
    pub Market() {
        pub param market_id: MarketId;
        pub param as_of: ValuationDate;
        pub try node historical: HistoricalData = load_market_history(market_id, as_of);
        node cleaned: CleanedData = clean_data(historical);
        node returns: Returns = calculate_returns(cleaned);
        pub node forecast: Forecast = calculate_forecast(cleaned);
        pub node volatility: Volatility = calculate_volatility(returns);
    }
}

module! {
    pub Asset(forecast: Forecast, rate: DiscountRate) {
        pub param terms: AssetTerms;
        node cashflows: Cashflows = project_cashflows(terms, forecast);
        pub node valuation: Valuation = value_asset(cashflows, rate);
    }
}
```

Incoming computational arguments are read-only references to existing values. A receiver can use a `DiscountRate` supplied by a parameter, a constant or a computed node through the same signature. The compiler records the binding and resolves it to the original canonical value and version. `terms` is an owned parameter for each `Asset` instance. Two assets wired to the same `rate` share its value and version, and an edit at the owning declaration reaches both through their normal dependency edges.

`pub` exposes a member through the generated typed interface; private members remain inspectable by the core. Rust source namespaces organize definitions; Graphwright namespaces organize instances. A private entry is not a security or audit boundary.

Require explicit types on **all** computed nodes in the initial macro. Optional inference for private declarations is a later ergonomic refinement after proving the phased construction implementation.

### 5.2 Inline, reusable and repeated instances

```rust
module! {
    pub Model(config specs: Vec<AssetSpec>) {
        pub module assumptions {
            pub param rate: DiscountRate =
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

All three forms use the same organizational tree. Multiple instances of one template have independent local parameters and outputs, but can share upstream nodes.

### 5.3 Scope, forward references and mutual dependencies

Local names resolve lexically. Inline modules may see enclosing scope members, even later declarations. Reusable modules receive dependencies explicitly and cannot look up a parent or global graph. The parent decides how children connect. Cross-instance references respect public visibility.

```rust
module! {
    pub Economy(taxes: CurrencyAmount) {
        pub param assumptions: Assumptions;
        pub node gross_income: CurrencyAmount = calculate_income(assumptions);
        pub try node net_income: CurrencyAmount = subtract_amounts(gross_income, taxes);
    }
}
module! {
    pub Taxation(income: CurrencyAmount) {
        pub param rate: TaxRate =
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

### 5.4 Configuration, parameters, constants and references

| Concept | Meaning |
|---|---|
| `config` | Structural configuration determining model composition, keys and construction defaults |
| `param` | Owned, persistent user-specified state, possibly missing |
| `const` | Immutable value supplied by the definition or its configuration at construction |
| `node` | Operation that produces a typed value from declared dependencies on demand |
| `module` | Organizational container for declarations and instances |
| Incoming arguments and aliases | Read-only references to canonical values |

```rust
module! {
    pub Bond(config spec: BondSpec, curve: YieldCurve) {
        pub const maturity: Years = spec.maturity;
        pub param notional: CurrencyAmount = spec.initial_notional;
        pub node value: CurrencyAmount = price_bond(notional, maturity, curve);
    }
}
```

A `param` can appear at the root or in any inline, reusable or keyed module instance. Each declaration owns exactly one slot in its instance. Construction defaults initialize new slots. A `const` gets its value from the definition or configuration on every compilation and carries a value version and provenance. Changes to its value invalidate dependent computations across graph revisions. Configuration used by computation must be exposed as a constant or recorded in the operation definition. A structural specification may also supply the initial default for an owned parameter.

Structural configuration and defaults must be deterministic and side-effect-free with respect to construction. Computational references cannot be read during construction. Configuration expressions must be evaluated once per relevant declaration per compilation, not once in declare and again in wire. Collection order is recorded, not inferred from randomized map iteration.

### 5.5 True cycles and recurrence

Reject cycles in the actual potential node DAG, including self-loops and alias cycles that resolve to no value. Error diagnostics show readable node paths and, when practical, source spans. A compiler must never interpret a cycle as an implicit fixed-point algorithm.

Use an explicit fallible mathematical solver:

```rust
module! {
    pub EquilibriumModel() {
        pub param assumptions: Assumptions;
        pub param settings: SolverSettings;
        pub try node equilibrium: Equilibrium = solve_equilibrium(
            assumptions, settings
        );
        pub node growth: GrowthRate = extract_growth(equilibrium);
    }
}
```

Settings include initial conditions, tolerances and iteration limits. Retain convergence diagnostics. A finite temporal recurrence can be unrolled via keyed members or the builder. A single function returning a time series is preferable when period-level audit and caching are not needed. General recursive module instantiation is deferred; the organizational tree is always finite.

### 5.6 Acquiring data in an ordinary node

```rust
module! {
    pub EmployeeGroup() {
        pub param company: CompanyId;
        pub param valuation_date: ValuationDate;
        pub param discount_rate: DiscountRate;

        pub try node employees: EmployeeData =
            load_employees(company, valuation_date);

        node cashflows: Cashflows =
            project_cashflows(employees);

        pub node liability: Liability =
            discount(cashflows, discount_rate);
    }
}
```

`load_employees` is an application function. It reads and validates data and returns an owned `EmployeeData` or an ordinary operation error. An application can bind a client through typed builder registration (§7.3). The graph orders and caches `employees` by the same rules as `cashflows` and `liability`. For example, changing only `discount_rate` leaves a valid retained `employees` result eligible for reuse.

## 6. Collections and richer dependency patterns

### 6.1 Independent instances and nested collections

```rust
module! {
    pub Group(forecast: Forecast, shared_rate: DiscountRate,
              config defaults: GroupDefaults) {
        pub param amount: CurrencyAmount = defaults.amount;
        pub param rate_spread: RateSpread = defaults.rate_spread;
        pub param years: Years = defaults.years;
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
            group.id.clone() => EmployeeGroup()
        };
        pub try node liability: Liability = sum_liabilities(groups[*].liability);
    }
}
module! {
    pub PensionModel(config spec: ModelSpec) {
        pub module companies = for company in spec.companies {
            company.id.clone() => Company(company)
        };
        pub try node liability: Liability = sum_liabilities(companies[*].liability);
    }
}
```

Each keyed `EmployeeGroup` owns its three parameter slots. A structural transaction can add a group and populate those slots through the new typed interface in the same commit (§8.4). Evaluating a single group's liability demands that group's employee operation. Evaluating a company rollup demands the employee operations of the groups needed by the rollup. Group identity and membership follow the same rules as every other collection.

The generated interface provides deterministic keyed lookup and iteration.

```rust
let company = scenario.model().companies.get("company_a")?;
let group = company.groups.get("group_b")?;
let liability = group.liability;

for (key, group) in company.groups.iter() {
    let node = group.liability;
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

A temporal model with a special first-period parameter and predecessor links can use the builder initially. Structural selection of a predecessor handle, optional parent and heterogeneous instance templates should be expressible through the builder before deciding additional macro grammar.

### 6.4 Collect, aggregate, redistribute

```rust
module! {
    pub DemandGroup(fraction: AllocationFraction) {
        pub param population: u32;
        pub param demand_per_person: DemandPerPerson;
        pub node demand: Demand = calculate_demand(population, demand_per_person);
        pub node allocation: Demand = allocate(demand, fraction);
        pub node unmet: Demand = subtract_demand(demand, allocation);
    }
}
module! {
    pub AllocationModel(config specs: Vec<GroupSpec>) {
        pub param capacity: Capacity;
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

An ordinary call `select(method, traditional, stochastic)` demands all three arguments. It must not be interpreted as lazy branching. Expensive alternatives or branches requiring unavailable parameters need explicit conditional demand.

Target syntax (after the static executor is proven):

```rust
module! {
    pub Pension() {
        pub param method: PensionMethod;
        pub param assumptions: Assumptions;
        pub param simulation: SimulationSettings;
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

Record the actual selected arm, selector version and selected value version. The cache key also includes the conditional operation's static branch map. Only the active branch contributes a value version. A change to the static branch map may invalidate the conditional node even if the current choice is unchanged.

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

An alias has an organizational path and points to a canonical value identity. It does not get its own cached result or comparison entry. Aliases expose read-only handles even if they refer to parameters; writable parameter ownership remains with the owning module. Alias paths are inspection metadata, and alias resolution precedes DAG validation.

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
| `PersistentNodeId` | Logical canonical parameter, constant or computed value within a lineage |
| `GraphRevisionId` | Unique identity of one immutable compiled topology |
| `ScenarioId` | Unique identity of one immutable scenario snapshot |
| `ValueVersionId` | Unique immutable value occurrence, shareable across compatible snapshots |
| `ExecutionId` | Identity of one execution request |
| `OperationVersion` | Logical operation plus registered implementation/build information |
| `InvalidationGeneration` | Runtime cache-key component selecting a node's initial or explicitly invalidated generation |
| `SchemaId` | Stable, versioned identity for a domain-declared value or configuration contract |

A lineage is created deliberately with a new model and retained across branches, structural edits and restore. Independently created models must not accidentally share cache namespaces. Comparison across independent lineages may use an explicit alignment policy based on model definition and relative stable keys; it is not automatic identity equivalence. Loading a saved scenario preserves its lineage and logical IDs, but does not restore process-local graph slots or trust serialized cache identities as proof of validity.

Use a module's parent persistent identity and stable local key to derive hierarchical identities. An explicit stable key decouples source names from identity and appears after the name and before the type.

```rust
pub param discount_rate @ "discount-rate": DiscountRate =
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

1. **Declare:** evaluate configuration, reserve parameter, constant and computed entries, generate typed interfaces, allocate typed incoming port placeholders, capture structural key expressions and per-instance construction state. Enumerate entire collections before wiring member dependencies.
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
let salary = scope.param_with_default("annual-salary", initial_salary)?;
let probability = scope.param_with_default("employment-probability", employment_probability)?;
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

The application supplies an `EmployeeReader` through the engine's construction context.

```rust
let context = ExecutionContext::new()
    .with_resource(employee_reader, reader_binding_version)?;
let engine = Engine::with_context(context);
```

The model definition wires the employee operation with an ordinary fallible registration.

```rust
let reader = scope.context().resource::<EmployeeReader>()?;
let employees = scope.reserve::<EmployeeData>("employees")?;
scope.define_try2(employees, company.node(), valuation_date.node(), move |company, date| {
    reader.load_employees(company, date)
})?;
```

In this example `company` and `valuation_date` are owned parameter handles. A receiver using incoming handles would wire those handles directly. `resource` resolves an immutable typed binding in memory. The compiler records the construction context identity in operation descriptors, conservatively including all bindings initially. The closure invokes the reader only when the node executes. The reader and its methods are application-defined Rust code.

The full protocol must allow typed ports and deferred wiring across module boundaries, not merely one-step sequential construction. Generated interfaces are concrete named types with public typed fields, including `ModuleCollection<Group>`, and module IDs for subtree inspection. The builder should be able to implement equivalent named interfaces manually. Do not promise private-node inference, perfect IDE support or unrestricted recursive construction before verifying them in Rust.

## 8. Scenario state, validation and transactions

### 8.1 Immutable scenarios and missing values

A scenario captures the structural configuration, immutable graph and generated interface, committed parameter records, lineage and revision metadata, and the initial runtime cache generation with sparse overrides for explicitly invalidated nodes. Its graph supplies immutable constants. Computed values belong to evaluation and retention. A scenario can be incomplete.

A parameter slot has two states, `Missing` and `Present(value, value_version)`. A present domain `Option<T>::None` still has a value version. Missing parameters block only requested dependent computations. `Scenario::readiness(targets)` may report known missing dependencies and distinguish potential conditional requirements from requirements of a known selected branch. A readiness report never executes a node.

A value transaction can explicitly clear a slot where the model permits incomplete state. A separate completeness check can be required by a workflow before saving a finalized scenario or publishing a formal result. No placeholder zero or stale value stands in for missing data.

Defaults initialize new slots once. Surviving slots retain their committed state, including explicit missing state; a new default must not silently fill or reset them. Reset is an explicit transaction using the current graph revision's declared default, with an error when no default exists (clearing is separate).

Root configuration must support deterministic reconstruction and an isolated candidate copy. A simple initial `ModelDefinition::Config: Clone + Send + Sync + 'static` bound is acceptable if `Clone` provides logically independent immutable data for candidate edits. Later persistent configuration structures or registered copy strategies can relax that bound. Config is subject to the same no-hidden-mutation rule as values.

### 8.2 Validation layers

| Layer | Timing | Outcome |
|---|---|---|
| Structural validation | Graph compilation | Invalid topology rejected |
| Individual value invariants (domain type) | Domain construction and deserialization | Invalid values fail to construct |
| Cross-parameter / cross-configuration validation | Entire candidate transaction | Inconsistent committed state rejected |
| Readiness/completeness | Workflow or evaluation demand | Missing parameters identified, requested branches blocked |
| Mathematical feasibility | During execution | Affected computation fails or returns diagnostics |

A retirement model can define a `RetirementAge` newtype whose constructor accepts ages from 18 through 100. A cross-parameter validator checks that the retirement age is at most the maximum age, even when each age is valid on its own.

```rust
module! {
    pub Retirement() {
        pub param retirement_age: RetirementAge;
        pub param maximum_age: Age;
        validate ages = validate_ages(retirement_age, maximum_age);
    }
}
```

`validate_ages` is an ordinary fallible function over borrowed values. Graphwright runs these functions to check relationships among parameters, configuration and structural facts. Initially validators may depend only on parameters, constants and explicitly declared structural facts. A validator executes against the complete candidate state after staged writes and reconciliation. A missing dependency leaves validation pending. An execution reports relevant pending validations and missing parameters. A strict finalized-state workflow can reject any pending validators.

If a rule must handle absence explicitly, register an absence-aware validator with a distinct contract. Validate membership rules such as a required nonempty collection structurally. Use typed projections of candidate parameter values for cross-parameter rules such as weights summing to one. Return all useful violations with affected paths and rule identifiers and leave candidate values as staged.

### 8.3 Edits within one graph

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

`Transaction::set` accepts a value of type `T` for a `Param<T>` and checks handle ownership and writability. The caller constructs the domain value before staging it. A transaction checks cross-parameter and cross-configuration rules against the whole candidate. If any validation fails, no new scenario is returned. The original remains intact. A newly assigned value gets a fresh globally unambiguous value version even if equal to the old value, unless a registered exact equivalence mechanism establishes reuse. Unchanged slots retain their version IDs.

An application can explicitly invalidate any computed node in the candidate graph. Use a typed handle or resolve a persistent ID in the candidate lineage through `invalidate_id`, including for private nodes exposed by inspection. A reference to a computed node targets its canonical identity. A parameter, constant, stale graph handle or unknown identity produces an edit error.

```rust
let renewed = engine.edit(&baseline, |tx| {
    let historical = tx.model().market.historical;
    tx.invalidate(historical)?;
    Ok(())
})?;

let total = renewed.model().outputs.total;
let renewed_execution = engine.evaluate(&renewed, total)?;
```

Commit assigns a fresh, cache-scope-unique invalidation generation to each targeted node. Repeated requests for the same node within a transaction coalesce. Separate committed invalidations receive distinct generations, including on sibling branches. The new scenario inherits other nodes' generations. Its first demand for the invalidated node, with ready dependencies, bypasses every result from earlier generations. A successful result becomes eligible for reuse in the new generation. Invalidating several nodes and staging parameter writes share the same atomic commit. Invalidation itself schedules no work and leaves the base scenario, its cache namespace and existing execution records intact.

### 8.4 Unified structural and value transaction

Use one atomic transaction with an explicit configuration phase followed by edits against the compiled candidate. This gives the caller typed handles for instances added by the configuration change and supports parameter writes and invalidations in a single commit.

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

The second closure can initialize required new parameters and repair surviving values in the same transaction. Use explicit domain configuration commands to edit collection membership. Batching additions, removals and changes results in one candidate graph and scenario publication.

Copy configuration, apply commands, compile candidate topology and reconcile surviving parameter slots and invalidation generations. Apply explicit migrations, initializations and staged edits. Validate the final state and commit a new immutable scenario with any newly requested generations. Compilation, migration or validation errors return no scenario. Evaluation failures after the commit leave committed state intact. Schema-incompatible values require explicit migration or replacement before final state validation.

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

Reject stale publication explicitly. Callers may retry or rebase with a domain-specific policy. A session must accept only a compatible lineage and model. Historical restore is a separate explicit command when identity namespaces differ. Each execution records its own outcomes against its captured scenario even if the session advances or another execution evaluates against the same snapshot. Session observers can receive version-tagged change records later without changing the execution contract.

## 9. Structural reconciliation

### 9.1 Recompile topology, preserve compatible state

Start with full topology compilation of the desired configuration. Reconcile by persistent identities using new revision-local graph indices, rather than mutating an existing live DAG. Separate compiler from reconciler and executor.

```mermaid
flowchart TD
    A[Base graph and scenario] --> R[Reconciler]
    B[Candidate configuration] --> C[Compile candidate graph]
    C --> R
    R --> S[Match logical IDs and schemas]
    S --> T[Reconcile parameters, constants and invalidation generations]
    T --> U[Apply staged parameter edits and invalidations]
    U --> V{Validate final state}
    V -->|Reject| X[Base remains unchanged]
    V -->|Accept| Y[New immutable scenario]
    Y --> E[Demand-driven evaluation]
```

Retained parameters with compatible kind, type and declared schema preserve their values and versions. New parameters initialize from typed defaults or remain missing. Removed values disappear from the active scenario but remain accessible through retained historical snapshots. Domain code supplies compatibility decisions or explicit migrations when a value contract changes. The final candidate is checked against its cross-parameter and structural rules. Changed defaults alone never change surviving parameter state.

For retained constants, exact trusted equivalence can preserve their value version; without it assign a fresh version conservatively. Changing a config field that is not exposed as a computational constant and has no effect on operation signatures must not force all mathematical nodes to run again.

Classify retained, added, removed, rewired, schema-changed, implementation-changed and metadata-only entries. Record membership and order changes. Inherit the invalidation generation of each surviving compatible computed entry, including rewired entries whose logical identity and output contract survive. New entries start at the initial generation. Rebuild operation descriptors and use the ordinary cache-key checks for reuse.

### 9.2 Example: adding a group

Before: `groups = [A, B, C]`. After: `[A, B, C, D]`.

| Quantity | Expected treatment |
|---|---|
| A/B/C parameters | Retain values and versions |
| A/B/C local projections and values | Reuse if exact dependency and operation keys still match |
| Shared forecast | Reuse if unchanged |
| D parameters | Initialize defaults or explicit candidate writes |
| D computations | Evaluate when demanded |
| Total, risk and table | New argument descriptors; reconsider |
| Unrelated outputs | Do not evaluate unless requested |

In the aggregate-and-redistribute pattern, local demands for A/B/C remain eligible for reuse, but the total demand, allocation fraction and downstream allocations have changed dependency signatures or versions. Reordering conservatively invalidates ordered aggregates, not each group's local calculations. Changes to informational labels and descriptions are metadata-only changes.

### 9.3 Why full topology compilation is acceptable initially

Metadata rebuilding and mathematical recomputation are different costs. Full compile + reconcile simplifies cycle detection, aliases, structural validation, atomicity and concurrent execution. Measure graph size and edge count, compilation latency, reconciliation and cache hit ratios on real models. Optimize incremental compilation only after measuring a bottleneck. Public semantics should not depend on the implementation strategy.

## 10. Incremental execution and cache correctness

### 10.1 Evaluation algorithm

An execution request contains an immutable scenario, a set of requested canonical values and a retention policy. For ordinary nodes recursively demand or schedule the required predecessors, gather outcomes and arguments and resolve the cache key. For a conditional node demand the selector first, then the active branch. With ready dependencies, execute a demanded node when no valid cached result is available. A changed dependency version, operation, relevant context or explicit invalidation generation yields a different key. A matching retained cache entry can be reused for that key. Independent requested branches may run even if one branch fails. Deduplicate identical required canonical nodes within a run.

Graphwright tracks computational validity relative to the captured scenario and recorded context. An explicit invalidation requests a new evaluation of the named operation when it is next demanded (§8.3). The engine performs no external change detection, polling, automatic expiration or time-to-live checks.

The first executor can be single-threaded and deterministic in scheduling. Parallel scheduling of independent ready nodes is an optimization, not a semantic change. The graph includes forward/reverse adjacency and argument descriptors; a demand-driven executor may memoize outcomes without maintaining global dirty state. Graph revisions and scenario IDs are not unconditional cache-key components: value-only scenario branches and harmless structural edits can share results when validity is established.

### 10.2 Value versions are not local counters

A scenario fork can produce two different values with the same branch-local revision number. Therefore all immutable value versions must be unique within the cache's validity scope, e.g. an engine epoch plus a monotonic counter, or another collision-checked unique identity. Sharing a value across scenarios shares its version; independent writes produce distinct versions. On restore, assign fresh runtime versions to restored parameters and reconstructed constants. A persisted revision counter or a value's pointer address does not establish version identity.

Computed values also receive unique versions. A cache hit returns the original immutable value and version. Consumers of a newly evaluated value use its version and reconsider their own cache keys. A later exact-equivalence optimization may preserve a previous version while recording the new computation event, including after explicit invalidation. The targeted operation must still execute for the new generation. Approximate or tolerance-based comparison is insufficient for cache validity.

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
    invalidation: InvalidationGeneration,
}
```

`OperationSignature` includes the resolved static argument descriptors, registered operation settings and relevant configuration, including ordered collection membership and branch maps. `ArgumentVersion` preserves argument position, scalar versus projection, canonical dependency identity and value version, and ordered keys where supplied to the function. For a conditional operation it includes the selector and active arm. Hashing may index entries. Equality requires the full key or a documented collision-safe verification mechanism.

`subtract(a, b)`, `subtract(b, a)` and `subtract(a, a)` are distinct calls. A single projection of two values is different from two scalar arguments. Deduplicated scheduler edges cannot serve as the cache signature.

Conservative initial policies:

- Use a build identity that covers relevant transitive code and numerical dependencies. Invalidate across differing builds by default; do not infer compatibility from an unchanged function name.
- Include all recorded execution context in the key initially; refine to per-operation relevance only when safe.
- Preserve parameter and constant versions across compatible edits according to the reconciliation rules in §9.1.
- Cache successful results only; failed, blocked or cancelled outcomes are not valid values. A later policy may cache explicitly deterministic failures, but retry semantics must be defined.
- Do not require content hashing for all values. Optional exact fingerprinting must define canonical representation, NaN and signed-zero treatment, and equivalence relevant to downstream computation. A digest collision cannot silently equate values.
- No cross-process computed cache reuse initially. Persisted results are audit artifacts, not trusted cache entries.

The invalidation generation belongs to the target node and participates in cache lookup and in-flight deduplication. No cache entries are deleted to invalidate a node. Descendants reconsider their own keys using the actual dependency versions. Independent branches and inactive conditional arms need no invalidation walk. Untracked changes to computational settings or published values violate the operation and value contracts. Two new executions may observe different values even at the same key if the operation is evaluated again, for example after eviction.

### 10.4 Reuse across scenario branches and graph revisions

Suppose a baseline is forked into rate 4% and rate 6% scenarios. Both have identical historical market data and forecast computation keys and can share cached values and provenance. Rate-dependent operations have different keys. The same applies to adding a group with unchanged dependencies for existing groups. If one branch invalidates its market history operation, its new generation isolates that operation's results from the baseline and its sibling.

Cache entries retain the provenance of their original producer. Each consumer execution records a reuse event pointing to that producer. A late execution from an old scenario may populate the shared cache under its own valid key; a newer scenario can reuse that result only if its key matches. It cannot publish the result as an unqualified current value.

### 10.5 Scheduling and cancellation

A synchronous evaluation API is sufficient first. Add bounded parallel execution later using ready-node scheduling with stable dependency order. A long-running synchronous mathematical function cannot generally be interrupted safely. Distinguish cancellation of queued work from cooperative cancellation inside an operation. Never use thread termination as an ordinary cancellation mechanism. A canceled execution may return already completed node outcomes; it cannot publish incomplete values as ready.

For future background evaluation expose policies orthogonal to the graph: on-demand, manual, latest-only (coalesce obsolete pending requests), and every-revision. Deduplicate compatible in-flight work by the full cache key where useful. A request releasing interest must not cancel work still needed by another requester. Preserve scenario isolation, bound worker pools, and avoid unbounded nested parallelism with numerical libraries. None of these requires UI-specific dependencies.

## 11. Outcomes, diagnostics and retention

### 11.1 Outcomes of a recorded execution

A finalized execution returns a per-node outcome. Pending/running states belong to a future execution job view, not to a completed historical record. Illustrative states:

```rust
pub enum Outcome<T> {
    NotRequested,
    MissingParam,
    Ready(T),
    Failed(NodeError),
    Blocked(BlockReason),
    Cancelled,
    Evicted(ValueSummary),
}
```

A typed read may expose `Outcome<&T>` or an equivalent borrowed view. `Execution::get` succeeds only for available recorded values. Read errors distinguish wrong graph or type from missing, failed, blocked, not requested or evicted. `Evicted` records a successful evaluation whose value contents are unavailable. Each record belongs to its execution and captured scenario. A later evaluation or invalidation leaves that record intact.

Failure propagation is local to dependency closure. A blocked node records the original failure/missing-parameter cause(s) with dependency paths; it is not reported as a second independent mathematical failure. Aggregate operations do not silently discard unavailable members. An explicit `Option<T>` or domain status value is different from a failed engine node.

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
| Scenario values | Owned parameters and graph constants | Retained by snapshot |
| In-flight dependencies | Values needed by active evaluations | Pinned until no longer needed |
| Runtime cache | Optimization | Bounded, evictable |
| Execution values | Typed retrieval and comparison | Explicit retention policy |
| Audit metadata | Origin, versions, outcomes, diagnostics | Independently retainable |
| Execution archive | Recorded execution evidence and optionally persisted values | Inline encoded values or verifiable immutable artifacts |

Default evaluation retains requested target values, with provenance for all demanded nodes. `run_all` retains all values by default for regression comparison. Provide a configurable request API later to retain all, targets, selected modules or nodes, or evidence only. A retained execution pins its selected immutable value references independently of the cache. Expose accounting for caller-retained snapshots because the cache budget constrains only cache-owned references.

Historical retrieval uses the recorded execution and value identity. Return the pinned value, recover and verify the corresponding immutable artifact, or report unavailable contents while preserving the original outcome and provenance. A lookup by the current semantic cache key could retrieve a newer observation and is unsuitable for historical recovery. Graphwright never invokes an operation to fill a missing historical value. A digest alone may preserve evidence with no value available for numerical comparison. These rules apply to all nodes.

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

Optional labels and descriptions are informational metadata for inspection and reporting. Graphwright excludes them from persistent identity, schema compatibility, dependency resolution, validation and cache signatures. Model data such as a name used to compute a table belongs in an explicit typed parameter or constant.

### 12.2 Provenance record

For each demanded canonical value, record its persistent identity, execution and captured scenario/graph, outcome and value version where present. For computed nodes also record the operation/build/schema identity, resolved arguments, dependency versions, relevant context, invalidation generation, diagnostics and original producer for a reused result. For parameters and constants, record their origin and relevant migration history. Timing, CPU usage, estimated size and worker information are optional operational evidence. An application can include dataset identifiers or checksums in an ordinary result or structured diagnostic when those facts matter.

A successful execution should be explainable even if values have been evicted. However, metadata alone cannot recreate a result or prove numerical equality. Preserve enough referenced provenance to avoid dangling producer references in persisted audit artifacts; either retain a closed provenance subset or explicitly mark missing historical evidence.

### 12.3 Comparison

Compare scenario configuration and parameters separately from execution results. Align canonical nodes by persistent identity within a lineage, or by an explicit cross-lineage/migration alignment. Distinguish added, removed, renamed, schema-incompatible, unavailable and changed entries. Alias entries are not duplicate computational results.

```rust
let parameters = baseline.compare(&candidate)?;
let before = engine.run_all(&baseline)?;
let after = engine.run_all(&candidate)?;
let diff = before.compare(&after)?;
let first = diff.first_divergences();
```

Comparison is type-specific: exact equality for appropriate discrete values; absolute/relative tolerances for floating-point values; key/time alignment and element summaries for arrays, tables and domain types. Domain code supplies comparison policies for its types, including how to interpret amounts or rates. Specify NaN, infinity, signed zero, missing data and tolerance boundary policies where applicable. Register comparison independently of persistence. A codec describes the wire representation and does not imply a comparison rule for the decoded value. Unregistered types report unavailable. The built-in floating-point comparator uses exact numeric equality, treats signed zeros as equal, and groups NaNs for reporting. Domain comparators may choose other rules or tolerances. Comparison results are excluded from cache equivalence.

Classify parameter, structural or argument, implementation or context, and invalidation changes separately from value, diagnostic and outcome differences. Attribute a divergence only to the extent supported by comparable dependencies, operation, context and recorded evidence. Two executions can record different observations even when their declared dependencies and operation match.

Define `first_divergences()` as a frontier of observed differences: on a chosen graph/demand view, return divergent comparable nodes with no observed divergent comparable ancestor, and report gaps where unavailable or incompatible ancestors prevent stronger claims. Distinguish source-level changes from computed differences. For changed topology, compute frontiers on each graph separately; the union of two acyclic graphs may itself be cyclic. Report basis and alignment rather than inventing one global topological order. First observed divergences are not causal proof. Controlled counterfactual evaluations can isolate assumption versus methodology effects later.

Subtree comparisons filter by logical module IDs; if a result depends on nodes outside that subtree, retain links to external causes. Do not pretend module boundaries isolate computation.

### 12.4 Reproducibility levels

| Level | Meaning |
|---|---|
| Recoverable model state | Structural configuration and parameters can be restored under a compatible schema |
| Historical reconstruction | Recover the recorded outcomes and any values preserved by retention or archiving, with explicit gaps |
| Logical rerun | Evaluate a new execution using the same declared model, implementation, explicit data and settings |
| Numerical reproduction | Compare a rerun with the original under an agreed policy |
| Exact reproduction | A rerun matches bitwise or under registered exact semantic equivalence, where supported |

Loading a model permits a new run. Its operations may depend on external state, stochastic behavior or platform-sensitive numerical code. A rerun can claim exact reproduction only when the operation contracts and evidence establish it, including relevant immutable data, historical implementation, transitive libraries and numerical settings. Reconstructing a historical execution instead uses captured evidence and immutable values (§11.3) and never reexecutes its operations.

For stochastic models use explicit seeds and stable stream derivation from persistent logical instance/operation identities and simulation indices, not scheduling order. Scenario sweeps can intentionally use common random numbers when that is the domain policy. Adding an unrelated group or changing execution order must not silently change existing streams. Record RNG algorithm/version as part of implementation/context. Floating-point reduction order is semantically relevant; deterministic collection order alone does not ensure deterministic parallel floating-point math inside domain functions.

## 13. Model persistence, execution archives and evolution

These are core-compatible contracts, not prerequisites for the first executable prototype. Implement basic scenario persistence and explicit migrations after in-memory snapshot/reconciliation semantics are proven.

### 13.1 Scenario versus execution artifacts

An ordinary model save contains only structural configuration, one record per owned parameter (including explicit missing state), and the persistent identities and relevant schema, format and version information needed to restore them. Preserve model and lineage IDs and the module and entry identity metadata needed for reconstruction and evolution, including retired identities where applicable. A parameter passed through multiple ports or aliases still has one record at its owning identity.

Omit constants reconstructed from the definition or config, incoming and alias bindings, resolved dependencies, computed values (including acquired datasets), execution outcomes, value versions, invalidation generations, resource handles and cache contents. The compiled definition reconstructs topology and constants from the saved model state. This keeps serializable model types limited to persistent configuration and owned parameters. A parameter can contain a user-specified key or data value, while the result of fetching data using that key is an ordinary computed value.

Illustrative versioned JSON:

```json
{
  "format_version": 1,
  "model_definition": "portfolio",
  "model_schema_version": 2,
  "lineage": "portfolio-instance-001",
  "implementation_id": "portfolio-build-2026-12",
  "configuration": {"groups": [{"id": "g001", "label": "Active members"}]},
  "parameters": [
    {"id": ["groups", "g001", "rate-spread"], "schema": "rate-spread/v1",
     "state": "present", "value": 0.02}
  ]
}
```

The example shows part of the wire format. Persistent configuration and parameter types require stable schema IDs and registered codecs, initially Serde-based. Values saved in an optional execution archive need suitable codecs or artifact adapters for that archive. Ordinary model saving and execution impose no serialization bound on computed types or reconstructible constants.

Domain codecs deserialize through validated constructors or equivalent checked conversions, including for domain values nested in configuration and retained execution results. For example, a Serde `try_from` conversion for `DiscountRate` can delegate to `DiscountRate::from_fraction`. Graphwright checks the artifact structure and declared schema compatibility, delegates decoding to the registered codecs and reports codec errors without publishing a scenario.

Saving should use atomic replacement or a new versioned artifact. Malformed files, unknown future versions, mismatched identities and missing required model state fail explicitly.

### 13.2 Restore and migration

```rust
store.save("baseline.json", &baseline)?;
let saved = store.load("baseline.json")?;
let restored = engine.restore::<Portfolio>(&saved, RestorePolicy::Strict)?;
let total = restored.model().outputs.total;
let rerun = engine.evaluate(&restored, total)?;

// Or inspect a proposed upgrade without touching an active session.
let upgraded = engine.upgrade::<Portfolio>(&saved)?;
let candidate = engine.restore::<Portfolio>(&upgraded.scenario, RestorePolicy::Strict)?;
```

Restore compiles the saved configuration, reconstructs constants and references, and installs exactly the committed parameter states in the file. The candidate receives fresh runtime value versions and a fresh initial cache generation for all computed nodes. Even a zero-dependency node starts cold when the saved model is restored into the same engine. Branches and revisions derived from that restored scenario can share results through ordinary key matching. Strict restoration rejects implicit defaults, discarded records or unapproved schema migrations. It may report implementation differences when the state contract is compatible. Explicit missing state can round-trip under strict restoration. A workflow can separately require finalized state.

Restore runs compilation and candidate validation without executing computed nodes. The first demand after restore evaluates the required computed predecessors under the currently bound operations and application resources. The same rules apply to a data-loading node in a nested module. Unavailable data is reported at evaluation through the node's normal failure outcome, subject to the dependencies actually demanded.

| Change | Required policy |
|---|---|
| Add/remove a computed node | State may remain compatible; numerical results may change |
| Change implementation | Invalidate cross-build cache by default; report difference |
| Add parameter with approved default | Explicit upgrade initializes and reports it |
| Add required parameter without default | Explicit migration/value or recorded incomplete state if policy permits |
| Rename with retained stable key | Preserve identity; Rust source compatibility is separate |
| Move across parents | Explicit identity mapping or retained independent identity |
| Remove parameter | Report obsolete data; preserve original artifact |
| Change a Rust type or its domain contract | Domain code declares compatibility or supplies an explicit migration |
| Split/merge modules or collections | Structural migration of config, parameters and identities |

Start with registered ordinary Rust migration functions keyed by stable model/module definition and source/target schema versions. Migrations act on saved records and versioned DTOs, not historical execution. They are deterministic, fallible, independently testable, and must not invent domain data. Plan structural config migration before compiling the candidate, then coordinate instance-local and cross-module transforms in deterministic order. Reject missing or ambiguous paths, conflicting mappings and duplicate destinations. Keep original saves immutable; generate an upgrade report listing retained, transformed, defaulted, obsolete and unresolved records, ID mappings, structural and implementation changes. The migration DSL is deferred.

Graphwright selects migration steps using declared identities and versions. Domain migration code interprets old records and constructs valid values for the target schema. For example, if a new `RateSpread` schema stores basis points, the migration interprets the old fractional representation and applies the domain's conversion and rounding policy explicitly. Restore checks cross-parameter and structural rules after decoding or migrating the candidate.

Generate manifests and compare versions in CI. A manifest records schema IDs, keys, types, declared defaults, cross-parameter and structural validation rules, and operation/dependency information. Test multiple representative configurations and historical fixtures; one instantiated manifest is not proof of compatibility for every possible configuration. File-format, model/module schema, value schema, Rust source API, build identity and numerical compatibility are distinct axes.

### 13.3 Optional execution archiving

Archive a recorded `ExecutionSnapshot` separately from the model save. An archive can preserve provenance and outcomes alone or include selected immutable values for later retrieval or comparison. Identify archived values by their recorded execution, canonical value identity, value version and schema. An archive reader validates the recorded value and artifact identity before exposing its contents and reports explicit gaps when evidence or values are unavailable. Archive reads do not need application resources or node execution.

For any large value, an archive may capture bytes or record a verifiable immutable reference with format, schema, fingerprint and provenance. A mutable file path or URL alone cannot identify the original contents. The application controls storage and access to sensitive results and diagnostic records. Optional execution archiving is independent of ordinary model restore and supplies no trusted runtime cache entries.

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
| `param x: T;` / `= expr;` | Owned persistent parameter with an optional typed default | Initial |
| `const x: T = expr;` | Immutable constructed value | Initial |
| `node x: T = f(a, b);` | Typed ordinary operation, including acquiring or transforming data | Initial |
| `try node x: T = f(a);` | Fallible ordinary operation | Initial |
| `module x { ... }` | Inline namespace | Initial |
| `module x = M(...);` | Reusable instance | Initial |
| `module xs = for spec in specs { key => M(...) };` | Keyed collection | Initial |
| `x.y`, `xs[key].y` | Public member, construction-time keyed member | Initial collection support |
| `xs[*].y`, `keyed(xs[*].y)` | Ordered and keyed argument projections | Initial collection support |
| `config x: T` | Construction-time structural configuration argument | Initial |
| `x: T` in a module signature | Read-only incoming reference to a canonical value | Initial |
| `pub`, `@ "stable-key"` | API visibility and persistent key | Initial |
| `validate name = f(a, b);` | Relationship check over candidate parameters, constants or structural facts | Core milestone |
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
| 1 | Typed builder, separate owned parameter and read-only handles, immutable value store, reservation/wiring, static DAG executor and application context binding | Shared predecessors execute once, cycles are rejected, partial demand invokes ordinary mathematical and data-loading operations through the same executor |
| 2 | Scenario snapshots, typed staged writes and explicit invalidation, whole-candidate validation, provenance, conservative cache keys and basic retention | Invalid edits fail atomically, independent branches cannot collide, deterministic cached and clean runs agree, historical values survive cache eviction or report unavailability |
| 3 | Module compiler and small macro | Explicitly typed nodes, inline/reusable modules, forward references, mutual module wiring; normal domain source readable |
| 4 | Keyed collections and adapters | Nested collections, ordered/keyed fan-in, member-to-member dependencies, aggregate/redistribute all work |
| 5 | Reconfiguration and reconciliation | Add, remove, reorder and rewire instances atomically with parameter writes and invalidations, and preserve compatible state and cache reuse |
| 6 | Conditional demand, richer inspection and comparison | Inactive failures isolated, actual versus potential dependencies visible, comparison frontiers defined |
| 7 | Port representative R model; profiling and ergonomics | Real model authoring and headless workflows demonstrate value; measure topology, CPU, memory and cache reuse |
| 8 | Versioned model store, config and parameter codecs, explicit migration registry | State-only round-trip, validated decoding, demand-driven evaluation after restore, historical fixtures, upgrade reports and failure atomicity |
| 9 | Bounded parallelism, cancellation, retention budgets, optional execution archiving and analytical services | Concurrent branches and sweeps work within configured cache budgets, and archive recovery preserves recorded values or reports gaps |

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
- [ ] Declare parameters at the root and in inline, reusable and keyed instances. Verify one slot per owning declaration in each instance. Wire one shared parameter to two receivers and expose it through an alias. All references resolve to the owner's canonical identity and version, and only the owner provides a writable handle. Editing the shared parameter reaches both receivers while editing a local parameter affects only its own dependency closure. The same receiving template accepts an equivalent typed constant or computed node.

### 17.2 State, cache and execution

- [ ] Two independent branches at the same local revision count never reuse incompatible results.
- [ ] Changed value versions, swapped arguments, repeated arguments, changed keyed membership and operation/build/context changes invalidate the appropriate keys.
- [ ] Shared upstream operations execute once per request and can be reused across compatible scenarios.
- [ ] Editing one group's spread leaves its risk/projection and unrelated groups eligible for reuse.
- [ ] Shared parameter edits reach all actual downstream dependencies.
- [ ] Missing parameters block only dependent requested branches; missing is distinct from `Option::None`.
- [ ] A domain constructor rejects an out-of-range `DiscountRate` before an edit can stage it.
- [ ] Cross-parameter validation accepts coordinated edits whose final candidate is consistent and rejects an inconsistent pair of individually valid parameters without modifying the base.
- [ ] Failure does not suppress independent branches; blocked outcomes identify original causes; retry is explicit.
- [ ] Conditional selection ignores missing/failed inactive branches unless separately demanded; actual dependency provenance records the selection.
- [ ] Implement employee acquisition as an ordinary fallible node backed by a counting test reader. Compilation, parameter commits and unrelated demand make zero reads. Demanding liability runs the reader once, then computes cashflows and liability with ordinary provenance. Repeating the request with a warm cache or editing only the discount rate makes no additional reads. A changed company, date or recorded reader context selects a different key. Reader errors yield normal failed and blocked outcomes and leave independent branches usable.
- [ ] Warm an acquisition node and its descendants. Change the test backend without changing the model and verify a valid cache hit makes no I/O. Commit an invalidation and verify no immediate read. The first dependent demand invokes the target despite a warm prior result, reconsiders consumers by dependency version and reuses an unaffected branch. Verify the new generation can reuse its own result, the base can still reuse its original result, and a second or sibling invalidation selects a distinct generation. Verify ordinary mathematical nodes can be invalidated through the same API.
- [ ] Invalidate a computed node through an alias or persistent ID and confirm it targets the canonical entry. Reject invalidation of parameter and constant handles, unknown IDs and stale graph handles. A failed combined edit publishes neither writes nor invalidations. Invalidating an inactive branch does not evaluate it until it is demanded.
- [ ] With an operation that returns a different value on each call even at the same key, retain one execution, evict its cache entry, and evaluate a new execution. Assert the new execution can observe a different value and version. The pinned historical read returns the original value and provenance. An evidence-only read reports unavailable contents, and an archive read returns only the verified original value or explicit unavailability. Historical reads make zero operation calls.
- [ ] Historical executions remain stable across parameter edits, invalidation, reconfiguration, restore and later evaluations. A late result from an older scenario cannot satisfy a different invalidation generation or overwrite recorded outcomes.
- [ ] Concurrent identical demands are deduplicated when in-flight sharing is enabled; canceling one consumer does not cancel other demand.

### 17.3 Structural reconciliation and evolution

- [ ] Adding D after editing A/B/C preserves surviving parameter values and versions. Only new parameters initialize.
- [ ] Adding D preserves unaffected local/shared computations but invalidates changed aggregate signatures.
- [ ] Add a keyed `EmployeeGroup` inside a company and populate its required parameters in the structural transaction. Check that the edit performs zero acquisition calls, evaluating an unrelated existing group leaves the new reader idle, and demanding the new group's liability calls its reader once with its own parameters. Evaluate the company rollup and check that eligible existing groups reuse their results and the new membership is included.
- [ ] In aggregate/redistribute models, surviving demand caches remain eligible, while allocation consumers are reconsidered.
- [ ] A combined transaction can add a required-parameter group and initialize it before final validation.
- [ ] Remove, reorder, label rename and stable-key source rename preserve correct identities; retired keys cannot silently represent unrelated entities.
- [ ] Label and description edits are visible in inspection and excluded from dependencies, validation, schema compatibility and cache signatures.
- [ ] Defaults changing do not reset retained values or missing states; constants changing invalidate dependent computations.
- [ ] Rewired edges with the same node ID do not reuse stale results.
- [ ] Invalid configuration, migration or validation returns no new scenario and changes no active state.
- [ ] Concurrent session publication rejects stale bases; historical scenarios retain their own graph/interfaces.
- [ ] Produce a model save after evaluating and invalidating nodes. Inspect its records for structural configuration, persistent identities and schema/version metadata, and exactly one record per owned parameter including missing state. Assert absence of computed payloads (including employee data), constants, references, caches, execution results, and invalidation state. Use a constant and computed result type without serialization support and confirm the model still saves and loads.
- [ ] Restore exact committed membership, IDs, values and missing states independently of currently active parameter values. With a counting reader, save and restore a model whose acquisition cache is already warm in the same engine. Verify saving, restoring, inspecting and demanding unrelated outputs perform no reads. The first restored liability demand performs the required acquisition, including when a demanded operation has zero dependencies. A repeated warm demand reuses the result.
- [ ] An otherwise well-formed scenario containing an invalid serialized `DiscountRate` fails through its domain codec without publishing a candidate.
- [ ] Strict restore rejects a changed value schema without declared compatibility even when the wire type is unchanged. An explicit domain migration can construct a valid target value and record the transformation.
- [ ] Historical migrations preserve unaffected state, report defaults/obsolete values and reject ambiguous paths without changing originals.

### 17.4 General correctness properties

Generate random finite typed graphs or a small typed test IR, random scenario branches, parameter edits, explicit invalidations and structural mutations. For deterministic operation fixtures, compare incremental results after each valid transition with a clean execution under the same captured configuration and context. Compare successful values and meaningful failed and blocked states. For operations that observe changing state, verify reuse and invocation counts against the resolved keys and verify immutable history across eviction and later executions. Check retained identity/state invariants and cache-key separation. Generate invalid edits and verify atomic failure. Test deterministic collection ordering and seeded stochastic submodels across execution orders and group insertion. Use concurrency tests for session CAS and in-flight scheduling, and benchmark realistic graph sizes and large numerical values.

A conformance property is stronger than a handful of examples: **for cacheable deterministic operations, incremental evaluation is observationally equivalent to clean evaluation of the same scenario under the same context.** Define the observation to include mathematical values, domain diagnostics and failure semantics, excluding operational timing/cache metadata.

## 18. Open implementation questions

The contracts above are deliberate design choices, but several Rust and workload-dependent details require prototyping:

- Phased generated interface/port implementation, deferred wiring state ownership, source spans and IDE support.
- Adapter traits for borrowed scalar/keyed/collection arguments without arity explosion or excessive allocation.
- Root configuration duplication and persistence bounds versus owned non-cloneable construction arguments.
- Stable lineage/key allocation, retired-key tracking and exact schema compatibility registry APIs.
- Structured argument-key representation, resource binding ergonomics, cache memory accounting and optional exact equivalence.
- Ergonomics of cross-parameter validators, diagnostic adapters, typed bundles, named module arguments and field projection convenience.
- Fallible errors and panic policy; cancellation and parallel scheduler semantics under real numerical workloads.
- Retention format, provenance closure, historical artifact availability and model migration ordering.
- Realistic graph sizes, compilation/reconciliation cost, cache effectiveness and model source readability.

Do not expand the DSL until a representative model demonstrates that ordinary Rust functions, typed builder operations and the existing explicit dependency forms are insufficient.

## 19. Conclusion

Graphwright makes the computational structure of a model explicit in Rust. Modules organize owned parameters and operations into a finite validated DAG. A model save captures the structure and the state the user specified. The executor demands computations, reuses valid results and honors explicit invalidation. Executions retain their own evidence. Structural changes compile a new graph and reconcile compatible state. Stable identities support comparison, persistence and evolution.

The initial objective is a robust headless core that makes realistic analytical models easy to read, execute, test, change and audit. UI is a future client of that core, not a source of its semantics.

> Someone unfamiliar with Graphwright should be able to understand the information flow from a model declaration. Someone inspecting an execution should be able to identify which declared values and implementation produced each retained result.

That is the acceptance criterion for additions to the public API.
