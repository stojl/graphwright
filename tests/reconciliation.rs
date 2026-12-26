use graphwright::{
    Engine, Error, ModelDefinition, Node, Result,
    audit::Status,
    engine::Outcome,
    graph::{CollectionKey, GraphBuilder, NodeOptions, ParamOptions},
    module,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

fn demand(people: &f64, rate: &f64) -> f64 {
    people * rate
}

fn fraction(total: &f64, capacity: &f64) -> f64 {
    if *total == 0.0 {
        0.0
    } else {
        (capacity / total).min(1.0)
    }
}

fn total(values: &[&f64]) -> f64 {
    values.iter().map(|value| **value).sum()
}

fn ordered(values: &[(&str, &f64)]) -> String {
    values
        .iter()
        .map(|(key, value)| format!("{key}:{value}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn doubled(value: &f64) -> f64 {
    value * 2.0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Spec {
    key: String,
    name: String,
    people: f64,
}

fn spec(key: &str, people: f64) -> Spec {
    Spec {
        key: key.into(),
        name: key.into(),
        people,
    }
}

module! {
    Group(allocation_fraction: f64, shared_rate: f64, config initial: f64) {
        pub param people: f64 = initial;
        node population: f64 = doubled(people);
        pub node demand: f64 = demand(population, shared_rate);
        pub node allocation: f64 = demand(demand, allocation_fraction);
    }
}

module! {
    Allocation(config specs: Vec<Spec>) {
        pub module groups = for spec in specs {
            CollectionKey::named(spec.key, spec.name) => Group(allocation_fraction, shared_rate, spec.people)
        };
        pub module outputs {
            pub node total: f64 = total(groups[*].allocation);
            pub node ordered: String = ordered(keyed(groups[*].demand));
        }
        pub param capacity: f64 = 20.0;
        param rate: f64 = 1.0;
        node shared_rate: f64 = doubled(rate);
        node total_demand: f64 = total(groups[*].demand);
        node allocation_fraction: f64 = fraction(total_demand, capacity);
    }
}

#[test]
fn structural_edits_keep_compatible_state_and_cache() -> Result<()> {
    let engine = Engine::new();
    let v1 = engine.create::<Allocation>(vec![spec("a", 5.0), spec("b", 20.0)])?;
    let a = v1.model().groups.get("a")?;
    let b = v1.model().groups.get("b")?;
    let a_people = v1.graph().node_id(a.people)?.clone();
    let a_demand = v1.graph().node_id(a.demand)?.clone();
    let b_demand = v1.graph().node_id(b.demand)?.clone();
    let b_allocation = v1.graph().node_id(b.allocation)?.clone();
    let total = v1.graph().node_id(v1.model().outputs.total)?.clone();
    let ordered = v1.graph().node_id(v1.model().outputs.ordered)?.clone();
    let shared = v1
        .graph()
        .description()
        .find("shared_rate")
        .unwrap()
        .clone();

    let base = engine.edit(&v1, |tx| tx.set(a.people, 10.0))?;
    let people_version = base.param_version(a.people)?;
    let baseline = engine.run_all(&base)?;
    assert_eq!(*baseline.get(v1.model().outputs.total)?, 20.0);
    assert_eq!(baseline.get(v1.model().outputs.ordered)?, "a:40,b:80");

    let v2 = engine.reconfigure(
        &base,
        |config| {
            config[0].people = 5000.0;
            config[1].people = 1000.0;
            config.extend([spec("c", 30.0), spec("d", 40.0)]);
            Ok(())
        },
        |_| Ok(()),
    )?;
    let structure = v2.structure_change().unwrap();
    assert_eq!(structure.modules.added.len(), 2);
    assert!(structure.nodes.retained.contains(&a_people));
    assert_eq!(structure.params.len(), 2);
    assert_eq!(v2.config().len(), 4);
    let a2 = v2.model().groups.get("a")?;
    let b2 = v2.model().groups.get("b")?;
    assert_eq!(*v2.get(a2.people)?, 10.0);
    assert_eq!(*v2.get(b2.people)?, 20.0);
    assert_eq!(*v2.get(v2.model().groups.get("c")?.people)?, 30.0);
    assert_eq!(v2.param_version(a2.people)?, people_version);
    assert!(v2.get(a.people).is_err());
    let refreshed = v2.graph().refresh_param(v1.graph(), a.people)?;
    assert_eq!(v2.graph().node_id(refreshed)?, &a_people);

    let added = engine.run_all(&v2)?;
    assert_eq!(
        added.get(v2.model().outputs.ordered)?,
        "a:40,b:80,c:120,d:160"
    );
    assert_eq!(*added.get(v2.model().outputs.total)?, 20.0);
    let (before, after) = (&baseline.evidence().records, &added.evidence().records);
    for id in [&a_demand, &b_demand, &shared] {
        assert_eq!(after[id].outcome, Outcome::Reused);
        assert_eq!(after[id].provenance, before[id].provenance);
    }
    for id in [&b_allocation, &total, &ordered] {
        assert_eq!(after[id].outcome, Outcome::Evaluated);
    }
    assert!(added.compare(&Engine::new().run_all(&v2)?)?.matches());

    let v3 = engine.reconfigure(
        &v2,
        |config| {
            config[0].name = "A renamed".into();
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert_eq!(
        v3.graph()
            .description()
            .find(r#"groups["A renamed"].demand"#),
        Some(&a_demand)
    );
    assert!(v3.graph().description().find("groups.a.demand").is_none());
    let renamed = engine.run_all(&v3)?;
    assert_eq!(renamed.evidence().count(Outcome::Evaluated), 0);
    assert!(renamed.compare(&added)?.matches());

    let v4 = engine.reconfigure(
        &v3,
        |config| {
            config.swap(0, 1);
            Ok(())
        },
        |_| Ok(()),
    )?;
    let reordered = engine.run_all(&v4)?;
    assert_eq!(
        reordered.get(v4.model().outputs.ordered)?,
        "b:80,a:40,c:120,d:160"
    );
    let records = &reordered.evidence().records;
    assert_eq!(records[&a_demand].outcome, Outcome::Reused);
    assert_eq!(records[&b_demand].outcome, Outcome::Reused);
    assert_eq!(records[&ordered].outcome, Outcome::Evaluated);

    let removed = engine.reconfigure(
        &v4,
        |config| {
            config.retain(|group| group.key != "b");
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert!(removed.graph().refresh(v1.graph(), b.demand).is_err());
    let remove_run = engine.run_all(&removed)?;
    assert_eq!(
        reordered.compare(&remove_run)?.nodes[&b_demand].status,
        Status::Removed
    );
    assert_eq!(*baseline.get(b.demand)?, 80.0);
    Ok(())
}

#[test]
fn retired_members_stay_retired_after_saving_and_need_explicit_restoration() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Allocation>(vec![spec("a", 5.0), spec("b", 20.0)])?;
    let edited = engine.edit(&base, |tx| {
        tx.set(base.model().groups.get("a")?.people, 10.0)
    })?;
    let removed = engine.reconfigure(
        &edited,
        |config| {
            config.pop();
            Ok(())
        },
        |_| Ok(()),
    )?;
    let saved = serde_json::from_slice(&serde_json::to_vec(&engine.save(&removed)?)?)?;
    let reopened = engine.restore::<Allocation>(&saved)?;
    assert_eq!(
        *reopened.get(reopened.model().groups.get("a")?.people)?,
        10.0
    );
    let add_b = |config: &mut Vec<Spec>| {
        config.push(spec("b", 2.0));
        Ok(())
    };
    for scenario in [&removed, &reopened] {
        assert!(engine.reconfigure(scenario, add_b, |_| Ok(())).is_err());
    }
    let restored = engine.reconfigure_with(
        &reopened,
        add_b,
        |migration| {
            let id = migration
                .candidate()
                .description()
                .find_module("groups.b")
                .unwrap()
                .clone();
            migration.restore_module(&id)
        },
        |_| Ok(()),
    )?;
    assert_eq!(
        *restored.get(restored.model().groups.get("b")?.people)?,
        2.0
    );
    Ok(())
}

struct Bounded(Allocation);

impl ModelDefinition for Bounded {
    type Config = Vec<Spec>;

    fn build(g: &mut GraphBuilder, config: Self::Config) -> Result<Self> {
        if config.iter().map(|member| member.people).sum::<f64>() > 20.0 {
            return Err(Error::Build("initial population exceeds capacity".into()));
        }
        Ok(Self(Allocation::build(g, config)?))
    }
}

#[test]
fn rejected_topology_and_param_batches_leave_the_base_unchanged() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Bounded>(vec![spec("a", 5.0)])?;
    let people = base.model().0.groups.get("a")?.people;
    let capacity = base.model().0.capacity;
    let rejected = engine.edit(&base, |tx| {
        tx.set(people, 10.0)?;
        tx.set(capacity, 9.0)?;
        if tx.get(people)? > tx.get(capacity)? {
            return Err(Error::State("population exceeds capacity".into()));
        }
        Ok(())
    });
    assert!(rejected.is_err());
    for added in [
        vec![spec("valid", 3.0), spec("a", 6.0)],
        vec![spec("over-capacity", 16.0)],
    ] {
        let candidate = engine.reconfigure(
            &base,
            |config| {
                config.extend(added);
                Ok(())
            },
            |_| Ok(()),
        );
        assert!(candidate.is_err());
    }
    assert_eq!(*base.get(people)?, 5.0);
    assert_eq!(*base.get(capacity)?, 20.0);
    assert_eq!(base.config().len(), 1);
    Ok(())
}

#[derive(Clone)]
struct Kernel {
    edge: bool,
    version: &'static str,
    multiplier: f64,
}

struct KernelModel {
    stable: Node<f64>,
    changed: Node<f64>,
}

impl ModelDefinition for KernelModel {
    type Config = Kernel;

    fn build(g: &mut GraphBuilder, config: Kernel) -> Result<Self> {
        let root = g.root("kernel", "kernel", "kernel@1")?;
        let a = g.param(&root, "a", "a", Some(3.0_f64), ParamOptions::default())?;
        let b = g.param(&root, "b", "b", Some(8.0_f64), ParamOptions::default())?;
        let stable = g.compute(&root, "stable", NodeOptions::new("double@1"), (b,), doubled)?;
        let changed = g.reserve(
            &root,
            "changed",
            "changed",
            NodeOptions::new(config.version),
        )?;
        let dependency = if config.edge { b } else { a };
        let multiplier = config.multiplier;
        g.operation_configuration(changed, multiplier)?;
        g.define(changed, (dependency,), move |value: &f64| {
            value * multiplier
        })?;
        Ok(Self { stable, changed })
    }
}

#[test]
fn operation_version_edge_and_configuration_invalidate_the_same_node_id() -> Result<()> {
    let engine = Engine::new();
    let mut current = engine.create::<KernelModel>(Kernel {
        edge: false,
        version: "multiply@1",
        multiplier: 1.0,
    })?;
    let dirty = current.graph().node_id(current.model().changed)?.clone();
    let stable = current.graph().node_id(current.model().stable)?.clone();
    engine.run_all(&current)?;

    for (field, expected) in [(0, 8.0), (1, 8.0), (2, 16.0)] {
        current = engine.reconfigure(
            &current,
            |config| {
                match field {
                    0 => config.edge = true,
                    1 => config.version = "multiply@2",
                    _ => config.multiplier = 2.0,
                }
                Ok(())
            },
            |_| Ok(()),
        )?;
        let changed = current.model().changed;
        assert_eq!(current.graph().node_id(changed)?, &dirty);
        let run = engine.run_all(&current)?;
        assert_eq!(*run.get(changed)?, expected);
        assert_eq!(run.evidence().records[&dirty].outcome, Outcome::Evaluated);
        assert_eq!(run.evidence().records[&stable].outcome, Outcome::Reused);
    }
    Ok(())
}

module! {
    Unset @ "model"() {
        pub param value: f64;
    }
}

module! {
    Defaulted @ "model"() {
        pub param value: f64 = 1.0;
    }
}

module! {
    Retyped @ "model"() {
        pub param value: u32 = 1;
    }
}

#[test]
fn restoring_keeps_missing_params_and_checks_schemas() -> Result<()> {
    let engine = Engine::new();
    let unset = engine.create::<Unset>(())?;
    assert!(unset.param_version(unset.model().value)?.is_none());
    let saved = engine.save(&unset)?;
    let restored = engine.restore::<Defaulted>(&saved)?;
    assert!(restored.get(restored.model().value).is_err());
    assert!(engine.restore::<Retyped>(&saved).is_err());
    Ok(())
}

fn doubled_amount(amount: &u32) -> u32 {
    amount * 2
}

module! {
    Captioned(config text: (String, String)) {
        #[graph(label = &text.0, description = &text.1)]
        pub param amount: u32 = 3;
        pub node total: u32 = doubled_amount(amount);
    }
}

#[test]
fn param_annotations_change_inspection_without_changing_model_contracts() -> Result<()> {
    let engine = Engine::new();
    let captions = || ("Original".into(), "Original description".into());
    let renamed = || ("Revised".into(), "Revised description".into());
    let original = engine.create::<Captioned>(captions())?;
    let original = engine.edit(&original, |tx| tx.set(tx.model().amount, 6))?;
    let before = engine.run_all(&original)?;
    let candidate = engine.reconfigure(
        &original,
        |text| {
            *text = renamed();
            Ok(())
        },
        |_| Ok(()),
    )?;
    let id = original.graph().node_id(original.model().amount)?;
    assert_eq!(candidate.graph().node_id(candidate.model().amount)?, id);
    assert_eq!(candidate.graph().revision(), original.graph().revision());
    assert_eq!(
        candidate.param_version(candidate.model().amount)?,
        original.param_version(original.model().amount)?
    );
    assert!(!original.compare(&candidate)?.topology_changed);
    let change = candidate.structure_change().unwrap();
    assert!(change.metadata_only.contains(id));
    assert!(change.schema_changed.is_empty());
    let param = candidate.graph().description().nodes[id]
        .param
        .as_ref()
        .unwrap();
    assert_eq!(param.label, "Revised");
    assert_eq!(param.description, "Revised description");
    let after = engine.run_all(&candidate)?;
    assert_eq!(
        after.record(candidate.model().total)?.outcome,
        Outcome::Reused
    );
    let difference = &before.compare(&after)?.nodes[id];
    assert!(difference.metadata_changed);
    assert_eq!(difference.status, Status::Equal);

    let mut saved = engine.save(&original)?;
    saved.configuration = serde_json::to_value(renamed())?;
    let restored = engine.restore::<Captioned>(&saved)?;
    assert_eq!(restored.get(restored.model().amount)?, &6);

    Ok(())
}

/// `outer.inner.value` and `other.value`, both reading `source` through ports.
struct Nested;

#[derive(Clone)]
struct NestedConfig {
    outer_version: u32,
    through_alias: bool,
}

impl ModelDefinition for Nested {
    type Config = NestedConfig;

    fn build(builder: &mut GraphBuilder, config: NestedConfig) -> Result<Self> {
        let root = builder.root("nested", "Nested", "nested")?;
        let source = builder.param(&root, "source", "source", Some(1_i64), Default::default())?;
        let alias = builder.alias::<i64>(&root, "alias", "alias", true)?;
        builder.bind(alias, source)?;
        let outer = builder.module(&root, "outer", "outer", "outer")?;
        builder.module_schema_version(&outer, config.outer_version)?;
        let inner = builder.module(&outer, "inner", "inner", "leaf")?;
        let other = builder.module(&root, "other", "other", "leaf")?;
        let outer_port = builder.incoming::<i64>(&outer, "port")?;
        if config.through_alias {
            builder.bind(outer_port, alias)?;
        } else {
            builder.bind(outer_port, source)?;
        }
        for (module, target) in [(&inner, outer_port), (&other, source.node())] {
            let port = builder.incoming::<i64>(module, "port")?;
            builder.bind(port, target)?;
            let options = NodeOptions::new("value@1");
            builder.compute(module, "value", options, (port,), |value: &i64| *value)?;
        }
        Ok(Self)
    }
}

#[test]
fn ancestor_schemas_and_outer_port_bindings_reach_nested_nodes() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Nested>(NestedConfig {
        outer_version: 1,
        through_alias: false,
    })?;
    let id = |path| base.graph().description().find(path).unwrap().clone();
    let nested = BTreeSet::from([id("outer.inner.value")]);

    let upgraded = engine.reconfigure(
        &base,
        |config| {
            config.outer_version = 2;
            Ok(())
        },
        |_| Ok(()),
    )?;
    let change = upgraded.structure_change().unwrap();
    assert_eq!(change.schema_changed, nested);
    assert!(change.rewired.is_empty());
    // Refreshing a handle checks each node on its own and must agree.
    for node in &change.nodes.retained {
        let refreshed = upgraded.refresh(&base, base.graph().rebind::<i64>(node)?);
        assert_eq!(refreshed.is_err(), change.schema_changed.contains(node));
    }

    let rebound = engine.reconfigure(
        &base,
        |config| {
            config.through_alias = true;
            Ok(())
        },
        |_| Ok(()),
    )?;
    let change = rebound.structure_change().unwrap();
    assert_eq!(change.rewired, nested);
    assert!(change.schema_changed.is_empty());
    Ok(())
}
