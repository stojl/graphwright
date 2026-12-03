use graphwright::{
    Engine, Error, Graph, InputState, LiveHistory, Result,
    audit::Status,
    engine::{Change, EditContext, EventKind, ExecutionSettings, Outcome, RunRequest},
    graph::{CollectionKey, GraphBuilder, InputOptions, NodeOptions},
    module,
    persistence::{Checkpoint, read_json, write_json},
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Barrier};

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
        pub input people: f64 = initial;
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
        pub input capacity: f64 = 20.0;
        input rate: f64 = 1.0;
        node shared_rate: f64 = doubled(rate);
        node total_demand: f64 = total(groups[*].demand);
        node allocation_fraction: f64 = fraction(total_demand, capacity);
    }
}

fn compile(g: &mut GraphBuilder, specs: &[Spec]) -> Result<Allocation> {
    Allocation::build(g, specs.to_vec())
}

#[test]
fn structural_edits_keep_compatible_state_and_cache_and_publish_once() -> Result<()> {
    let compiler = |g: &mut GraphBuilder, specs: &Vec<Spec>| compile(g, specs);
    let engine = LiveHistory::configured(vec![spec("a", 5.0), spec("b", 20.0)], compiler)?;
    let v1 = engine.view();
    let a = v1.model.groups.get("a")?;
    let b = v1.model.groups.get("b")?;
    let a_people = v1.graph.node_id(a.people)?.clone();
    let a_demand = v1.graph.node_id(a.demand)?.clone();
    let b_demand = v1.graph.node_id(b.demand)?.clone();
    let b_allocation = v1.graph.node_id(b.allocation)?.clone();
    let total = v1.graph.node_id(v1.model.outputs.total)?.clone();
    let ordered = v1.graph.node_id(v1.model.outputs.ordered)?.clone();
    let shared = v1.graph.description().find("shared_rate").unwrap().clone();

    engine.transaction_as(EditContext::new("analyst", "set people"), |tx| {
        tx.set(a.people, 10.0)
    })?;
    let base = engine.view();
    let people_revision = base.scenario.input_revision(a.people)?;
    let baseline = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(*baseline.execution.get(v1.model.outputs.total)?, 20.0);
    assert_eq!(
        baseline.execution.get(v1.model.outputs.ordered)?,
        "a:40,b:80"
    );

    let (_, listener) = engine.subscribe();
    let add = engine.edit_with(
        EditContext::new("analyst", "add two groups and update defaults"),
        |config| {
            config[0].people = 5000.0;
            config[1].people = 1000.0;
            config.extend([spec("c", 30.0), spec("d", 40.0)]);
            Ok(())
        },
        |_| Ok(()),
    )?;
    let event = listener.try_recv().unwrap();
    assert!(matches!(event.kind, EventKind::Edited(_)));
    assert_eq!(event.structure, add.structure);
    assert!(listener.try_recv().is_err());
    let Change::Structure(structure) = &add.change else {
        panic!("expected structural edit")
    };
    assert_eq!(structure.modules.added.len(), 2);
    assert!(structure.nodes.retained.contains(&a_people));
    assert_eq!(structure.inputs.len(), 2);

    let v2 = engine.view();
    assert_eq!(v2.structure, add.structure);
    assert_eq!(v2.configuration.len(), 4);
    let a2 = v2.model.groups.get("a")?;
    let b2 = v2.model.groups.get("b")?;
    assert_eq!(*v2.scenario.get(a2.people)?, 10.0);
    assert_eq!(*v2.scenario.get(b2.people)?, 20.0);
    assert_eq!(*v2.scenario.get(v2.model.groups.get("c")?.people)?, 30.0);
    assert_eq!(v2.scenario.input_revision(a2.people)?, people_revision);
    assert!(v2.scenario.get(a.people).is_err());
    let refreshed = v2.graph.refresh_input(&v1.graph, a.people)?;
    assert_eq!(v2.graph.node_id(refreshed)?, &a_people);

    let added = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(added.snapshot.structure, Some(v2.structure));
    assert_eq!(
        added.execution.get(v2.model.outputs.ordered)?,
        "a:40,b:80,c:120,d:160"
    );
    assert_eq!(*added.execution.get(v2.model.outputs.total)?, 20.0);
    for id in [&a_demand, &b_demand, &shared] {
        assert_eq!(added.snapshot.records[id].outcome, Outcome::Reused);
        assert_eq!(
            added.snapshot.records[id].provenance,
            baseline.snapshot.records[id].provenance
        );
        assert!(!add.invalidated.contains(id));
    }
    for id in [&b_allocation, &total, &ordered] {
        assert_eq!(added.snapshot.records[id].outcome, Outcome::Evaluated);
        assert!(add.invalidated.contains(id));
    }
    assert!(
        added
            .execution
            .compare(&Engine::new().evaluate_inputs(
                &v2.graph,
                &v2.scenario,
                RunRequest::All,
                ExecutionSettings::default()
            )?)?
            .matches()
    );

    let rename = engine.edit(|config| {
        config[0].name = "A renamed".into();
        Ok(())
    })?;
    assert!(rename.invalidated.is_empty());
    let v3 = engine.view();
    assert_eq!(
        v3.graph.description().find(r#"groups["A renamed"].demand"#),
        Some(&a_demand)
    );
    assert!(v3.graph.description().find("groups.a.demand").is_none());
    let renamed = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(renamed.snapshot.count(Outcome::Evaluated), 0);
    assert!(renamed.execution.compare(&added.execution)?.matches());

    let reorder = engine.edit(|config| {
        config.swap(0, 1);
        Ok(())
    })?;
    assert!(reorder.invalidated.contains(&ordered));
    assert!(!reorder.invalidated.contains(&b_demand));
    let v4 = engine.view();
    let reordered = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(
        reordered.execution.get(v4.model.outputs.ordered)?,
        "b:80,a:40,c:120,d:160"
    );
    assert_eq!(
        reordered.snapshot.records[&a_demand].outcome,
        Outcome::Reused
    );
    assert_eq!(
        reordered.snapshot.records[&ordered].outcome,
        Outcome::Evaluated
    );

    engine.edit(|config| {
        config.retain(|group| group.key != "b");
        Ok(())
    })?;
    let removed = engine.view();
    assert!(removed.graph.refresh(&v1.graph, b.demand).is_err());
    let remove_run = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    assert_eq!(
        reordered.execution.compare(&remove_run.execution)?.nodes[&b_demand].status,
        Status::Removed
    );
    assert_eq!(*baseline.execution.get(b.demand)?, 80.0);
    assert!(
        engine
            .edit(|config| {
                config.push(spec("b", 1.0));
                Ok(())
            })
            .is_err()
    );

    let mut buffer = Vec::new();
    write_json(&engine.checkpoint(), &mut buffer)?;
    let checkpoint: Checkpoint<Vec<Spec>> = read_json(buffer.as_slice())?;
    assert_eq!(checkpoint.revisions.len(), engine.history().len() + 1);
    let reopened = LiveHistory::reopen(checkpoint, compiler)?;
    let restored = reopened.view();
    assert_eq!(restored.structure, removed.structure);
    assert_eq!(
        *restored
            .scenario
            .get(restored.model.groups.get("a")?.people)?,
        10.0
    );
    assert_ne!(
        restored
            .scenario
            .input_revision(restored.model.groups.get("a")?.people)?,
        people_revision
    );
    assert!(
        reopened
            .edit(|config| {
                config.push(spec("b", 2.0));
                Ok(())
            })
            .is_err()
    );
    reopened.edit_with(
        EditContext::new("analyst", "restore b"),
        |config| {
            config.push(spec("b", 2.0));
            Ok(())
        },
        |migration| {
            let id = migration
                .candidate()
                .description()
                .find_module("groups.b")
                .unwrap()
                .clone();
            migration.restore_module(&id)
        },
    )?;
    let restored_b = reopened.view();
    assert_eq!(
        *restored_b
            .scenario
            .get(restored_b.model.groups.get("b")?.people)?,
        2.0
    );
    Ok(())
}

fn within_capacity(populations: &[&f64], capacity: &f64) -> std::result::Result<(), &'static str> {
    (populations.iter().map(|value| **value).sum::<f64>() <= *capacity)
        .then_some(())
        .ok_or("total population exceeds capacity")
}

module! {
    CheckedAllocation(config specs: Vec<Spec>) {
        pub module allocation = Allocation(specs);
        validate capacity = within_capacity(allocation.groups[*].people, allocation.capacity);
    }
}

#[test]
fn invalid_topology_and_input_batches_roll_back() -> Result<()> {
    let engine = LiveHistory::configured(vec![spec("a", 5.0)], |g, config| {
        CheckedAllocation::build(g, Vec::clone(config))
    })?;
    let (initial, receiver) = engine.subscribe();
    let people = initial.model.allocation.groups.get("a")?.people;
    assert!(
        engine
            .transaction(|tx| {
                tx.set(people, 10.0)?;
                tx.set(initial.model.allocation.capacity, 9.0)
            })
            .is_err()
    );
    assert!(
        engine
            .edit(|config| {
                config.push(spec("valid", 3.0));
                config.push(spec("a", 6.0));
                Ok(())
            })
            .is_err()
    );
    assert!(
        engine
            .edit(|config| {
                config.push(spec("over-capacity", 16.0));
                Ok(())
            })
            .is_err()
    );
    assert!(receiver.try_recv().is_err());
    assert!(engine.history().is_empty());
    let current = engine.view();
    assert_eq!(current.structure, initial.structure);
    assert_eq!(current.scenario.revision(), initial.scenario.revision());
    assert_eq!(*current.scenario.get(people)?, 5.0);
    assert_eq!(current.configuration.len(), 1);
    Ok(())
}

#[test]
fn concurrent_value_commit_survives_candidate_compilation_and_old_run_cannot_publish() -> Result<()>
{
    let entered = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    let engine = LiveHistory::configured(vec![spec("a", 5.0)], {
        let (entered, resume) = (entered.clone(), resume.clone());
        move |g, config| {
            let model = Allocation::build(g, Vec::clone(config))?;
            if config.len() == 2 {
                entered.wait();
                resume.wait();
            }
            Ok(model)
        }
    })?;
    let old = engine.view();
    let pending = engine.begin_run(RunRequest::All, ExecutionSettings::default(), false)?;
    std::thread::scope(|scope| -> Result<()> {
        let edit = scope.spawn(|| {
            engine.edit(|config| {
                config.push(spec("b", 1.0));
                Ok(())
            })
        });
        entered.wait();
        let write = engine.transaction(|tx| tx.set(old.model.groups.get("a")?.people, 50.0));
        resume.wait();
        write?;
        edit.join().unwrap()?;
        Ok(())
    })?;

    let new = engine.view();
    assert_eq!(*new.scenario.get(new.model.groups.get("a")?.people)?, 50.0);
    let current = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
    let late = pending.execute();
    assert!(!late.published);
    assert_eq!(late.execution.get(old.model.outputs.ordered)?, "a:20");
    assert_eq!(engine.view().latest.unwrap().id, current.snapshot.id);
    assert!(
        engine
            .executions()
            .iter()
            .any(|snapshot| snapshot.id == late.snapshot.id)
    );
    assert!(
        engine
            .transaction(|tx| tx.set(old.model.capacity, 30.0))
            .is_err()
    );

    let entered = Arc::new(Barrier::new(2));
    let resume = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| -> Result<()> {
        let edit = scope.spawn(|| {
            engine.edit_with(
                EditContext::new("analyst", "stage migration"),
                |config| {
                    config.push(spec("c", 8.0));
                    Ok(())
                },
                |_| {
                    entered.wait();
                    resume.wait();
                    Ok(())
                },
            )
        });
        entered.wait();
        let write = engine.transaction(|tx| tx.set(new.model.capacity, 30.0));
        resume.wait();
        write?;
        assert!(matches!(edit.join().unwrap(), Err(Error::Conflict(_))));
        Ok(())
    })?;
    assert_eq!(*engine.view().scenario.get(new.model.capacity)?, 30.0);
    assert_eq!(engine.view().configuration.len(), 2);
    Ok(())
}

#[derive(Clone)]
struct Kernel {
    edge: bool,
    version: &'static str,
    multiplier: f64,
    require_ordered_bounds: bool,
}

type KernelModel = (
    graphwright::Input<f64>,
    graphwright::Node<f64>,
    graphwright::Node<f64>,
);

fn kernel(g: &mut GraphBuilder, config: &Kernel) -> Result<KernelModel> {
    let root = g.root("kernel", "kernel", "kernel@1")?;
    let a = g.input(&root, "a", "a", Some(3.0_f64), InputOptions::default())?;
    let b = g.input(&root, "b", "b", Some(8.0_f64), InputOptions::default())?;
    if config.require_ordered_bounds {
        g.validate_candidate(&root, "ordered-bounds", (a, b), |low: &f64, high: &f64| {
            (low <= high).then_some(()).ok_or("low exceeds high")
        })?;
    }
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
    Ok((a, stable, changed))
}

#[test]
fn operation_version_edge_and_configuration_invalidate_the_same_node_id() -> Result<()> {
    let engine = LiveHistory::configured(
        Kernel {
            edge: false,
            version: "multiply@1",
            multiplier: 1.0,
            require_ordered_bounds: false,
        },
        kernel,
    )?;
    let view = engine.view();
    let dirty = view.graph.node_id(view.model.2)?.clone();
    let stable = view.graph.node_id(view.model.1)?.clone();
    engine.run(RunRequest::All, ExecutionSettings::default(), false)?;

    for (field, expected) in [(0, 8.0), (1, 8.0), (2, 16.0)] {
        let change = engine.edit(|config| {
            match field {
                0 => config.edge = true,
                1 => config.version = "multiply@2",
                _ => config.multiplier = 2.0,
            }
            Ok(())
        })?;
        let current = engine.view();
        assert_eq!(current.graph.node_id(current.model.2)?, &dirty);
        assert!(change.invalidated.contains(&dirty));
        let run = engine.run(RunRequest::All, ExecutionSettings::default(), false)?;
        assert_eq!(*run.execution.get(current.model.2)?, expected);
        assert_eq!(run.snapshot.records[&dirty].outcome, Outcome::Evaluated);
        assert_eq!(run.snapshot.records[&stable].outcome, Outcome::Reused);
    }
    let previous = engine.view();
    engine.transaction(|tx| tx.set(previous.model.0, 9.5))?;
    assert!(
        engine
            .edit(|config| {
                config.require_ordered_bounds = true;
                Ok(())
            })
            .is_err()
    );
    assert_eq!(*engine.view().scenario.get(previous.model.0)?, 9.5);
    engine.edit_with(
        EditContext::new("analyst", "bring the lower bound within limits"),
        |config| {
            config.require_ordered_bounds = true;
            Ok(())
        },
        |migration| {
            let id = migration.previous_graph().node_id(previous.model.0)?;
            migration.set(migration.candidate().rebind_input(id)?, 8.0)
        },
    )?;
    let migrated = engine.view();
    assert_eq!(*migrated.scenario.get(migrated.model.0)?, 8.0);
    Ok(())
}

#[test]
fn compatible_scenario_persistence_keeps_missing_inputs_and_checks_schema() -> Result<()> {
    let (old, value) = Graph::build(|g| {
        let root = g.root("model", "model", "model@1")?;
        g.input::<f64>(&root, "value", "value", None, InputOptions::default())
    })?;
    assert!(
        InputState::with_defaults(&old)?
            .input_revision(value)?
            .is_none()
    );
    let bytes = serde_json::to_vec(&InputState::with_defaults(&old)?)?;

    let (new, value) = Graph::build(|g| {
        let root = g.root("model", "model", "model@2")?;
        g.input(
            &root,
            "value",
            "value",
            Some(1.0_f64),
            InputOptions::default(),
        )
    })?;
    let saved: InputState = serde_json::from_slice(&bytes)?;
    assert!(saved.clone().restore(&new).is_err());
    let migrated = saved.clone().migrate_saved(&new)?;
    assert!(migrated.get(value).is_err());

    let (incompatible, _) = Graph::build(|g| {
        let root = g.root("model", "model", "model@2")?;
        g.input(
            &root,
            "value",
            "value",
            Some(1_u32),
            InputOptions::default(),
        )
    })?;
    assert!(saved.migrate_saved(&incompatible).is_err());
    Ok(())
}

fn bounded_amount(amount: &u32, limit: &u32) -> std::result::Result<(), &'static str> {
    (amount <= limit)
        .then_some(())
        .ok_or("amount exceeds limit")
}

fn doubled_amount(amount: &u32) -> u32 {
    amount * 2
}

module! {
    Captioned(config text: (String, String)) {
        #[graph(label = &text.0, description = &text.1)]
        pub input amount: u32 = 3;
        input limit: u32 = 8;
        validate bounds = bounded_amount(amount, limit);
        pub node total: u32 = doubled_amount(amount);
    }
}

#[test]
fn input_annotations_change_inspection_without_changing_model_contracts() -> Result<()> {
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
        candidate.input_version(candidate.model().amount)?,
        original.input_version(original.model().amount)?
    );
    assert!(!original.compare(&candidate)?.topology_changed);
    let change = candidate.structure_change().unwrap();
    assert!(change.metadata_only.contains(id));
    assert!(change.schema_changed.is_empty());
    let input = candidate.graph().description().nodes[id]
        .input
        .as_ref()
        .unwrap();
    assert_eq!(input.label, "Revised");
    assert_eq!(input.description, "Revised description");
    assert!(matches!(
        engine.edit(&candidate, |tx| tx.set(tx.model().amount, 9)),
        Err(Error::Validation(_))
    ));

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

    let live =
        LiveHistory::configured(captions(), |g, config| Captioned::build(g, config.clone()))?;
    live.transaction(|tx| tx.set(live.view().model.amount, 6))?;
    let checkpoint: Checkpoint<(String, String)> =
        serde_json::from_slice(&serde_json::to_vec(&live.checkpoint())?)?;
    let reopened = LiveHistory::reopen(checkpoint, |g, _| {
        Captioned::build(g, ("Revised".into(), "Revised description".into()))
    })?;
    let view = reopened.view();
    assert_eq!(view.scenario.get(view.model.amount)?, &6);
    Ok(())
}
