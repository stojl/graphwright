use graphwright::{
    Engine, ExecutionContext, Graph, LiveHistory, ParamState, Result,
    audit::Status,
    engine::{ExecutionSettings, Outcome, RunRequest},
    graph::NodeOptions,
    module,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn macro_node_binds_a_typed_resource_and_refreshes_on_invalidation() -> Result<()> {
    struct Reader(Arc<AtomicUsize>);

    impl Reader {
        fn read(&self, input: &usize) -> std::result::Result<usize, &'static str> {
            (*input != 0)
                .then(|| input + self.0.load(Ordering::Relaxed))
                .ok_or("missing dataset")
        }
    }

    module! {
        #[graph(definition = "resource-model@1")]
        ResourceModel() {
            pub param input: usize = 1;
            #[graph(resource = Reader)]
            pub try node data: usize = Reader::read(input);
        }
    }

    let Err(error) = Engine::new().create::<ResourceModel>(()) else {
        panic!("a resource-backed node compiled without its resource");
    };
    assert!(
        matches!(
            error,
            graphwright::Error::Build(ref message) if message.contains("no resource binding")
        ),
        "{error}"
    );
    let rows = Arc::new(AtomicUsize::new(2));
    let engine = Engine::with_context(
        ExecutionContext::new().with_resource(Reader(rows.clone()), "reader@1")?,
    );
    let initial = engine.create::<ResourceModel>(())?;
    assert_eq!(engine.save(&initial)?.model_definition, "resource-model@1");
    let data = initial.model().data;
    assert_eq!(engine.evaluate(&initial, data)?.get(data)?, &3);

    rows.store(5, Ordering::Relaxed);
    let compiled_again = engine.reconfigure(&initial, |_| Ok(()), |_| Ok(()))?;
    let data = compiled_again.model().data;
    assert_eq!(
        engine
            .evaluate(&compiled_again, data)?
            .record(data)?
            .outcome,
        Outcome::Reused
    );
    let refreshed = engine.edit(&compiled_again, |tx| tx.invalidate(data))?;
    assert_eq!(engine.evaluate(&refreshed, data)?.get(data)?, &6);
    let failed = engine.edit(&refreshed, |tx| tx.set(tx.model().input, 0))?;
    assert_eq!(
        engine.evaluate(&failed, data)?.error::<&str, _>(data)?,
        &"missing dataset"
    );
    Ok(())
}

fn subtract(a: &f64, b: &f64) -> f64 {
    a - b
}

fn multiply(a: &f64, b: &f64) -> f64 {
    a * b
}

fn identity(value: &f64) -> f64 {
    *value
}

fn sum(values: &[&f64]) -> f64 {
    values.iter().map(|value| **value).sum()
}

fn label(value: &f64) -> String {
    format!("{value:.0}")
}

fn income(population: &u32) -> f64 {
    f64::from(*population) * 100.0
}

module! {
    Economy(taxes: f64) {
        pub node net_income: f64 = subtract(gross_income, taxes);
        pub node gross_income: f64 = income(population);
        pub param population: u32;
    }
}

mod fiscal {
    use super::{module, multiply};

    module! {
        pub Taxation(gross_income: f64) {
            pub node taxes: f64 = multiply(gross_income, rate);
            pub param rate: f64 = 0.25;
        }
    }
}

fn report(gross: &f64, net: &f64, taxes: &f64) -> String {
    format!("{gross} gross, {net} net, {taxes} tax")
}

module! {
    EconomicModel() {
        pub module economy = Economy(taxation.taxes);
        pub module taxation = fiscal::Taxation(economy.gross_income);

        pub module outputs {
            pub node report: String = report(economy.gross_income, economy.net_income, taxation.taxes);
        }
    }
}

#[test]
fn mutual_module_references_follow_node_topology_and_preserve_unaffected_cache() -> Result<()> {
    let (graph, model) = Graph::build(EconomicModel::build)?;
    let positions: Vec<_> = graph
        .order()
        .iter()
        .map(|id| graph.description().nodes[id].path.as_str())
        .collect();
    let position = |path| positions.iter().position(|name| *name == path).unwrap();
    assert!(position("economy.gross_income") < position("taxation.taxes"));
    assert!(position("taxation.taxes") < position("economy.net_income"));
    assert!(position("economy.net_income") < position("outputs.report"));
    assert_eq!(graph.description().ports.len(), 2);
    assert_eq!(graph.order().len(), 6);

    let engine = LiveHistory::new(graph.clone())?;
    let incomplete = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    let missing = graph.node_id(model.economy.population)?;
    let report = graph.node_id(model.outputs.report)?;
    assert_eq!(
        incomplete.snapshot.records[missing].outcome,
        Outcome::MissingParam
    );
    assert_eq!(
        incomplete.snapshot.records[report].blocked_by,
        std::slice::from_ref(missing)
    );
    engine.transaction(|tx| tx.set(model.economy.population, 10))?;
    let baseline = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(
        baseline.execution.get(model.outputs.report)?,
        "1000 gross, 750 net, 250 tax"
    );

    let (_, subscription) = engine.subscribe();
    engine.transaction(|tx| tx.set(model.taxation.rate, 0.4))?;
    let event = subscription.try_recv().unwrap();
    assert_eq!(
        *event.invalidated,
        [
            graph.node_id(model.taxation.rate)?.clone(),
            graph.node_id(model.taxation.taxes)?.clone(),
            graph.node_id(model.economy.net_income)?.clone(),
            graph.node_id(model.outputs.report)?.clone(),
        ]
        .into()
    );
    let candidate = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    let gross = graph.node_id(model.economy.gross_income)?;
    assert_eq!(candidate.snapshot.records[gross].outcome, Outcome::Reused);
    assert_eq!(
        candidate.execution.get(model.outputs.report)?,
        "1000 gross, 600 net, 400 tax"
    );
    let scoped = baseline
        .execution
        .compare_module(&candidate.execution, model.economy.module_id())?;
    let net = graph.node_id(model.economy.net_income)?;
    assert_eq!(scoped.nodes[gross].status, Status::Equal);
    assert_eq!(scoped.first_divergences(), &[net.clone()].into());
    assert!(scoped.candidate_external_links[net].contains(graph.node_id(model.taxation.rate)?));
    assert!(scoped.candidate_external_links[net].contains(graph.node_id(model.taxation.taxes)?));
    assert!(
        candidate
            .execution
            .compare(&run_all(&graph, &engine.view().scenario)?)?
            .matches()
    );
    Ok(())
}

static CALLS: AtomicUsize = AtomicUsize::new(0);

fn expensive(base: &f64) -> f64 {
    CALLS.fetch_add(1, Ordering::Relaxed);
    *base
}

fn proportion(capacity: &f64, total: &f64) -> f64 {
    if *total == 0.0 {
        0.0
    } else {
        (capacity / total).clamp(0.0, 1.0)
    }
}

fn summarize(capacity: &f64, demands: &[&f64], labels: &[(&str, &String)]) -> String {
    let summary = labels
        .iter()
        .zip(demands)
        .map(|((key, label), demand)| format!("{key}={label}/{demand}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{capacity}: {summary}")
}

struct GroupSpec {
    id: String,
    population: f64,
}

fn spec(id: &str, population: f64) -> GroupSpec {
    GroupSpec {
        id: id.into(),
        population,
    }
}

module! {
    DemandGroup(fraction: f64, shared: f64, config population: f64) {
        pub param people: f64 = population;
        pub node allocation: f64 = multiply(demand, fraction);
        pub node label: String = label(demand);
        node raw: f64 = identity(people);
        pub node demand: f64 = multiply(raw, shared);
    }
}

module! {
    Allocation(config specs: Vec<GroupSpec>) {
        pub module outputs {
            pub module nested {
                pub node total_allocated: f64 = sum(groups[*].allocation);
            }
            pub node table: String = summarize(capacity, groups[*].demand, keyed(groups[*].label));
        }
        pub module groups = for item in specs {
            item.id => DemandGroup(fraction, shared, item.population)
        };

        node fraction: f64 = proportion(capacity, total_demand);
        pub node total_demand: f64 = sum(groups[*].demand);
        node shared: f64 = expensive(multiplier);
        pub param multiplier: f64 = 2.0;
        pub param capacity: f64 = 60.0;
    }
}

#[test]
fn ordered_wildcards_share_work_and_redistribute_across_the_same_instances() -> Result<()> {
    let (graph, model) =
        Graph::build(|g| Allocation::build(g, vec![spec("b", 20.0), spec("a.b", 30.0)]))?;
    assert_eq!(CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(
        model.groups.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["b", "a.b"]
    );
    assert!(model.groups.get("missing").is_err());
    let a = model.groups.get("a.b")?;
    let b = model.groups.get("b")?;
    let a_demand = graph.node_id(a.demand)?;
    let b_allocation = graph.node_id(b.allocation)?;
    assert_eq!(
        graph.description().find(r#"groups["a.b"].demand"#),
        Some(a_demand)
    );
    assert_eq!(
        graph.dependencies(model.total_demand)?,
        &[graph.node_id(b.demand)?.clone(), a_demand.clone(),]
    );
    let members = graph.description().modules[model.groups.module_id()]
        .members
        .as_ref()
        .unwrap();
    assert_eq!(members, &[b.module_id().clone(), a.module_id().clone()]);

    let engine = LiveHistory::new(graph.clone())?;
    let baseline = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(
        *baseline
            .execution
            .get(model.outputs.nested.total_allocated)?,
        60.0
    );
    assert_eq!(*baseline.execution.get(b.allocation)?, 24.0);
    assert_eq!(
        baseline.execution.get(model.outputs.table)?,
        "60: b=40/40, a.b=60/60"
    );

    engine.transaction(|tx| tx.set(b.people, 30.0))?;
    let candidate = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(
        *candidate
            .execution
            .get(model.outputs.nested.total_allocated)?,
        60.0
    );
    assert_eq!(*candidate.execution.get(a.allocation)?, 30.0);
    assert_eq!(
        candidate.snapshot.records[a_demand].outcome,
        Outcome::Reused
    );
    assert_eq!(
        candidate.snapshot.records[b_allocation].outcome,
        Outcome::Evaluated
    );
    let a_allocation = graph.node_id(a.allocation)?;
    assert_eq!(
        candidate.snapshot.records[a_allocation].outcome,
        Outcome::Evaluated
    );
    let a_raw = graph.description().find(r#"groups["a.b"].raw"#).unwrap();
    assert!(!graph.description().nodes[a_raw].public);
    assert_eq!(candidate.snapshot.records[a_raw].outcome, Outcome::Reused);

    engine.transaction(|tx| tx.set(model.multiplier, 3.0))?;
    let shared_edit = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    assert_eq!(*shared_edit.execution.get(model.total_demand)?, 180.0);
    assert_eq!(
        shared_edit.snapshot.records[a_demand].outcome,
        Outcome::Evaluated
    );

    let (empty, no_groups) = Graph::build(|g| Allocation::build(g, Vec::new()))?;
    assert!(no_groups.groups.is_empty());
    let empty_run = Engine::new().evaluate_params(
        &empty,
        &ParamState::with_defaults(&empty)?,
        RunRequest::node(&empty, no_groups.outputs.nested.total_allocated)?,
        ExecutionSettings::default(),
    )?;
    assert_eq!(
        *empty_run.get(no_groups.outputs.nested.total_allocated)?,
        0.0
    );
    assert!(empty_run.get(no_groups.outputs.table).is_err());
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    assert!(
        Graph::build(|g| Allocation::build(
            g,
            vec![spec("duplicate", 1.0), spec("duplicate", 2.0)]
        ))
        .is_err()
    );
    Ok(())
}

module! {
    First @ "ordered"() {
        pub node output: f64 = multiply(intermediate, factor);
        node intermediate: f64 = identity(value);
        pub param value: f64 = 3.0;
        param factor: f64 = 2.0;
    }
}

module! {
    Reordered @ "ordered"() {
        param factor: f64 = 2.0;
        pub param value: f64 = 3.0;
        node intermediate: f64 = identity(value);
        pub node output: f64 = multiply(intermediate, factor);
    }
}

#[test]
fn declarations_can_reorder_without_changing_node_order_or_identity() -> Result<()> {
    let (first, original) = Graph::build(First::build)?;
    let (second, next) = Graph::build(Reordered::build)?;
    assert_eq!(first.order(), second.order());
    assert_eq!(first.description().nodes, second.description().nodes);
    assert_eq!(
        first.dependencies(original.output)?,
        second.dependencies(next.output)?
    );
    let mut scenario = ParamState::with_defaults(&first)?;
    assert!(scenario.set(next.value, 2.0).is_err());
    assert!(RunRequest::node(&first, next.output).is_err());
    assert!(
        run_all(&second, &ParamState::with_defaults(&second)?)?
            .get(original.output)
            .is_err()
    );
    let (identical, other_interface) = Graph::build(First::build)?;
    assert_eq!(identical.revision(), first.revision());
    assert!(scenario.set(other_interface.value, 4.0).is_err());
    scenario.set(original.value, 4.0)?;
    let saved: ParamState = serde_json::from_slice(&serde_json::to_vec(&scenario)?)?;
    assert_eq!(
        *run_all(&identical, &saved)?.get(other_interface.output)?,
        8.0
    );
    let mut restored = saved.restore(&identical)?;
    restored.set(other_interface.value, 5.0)?;
    assert_eq!(
        *run_all(&identical, &restored)?.get(other_interface.output)?,
        10.0
    );
    Ok(())
}

module! {
    Cycle() {
        pub module calculations {
            pub node a: f64 = identity(b);
            pub node b: f64 = identity(a);
            pub node downstream: f64 = identity(b);
        }
    }
}

module! {
    SelfLoop() {
        node a: f64 = identity(a);
    }
}

#[test]
fn rejects_node_cycles_unbound_ports_alias_cycles_and_undefined_nodes() {
    let error = Graph::build(Cycle::build).err().unwrap().to_string();
    assert!(error.contains("calculations.a -> calculations.b -> calculations.a"));
    assert!(!error.contains("downstream"));
    assert!(
        Graph::build(SelfLoop::build)
            .err()
            .unwrap()
            .to_string()
            .contains("a -> a")
    );

    for link_cycle in [true, false] {
        let build = Graph::build(|g| {
            let root = g.root("root", "root", "root@1")?;
            let a = g.incoming::<f64>(&root, "a")?;
            let b = g.incoming::<f64>(&root, "b")?;
            g.bind(a, b)?;
            if link_cycle {
                g.bind(b, a)?;
            }
            Ok(())
        });
        let error = build.err().unwrap().to_string();
        assert!(error.contains(if link_cycle {
            "a -> b -> a"
        } else {
            "unbound incoming dependency b"
        }));
    }

    let error = Graph::build(|g| {
        let root = g.root("root", "root", "root@1")?;
        g.reserve::<f64>(&root, "a", "a", NodeOptions::new("operation@1"))
    })
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("undefined node a"));
}

fn domain_error() -> std::result::Result<u32, String> {
    Err("domain value".into())
}

module! {
    ResultAsValue() {
        pub node result: std::result::Result<u32, String> = domain_error();
    }
}

#[test]
fn result_is_a_value_without_try() -> Result<()> {
    let (graph, model) = Graph::build(ResultAsValue::build)?;
    let execution = run_all(&graph, &ParamState::with_defaults(&graph)?)?;
    assert_eq!(execution.get(model.result)?, &Err("domain value".into()));
    assert!(!execution.snapshot().has_failures());
    Ok(())
}

fn run_all(graph: &Graph, params: &ParamState) -> Result<graphwright::Execution> {
    Engine::new().evaluate_params(graph, params, RunRequest::All, ExecutionSettings::default())
}
