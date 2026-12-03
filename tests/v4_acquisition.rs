use graphwright::{
    Engine, Error, ExecutionContext, GraphBuilder, ModuleDefinition, Node, NodeId, Param, Result,
    Targets, Value,
    engine::{ExecutionSettings, Outcome, ResultState, Retention, Snapshot},
    graph::{Module, NodeOptions, ParamOptions},
    module,
    persistence::{ScenarioArtifact, read_json, write_json},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Backend {
    rows: BTreeMap<(u32, u32), i64>,
    reads: Vec<(u32, u32)>,
    index_reads: usize,
}

#[derive(Clone, Default)]
struct Reader(Arc<Mutex<Backend>>);

struct Employees(i64);
impl Value for Employees {}

struct Fallback(i64);
impl Value for Fallback {}

impl Reader {
    fn insert(&self, company: u32, date: u32, value: i64) {
        self.0.lock().unwrap().rows.insert((company, date), value);
    }

    fn reads(&self) -> Vec<(u32, u32)> {
        self.0.lock().unwrap().reads.clone()
    }

    fn index_reads(&self) -> usize {
        self.0.lock().unwrap().index_reads
    }

    fn employees(&self, company: &u32, date: &u32) -> std::result::Result<Employees, &'static str> {
        let mut backend = self.0.lock().unwrap();
        backend.reads.push((*company, *date));
        backend
            .rows
            .get(&(*company, *date))
            .copied()
            .map(Employees)
            .ok_or("missing dataset")
    }

    fn index(&self) -> i64 {
        let mut backend = self.0.lock().unwrap();
        backend.index_reads += 1;
        backend.rows.len() as i64
    }

    fn engine(&self) -> Result<Engine> {
        Ok(Engine::with_context(
            ExecutionContext::new().with_resource(self.clone(), "reader@1")?,
        ))
    }
}

struct EmployeeGroup {
    company: Param<u32>,
    date: Param<u32>,
    discount: Node<i64>,
    employees: Node<Employees>,
    cashflows: Node<i64>,
    liability: Node<i64>,
    index: Node<i64>,
}

fn forecast(employees: &Employees) -> i64 {
    employees.0 * 2
}

fn discounted(cashflows: &i64, discount: &i64) -> i64 {
    cashflows - discount
}

impl ModuleDefinition for EmployeeGroup {
    type Construction = ((),);
    type Bindings = (Node<i64>,);
    const DEFINITION: &'static str = "employees";

    fn declare(
        builder: &mut GraphBuilder,
        scope: Module,
        ((),): Self::Construction,
    ) -> Result<Self> {
        Ok(Self {
            company: builder.param(&scope, "company", "company", None, ParamOptions::default())?,
            date: builder.param(&scope, "date", "date", None, ParamOptions::default())?,
            discount: builder.incoming(&scope, "discount")?,
            employees: builder.reserve(
                &scope,
                "employees",
                "employees",
                NodeOptions::new("reader.employees@1"),
            )?,
            cashflows: builder.reserve(
                &scope,
                "cashflows",
                "cashflows",
                NodeOptions::new("forecast@1"),
            )?,
            liability: builder.reserve(
                &scope,
                "liability",
                "liability",
                NodeOptions::new("discount@1"),
            )?,
            index: builder.reserve(&scope, "index", "index", NodeOptions::new("reader.index@1"))?,
        })
    }

    fn bind(builder: &mut GraphBuilder, group: &Self, (discount,): Self::Bindings) -> Result<()> {
        builder.bind(group.discount, discount)?;
        let reader = builder.context().resource::<Reader>()?;
        let index_reader = reader.clone();

        // The only captures come from the recorded construction context.
        builder.operation_binding(group.employees, "Reader::employees")?;
        builder.try_define(
            group.employees,
            (group.company, group.date),
            move |company: &u32, date: &u32| reader.employees(company, date),
        )?;
        builder.operation_binding(group.index, "Reader::index")?;
        builder.define(group.index, (), move || index_reader.index())?;
        builder.define(group.cashflows, (group.employees,), forecast)?;
        builder.define(
            group.liability,
            (group.cashflows, group.discount),
            discounted,
        )?;
        Ok(())
    }
}

fn sum(values: &[&i64]) -> i64 {
    values.iter().copied().sum()
}

fn fallback_amount(value: &Fallback) -> i64 {
    value.0
}

fn nonnegative(value: &i64) -> std::result::Result<(), &'static str> {
    if *value >= 0 {
        Ok(())
    } else {
        Err("discount is negative")
    }
}

module! {
    Pension(config groups: Vec<String>) {
        pub module assumptions {
            pub param discount: i64 = 10;
            pub param memo: String;
            validate discount_ok = nonnegative(discount);
        }
        pub param enabled: bool = false;
        pub const fallback_data: Fallback = Fallback(918273);
        pub node fallback: i64 = fallback_amount(fallback_data);
        pub module groups = for key in groups {
            key => EmployeeGroup(assumptions.discount)
        };
        pub alias discount_view: i64 = assumptions.discount;
        pub alias first_liability: i64 = groups["a"].liability;
        pub node total: i64 = sum(groups[*].liability);
        pub node selected: i64 = match enabled {
            true => total,
            false => fallback,
        };
    }
}

fn scenario(engine: &Engine) -> Result<graphwright::Scenario<Pension>> {
    let model = engine.create::<Pension>(vec!["a".into(), "b".into()])?;
    engine.edit(&model, |tx| {
        let a = tx.model().groups.get("a")?;
        let b = tx.model().groups.get("b")?;
        let (company_a, date_a, company_b, date_b) = (a.company, a.date, b.company, b.date);
        tx.set(company_a, 1)?;
        tx.set(date_a, 2026)?;
        tx.set(company_b, 2)?;
        tx.set(date_b, 2026)
    })
}

#[test]
fn acquisition_follows_demand_and_survives_compatible_structural_edits() -> Result<()> {
    let reader = Reader::default();
    reader.insert(1, 2026, 50);
    reader.insert(2, 2026, 100);
    reader.insert(3, 2026, 200);
    reader.insert(1, 2027, 75);
    assert!(Engine::new().create::<Pension>(vec!["a".into()]).is_err());
    let engine = reader.engine()?;
    let base = scenario(&engine)?;
    let model = base.model();
    let a = model.groups.get("a")?;
    let b = model.groups.get("b")?;
    let graph = base.graph();
    let shared = graph.node_id(model.assumptions.discount)?;
    for handle in [model.discount_view, a.discount, b.discount] {
        assert_eq!(graph.node_id(handle)?, shared);
    }
    assert_ne!(graph.node_id(a.company)?, graph.node_id(b.company)?);
    let inactive = engine.edit(&base, |tx| tx.invalidate(tx.model().total))?;
    assert_eq!(
        *engine
            .evaluate(&inactive, model.selected)?
            .get(model.selected)?,
        918273
    );
    assert!(reader.reads().is_empty());

    let enabled = engine.edit(&inactive, |tx| tx.set(model.enabled, true))?;
    let result = engine.evaluate(&enabled, model.selected)?;
    assert_eq!(*result.get(model.selected)?, 280);
    assert_eq!(reader.reads(), [(1, 2026), (2, 2026)]);
    let a_liability = result.record(a.liability)?.provenance.as_ref().unwrap();
    let b_liability = result.record(b.liability)?.provenance.as_ref().unwrap();
    assert_eq!(a_liability.dependencies[1], b_liability.dependencies[1]);
    assert_eq!(&a_liability.dependencies[1].node, shared);
    assert_eq!(result.record(a.employees)?.outcome, Outcome::Evaluated);
    assert_eq!(
        result.record(a.employees)?.actual_dependencies,
        [
            graph.node_id(a.company)?.clone(),
            graph.node_id(a.date)?.clone(),
        ]
    );

    let edited = engine.edit(&enabled, |tx| tx.set(model.assumptions.discount, 20))?;
    let result = engine.evaluate(&edited, model.selected)?;
    assert_eq!(*result.get(model.selected)?, 260);
    assert_eq!(result.record(a.employees)?.outcome, Outcome::Reused);
    assert_eq!(result.record(a.cashflows)?.outcome, Outcome::Reused);
    assert_eq!(result.record(b.liability)?.outcome, Outcome::Evaluated);
    assert_eq!(reader.reads().len(), 2);

    let added = engine.reconfigure(
        &edited,
        |keys| {
            keys.push("c".into());
            Ok(())
        },
        |tx| {
            let c = tx.model().groups.get("c")?;
            let (company, date) = (c.company, c.date);
            tx.set(company, 3)?;
            tx.set(date, 2026)
        },
    )?;
    assert_eq!(reader.reads().len(), 2);
    let a_new = added.model().groups.get("a")?;
    let c = added.model().groups.get("c")?;
    assert_eq!(
        added.param_version(a_new.company)?,
        edited.param_version(a.company)?
    );
    assert_eq!(
        engine
            .evaluate(&added, a_new.liability)?
            .record(a_new.liability)?
            .outcome,
        Outcome::Reused
    );
    assert_eq!(reader.reads().len(), 2);
    assert_eq!(
        *engine.evaluate(&added, c.liability)?.get(c.liability)?,
        380
    );
    let rollup = engine.evaluate(&added, added.model().total)?;
    assert_eq!(*rollup.get(added.model().total)?, 640);
    assert_eq!(rollup.record(c.employees)?.outcome, Outcome::Reused);
    assert_eq!(reader.reads(), [(1, 2026), (2, 2026), (3, 2026)]);

    let changed = engine.edit(&added, |tx| tx.set(a_new.date, 2027))?;
    assert_eq!(
        *engine
            .evaluate(&changed, changed.model().total)?
            .get(changed.model().total)?,
        690
    );
    let company_changed = engine.edit(&changed, |tx| {
        tx.set(a_new.company, 3)?;
        tx.set(a_new.date, 2026)
    })?;
    assert_eq!(
        *engine
            .evaluate(&company_changed, a_new.liability)?
            .get(a_new.liability)?,
        380
    );
    assert_eq!(
        reader.reads(),
        [(1, 2026), (2, 2026), (3, 2026), (1, 2027), (3, 2026)]
    );
    Ok(())
}

#[test]
fn resource_bindings_are_part_of_the_key_and_stay_with_the_compiled_graph() -> Result<()> {
    let first = Reader::default();
    let second = Reader::default();
    first.insert(1, 2026, 20);
    second.insert(1, 2026, 50);
    let engine = first.engine()?;
    let other_engine = second.engine()?;
    let base = scenario(&engine)?;
    let a = base.model().groups.get("a")?;
    let original = engine.evaluate(&base, a.liability)?;
    assert_eq!(*original.get(a.liability)?, 30);
    let same_graph = other_engine.evaluate(&base, a.liability)?;
    assert_eq!(*same_graph.get(a.liability)?, 30);
    assert!(second.reads().is_empty());

    let rebound = other_engine.reconfigure(&base, |_| Ok(()), |_| Ok(()))?;
    let a_rebound = rebound.model().groups.get("a")?;
    let updated = engine.evaluate(&rebound, a_rebound.liability)?;
    assert_eq!(*updated.get(a_rebound.liability)?, 90);
    assert_eq!(
        updated.record(a_rebound.employees)?.outcome,
        Outcome::Evaluated
    );
    assert_eq!(second.reads(), [(1, 2026)]);
    assert!(original.compare(&updated)?.resource_context_changed);
    assert_eq!(*original.get(a.liability)?, 30);
    Ok(())
}

#[test]
fn model_saves_hold_parameter_state_and_restore_into_a_cold_cache_namespace() -> Result<()> {
    let reader = Reader::default();
    reader.insert(1, 2026, 555888);
    reader.insert(2, 2026, 700);
    let engine = reader.engine()?;
    let initial = scenario(&engine)?;
    let base = engine.edit(&initial, |tx| {
        let node = tx.model().groups.get("a")?.employees;
        tx.invalidate(node)
    })?;
    let model = base.model();
    let a = model.groups.get("a")?;
    let b = model.groups.get("b")?;
    engine.evaluate_targets(
        &base,
        Targets::new().with(a.liability).with(a.index).with(b.index),
    )?;
    assert_eq!(reader.reads(), [(1, 2026)]);
    assert_eq!(reader.index_reads(), 2);

    let saved = engine.save(&base)?;
    assert_eq!(saved.lineage, base.lineage());
    assert_eq!(saved.params.len(), 7);
    let discount = base.graph().node_id(model.assumptions.discount)?;
    assert_eq!(
        saved
            .params
            .iter()
            .filter(|record| &record.id == discount)
            .count(),
        1
    );
    let memo = base.graph().node_id(model.assumptions.memo)?;
    assert_eq!(
        saved
            .params
            .iter()
            .find(|record| &record.id == memo)
            .unwrap()
            .state,
        graphwright::persistence::ParamRecordState::Missing,
    );
    let mut bytes = Vec::new();
    write_json(&saved, &mut bytes)?;
    let wire = String::from_utf8_lossy(&bytes);
    for forbidden in [
        "918273",
        "555888",
        "1111766",
        "discount_view",
        "first_liability",
        "dependencies",
        "external_artifacts",
        "source_history",
        "value_revision",
        "cached",
        "invalidation",
        "resource_context",
        "reader@1",
        "saved_scenario",
        "topology",
    ] {
        assert!(!wire.contains(forbidden), "{forbidden}: {wire}");
    }
    assert_eq!(reader.reads().len(), 1);
    let loaded: ScenarioArtifact = read_json(bytes.as_slice())?;
    reader.insert(1, 2026, 300);
    let restored = engine.restore::<Pension>(&loaded)?;
    assert_eq!(restored.lineage(), base.lineage());
    assert_eq!(
        restored
            .graph()
            .node_id(restored.model().assumptions.discount)?,
        discount
    );
    assert_eq!(*restored.get(restored.model().assumptions.discount)?, 10);
    assert!(matches!(
        restored.get(restored.model().assumptions.memo),
        Err(Error::MissingParam { .. })
    ));
    assert_eq!(
        restored
            .model()
            .groups
            .iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    restored
        .graph()
        .description()
        .inspect("groups[a].employees");
    assert_eq!(
        *engine
            .evaluate(&restored, restored.model().selected)?
            .get(restored.model().selected)?,
        918273
    );
    assert_eq!(reader.reads().len(), 1);
    assert_eq!(reader.index_reads(), 2);

    let a_restored = restored.model().groups.get("a")?;
    let run = engine.evaluate_targets(
        &restored,
        Targets::new()
            .with(a_restored.liability)
            .with(a_restored.index),
    )?;
    assert_eq!(*run.get(a_restored.liability)?, 590);
    assert_eq!(run.record(a_restored.index)?.outcome, Outcome::Evaluated);
    let warm = engine.evaluate_targets(
        &restored,
        Targets::new()
            .with(a_restored.liability)
            .with(a_restored.index),
    )?;
    assert_eq!(warm.record(a_restored.liability)?.outcome, Outcome::Reused);
    assert_eq!(warm.record(a_restored.index)?.outcome, Outcome::Reused);
    assert_eq!(reader.reads(), [(1, 2026), (1, 2026)]);
    assert_eq!(reader.index_reads(), 3);
    Ok(())
}

#[test]
fn explicit_invalidation_preserves_base_siblings_and_unrelated_branches() -> Result<()> {
    let reader = Reader::default();
    reader.insert(1, 2026, 50);
    reader.insert(2, 2026, 100);
    let engine = reader.engine()?;
    let base = scenario(&engine)?;
    let model = base.model();
    let a = model.groups.get("a")?;
    let b = model.groups.get("b")?;
    let targets = Targets::new().with(model.total).with(model.fallback);
    let original = engine.evaluate_targets(&base, targets.clone())?;
    let source_id = base.graph().node_id(a.employees)?;
    let fallback_id = base.graph().node_id(model.fallback)?;
    let generation = |run: &graphwright::Execution| {
        run.record(a.employees)
            .unwrap()
            .invalidation_generation
            .unwrap()
    };
    reader.insert(1, 2026, 80);
    let warm = engine.evaluate_targets(&base, targets.clone())?;
    assert_eq!(*warm.get(model.total)?, 280);
    assert_eq!(warm.record(a.employees)?.outcome, Outcome::Reused);
    assert_eq!(reader.reads().len(), 2);

    let invalid = engine.edit(&base, |tx| {
        tx.invalidate_id(source_id)?;
        tx.set(model.assumptions.discount, -1)
    });
    assert!(matches!(invalid, Err(Error::Validation(_))));
    assert_eq!(*base.get(model.assumptions.discount)?, 10);
    assert!(matches!(
        engine.edit(&base, |tx| tx.invalidate(model.discount_view)),
        Err(Error::NotComputed { .. })
    ));
    assert!(matches!(
        engine.edit(&base, |tx| tx.invalidate(model.fallback_data)),
        Err(Error::NotComputed { .. })
    ));
    let unknown: NodeId = serde_json::from_str("\"missing\"")?;
    assert!(matches!(
        engine.edit(&base, |tx| tx.invalidate_id(&unknown)),
        Err(Error::Query(_))
    ));

    let refreshed = engine.edit(&base, |tx| {
        tx.invalidate(a.employees)?;
        tx.invalidate_id(source_id)
    })?;
    let sibling = engine.edit(&base, |tx| tx.invalidate_id(source_id))?;
    assert_eq!(reader.reads().len(), 2);
    let fresh = engine.evaluate_targets(&refreshed, targets.clone())?;
    assert_eq!(*fresh.get(model.total)?, 340);
    assert_ne!(generation(&fresh), generation(&original));
    assert!(original.compare(&fresh)?.nodes[source_id].invalidation_changed);
    for node in [a.cashflows, a.liability, model.total] {
        assert_eq!(fresh.record(node)?.outcome, Outcome::Evaluated);
    }
    assert_eq!(fresh.record(b.employees)?.outcome, Outcome::Reused);
    assert_eq!(fresh.record(b.liability)?.outcome, Outcome::Reused);
    assert_eq!(fresh.record(model.fallback)?.outcome, Outcome::Reused);
    let warm_again = engine.evaluate_targets(&refreshed, targets.clone())?;
    assert_eq!(warm_again.record(a.employees)?.outcome, Outcome::Reused);
    assert_eq!(generation(&warm_again), generation(&fresh));
    assert_eq!(reader.reads().len(), 3);

    reader.insert(1, 2026, 90);
    let other = engine.evaluate_targets(&sibling, targets.clone())?;
    assert_eq!(*other.get(model.total)?, 360);
    assert_ne!(generation(&other), generation(&fresh));
    let repeated = engine.edit(&refreshed, |tx| tx.invalidate(a.employees))?;
    let again = engine.evaluate_targets(&repeated, targets.clone())?;
    assert_eq!(again.record(a.employees)?.outcome, Outcome::Evaluated);
    assert_ne!(generation(&again), generation(&other));
    assert_ne!(generation(&again), generation(&fresh));
    let untouched = engine.evaluate_targets(&base, targets.clone())?;
    assert_eq!(*untouched.get(model.total)?, 280);
    assert_eq!(generation(&untouched), generation(&original));
    assert_eq!(reader.reads().len(), 5);

    let alias = engine.edit(&refreshed, |tx| tx.invalidate(model.first_liability))?;
    let run = engine.evaluate_targets(&alias, targets.clone())?;
    assert_eq!(run.record(a.liability)?.outcome, Outcome::Evaluated);
    assert_eq!(run.record(a.employees)?.outcome, Outcome::Reused);
    assert_eq!(run.record(model.total)?.outcome, Outcome::Evaluated);
    assert_eq!(*run.get(model.total)?, 340);

    let reconfigured = engine.reconfigure(&refreshed, |_| Ok(()), |_| Ok(()))?;
    let a_new = reconfigured.model().groups.get("a")?;
    let kept = engine.evaluate(&reconfigured, a_new.liability)?;
    assert_eq!(
        kept.record(a_new.employees)?.invalidation_generation,
        Some(generation(&fresh))
    );
    assert_eq!(kept.record(a_new.employees)?.outcome, Outcome::Reused);
    assert!(matches!(
        engine.edit(&reconfigured, |tx| tx.invalidate(a.employees)),
        Err(Error::ForeignHandle { .. })
    ));
    let rebuilt =
        engine.reconfigure(&reconfigured, |_| Ok(()), |tx| tx.invalidate_id(source_id))?;
    let a_rebuilt = rebuilt.model().groups.get("a")?;
    assert_eq!(
        *engine
            .evaluate(&rebuilt, a_rebuilt.liability)?
            .get(a_rebuilt.liability)?,
        170
    );
    assert_eq!(reader.reads().len(), 6);

    let pinned = original.record(model.total)?.provenance.clone();
    assert_eq!(*original.get(model.total)?, 280);
    assert_eq!(original.record(model.total)?.provenance, pinned);
    assert!(!untouched.compare(&original)?.nodes[fallback_id].invalidation_changed);
    Ok(())
}

#[test]
fn ordinary_failures_retry_and_historical_observations_survive_eviction() -> Result<()> {
    let reader = Reader::default();
    let engine = reader.engine()?;
    let base = scenario(&engine)?;
    let model = base.model();
    let a = model.groups.get("a")?;
    let id = base.graph().node_id(a.liability)?;
    let targets = Targets::new()
        .with(a.employees)
        .with(a.liability)
        .with(model.fallback);
    let failed = engine.evaluate_targets(&base, targets.clone())?;
    assert_eq!(failed.record(a.employees)?.outcome, Outcome::Failed);
    assert_eq!(failed.record(a.liability)?.outcome, Outcome::Blocked);
    assert_eq!(
        failed.record(a.liability)?.blocked_by,
        [base.graph().node_id(a.employees)?.clone()]
    );
    assert_eq!(*failed.get(model.fallback)?, 918273);
    assert_eq!(reader.reads().len(), 1);

    reader.insert(1, 2026, 50);
    let original = engine.evaluate_targets(&base, targets.clone())?;
    assert_eq!(original.get(a.employees)?.0, 50);
    assert_eq!(*original.get(a.liability)?, 90);
    assert_eq!(original.record(model.fallback)?.outcome, Outcome::Reused);
    assert_eq!(reader.reads().len(), 2);
    let record = original.record(a.liability)?.clone();
    let mut bytes = Vec::new();
    write_json(original.snapshot(), &mut bytes)?;
    let archive: Snapshot = read_json(bytes.as_slice())?;
    assert_eq!(archive.records[id], record);
    let evidence = engine.evaluate_with(
        &base,
        targets.clone(),
        ExecutionSettings::default(),
        Retention::Evidence,
    )?;
    assert!(matches!(
        evidence.get(a.liability),
        Err(Error::ResultUnavailable {
            state: ResultState::Unavailable,
            ..
        })
    ));
    assert_eq!(evidence.record(a.liability)?.provenance, record.provenance);

    engine.clear_cache()?;
    assert_eq!(engine.cached_entry_count()?, 0);
    reader.insert(1, 2026, 80);
    let new = engine.evaluate_targets(&base, targets)?;
    assert_eq!(*new.get(a.liability)?, 150);
    assert_eq!(
        new.record(a.liability)?.invalidation_generation,
        record.invalidation_generation
    );
    assert_ne!(new.record(a.liability)?.provenance, record.provenance);
    assert_eq!(*original.get(a.liability)?, 90);
    assert_eq!(original.get(a.employees)?.0, 50);
    assert_eq!(original.record(a.liability)?, &record);
    assert_eq!(
        archive.archived_value(id, "i64@1")?,
        Some(&serde_json::json!(90))
    );
    assert!(archive.archived_value(id, "i64@2").is_err());
    assert_eq!(archive.evidence_only().archived_value(id, "i64@1")?, None);
    assert_eq!(evidence.snapshot().archived_value(id, "i64@1")?, None);
    let mut edited = archive.clone();
    edited.records.get_mut(id).unwrap().value = Some(serde_json::json!(150));
    assert!(edited.archived_value(id, "i64@1").is_err());
    assert_eq!(reader.reads().len(), 3);
    assert_eq!(failed.record(a.employees)?.outcome, Outcome::Failed);
    Ok(())
}

fn identity(value: &i64) -> i64 {
    *value
}

module! {
    Receiver(value: i64) {
        pub param local: i64 = 12;
        pub node result: i64 = discounted(value, local);
    }
}

module! {
    Ownership() {
        pub param root: i64 = 80;
        pub const fixed: i64 = 80;
        node computed: i64 = identity(root);
        pub module from_param = Receiver(root);
        pub module from_const = Receiver(fixed);
        pub module from_node = Receiver(computed);
        pub alias shared: i64 = root;
    }
}

#[test]
fn reusable_receivers_are_agnostic_about_dependency_origin() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Ownership>(())?;
    let model = base.model();
    let targets = Targets::new()
        .with(model.from_param.result)
        .with(model.from_const.result)
        .with(model.from_node.result);
    let run = engine.evaluate_targets(&base, targets.clone())?;
    assert_eq!(*run.get(model.from_param.result)?, 68);
    assert_eq!(*run.get(model.from_const.result)?, 68);
    assert_eq!(*run.get(model.from_node.result)?, 68);
    assert_eq!(
        base.graph().node_id(model.root)?,
        base.graph().node_id(model.shared)?
    );
    let local = engine.edit(&base, |tx| tx.set(model.from_param.local, 10))?;
    let amended = engine.evaluate_targets(&local, targets)?;
    assert_eq!(*amended.get(model.from_param.result)?, 70);
    assert_eq!(
        amended.record(model.from_const.result)?.outcome,
        Outcome::Reused
    );
    assert_eq!(
        amended.record(model.from_node.result)?.outcome,
        Outcome::Reused
    );
    let save = engine.save(&local)?;
    assert_eq!(save.params.len(), 4);
    assert_eq!(*local.get(model.from_const.local)?, 12);
    assert_eq!(*base.get(model.from_param.local)?, 12);
    Ok(())
}

#[test]
fn independently_declared_schemas_need_no_archive_codec() -> Result<()> {
    struct Model(Node<Fallback>);

    impl graphwright::ModelDefinition for Model {
        type Config = ();

        fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
            builder.register_schema::<Fallback>("fallback@1")?;
            let root = builder.root("model", "model", "model")?;
            let output = builder.compute(
                &root,
                "fallback",
                NodeOptions::new("fallback@1"),
                (),
                || Fallback(42),
            )?;
            Ok(Self(output))
        }
    }

    let engine = Engine::new();
    let initial = engine.create::<Model>(())?;
    let saved = engine.save(&initial)?;
    assert!(saved.params.is_empty());
    assert_eq!(saved.entries[0].schema.as_deref(), Some("fallback@1"));
    let loaded = engine.restore::<Model>(&saved)?;
    let handle = loaded.model().0;
    let run = engine.evaluate(&loaded, handle)?;
    assert_eq!(run.get(handle)?.0, 42);
    let id = loaded.graph().node_id(handle)?;
    assert_eq!(run.snapshot().archived_value(id, "fallback@1")?, None);
    Ok(())
}

#[test]
fn the_cache_budget_can_evict_a_value_that_an_execution_still_pins() -> Result<()> {
    let reader = Reader::default();
    reader.insert(1, 2026, 50);
    let context = ExecutionContext::new().with_resource(reader.clone(), "reader@1")?;
    let engine = Engine::with_context_and_cache_capacity(context, 1);
    let base = scenario(&engine)?;
    let a = base.model().groups.get("a")?;
    let b = base.model().groups.get("b")?;
    let first = engine.evaluate(&base, a.index)?;
    assert_eq!(*first.get(a.index)?, 1);
    engine.evaluate(&base, b.index)?;
    assert_eq!(engine.cached_entry_count()?, 1);
    reader.insert(2, 2026, 80);
    let second = engine.evaluate(&base, a.index)?;
    assert_eq!(*second.get(a.index)?, 2);
    assert_eq!(*first.get(a.index)?, 1);
    assert_ne!(
        first.record(a.index)?.provenance,
        second.record(a.index)?.provenance
    );
    assert_eq!(reader.index_reads(), 3);
    Ok(())
}

#[test]
fn a_late_execution_cannot_populate_a_newer_generation() -> Result<()> {
    use std::{
        sync::{
            atomic::{AtomicU32, Ordering},
            mpsc,
        },
        time::Duration,
    };

    struct Gate {
        calls: AtomicU32,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    struct Model(Node<u32>);

    impl graphwright::ModelDefinition for Model {
        type Config = ();

        fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
            let root = builder.root("test", "test", "test")?;
            let gate = builder.context().resource::<Gate>()?;
            let node =
                builder.compute(&root, "next", NodeOptions::new("next@1"), (), move || {
                    let next = gate.calls.fetch_add(1, Ordering::SeqCst);
                    if next == 0 {
                        gate.entered.send(()).unwrap();
                        gate.release
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(10))
                            .unwrap();
                    }
                    next
                })?;
            Ok(Self(node))
        }
    }

    let (entered, waiting) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let context = ExecutionContext::new().with_resource(
        Gate {
            calls: AtomicU32::new(0),
            entered,
            release: Mutex::new(blocked),
        },
        "gate@1",
    )?;
    let engine = Engine::with_context(context);
    let base = engine.create::<Model>(())?;
    std::thread::scope(|scope| {
        let handle = base.model().0;
        let old = scope.spawn(|| engine.evaluate(&base, base.model().0));
        waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        let new = engine.edit(&base, |tx| tx.invalidate(handle))?;
        let fresh = engine.evaluate(&new, handle)?;
        release.send(()).unwrap();
        let old = old.join().unwrap()?;
        assert_eq!(*old.get(handle)?, 0);
        assert_eq!(*fresh.get(handle)?, 1);

        let warm = engine.evaluate(&new, handle)?;
        assert_eq!(*warm.get(handle)?, 1);
        assert_eq!(warm.record(handle)?.outcome, Outcome::Reused);
        assert_eq!(
            warm.record(handle)?.provenance,
            fresh.record(handle)?.provenance
        );
        assert_ne!(
            warm.record(handle)?.invalidation_generation,
            old.record(handle)?.invalidation_generation
        );
        Ok(())
    })
}
