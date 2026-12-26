use graphwright::{
    Engine, Execution, GraphBuilder, ModelDefinition, Node, NodeId, Param, Result,
    engine::{Outcome, Retention, Targets},
    graph::{NodeOptions, ParamOptions, Projection},
};
use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Barrier, Mutex},
    thread,
};

fn workers(count: usize) -> NonZeroUsize {
    NonZeroUsize::new(count).unwrap()
}

/// A reproducible pseudorandom sequence.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }
}

/// Params followed by sums, fallible nodes and conditionals over random
/// earlier nodes, with repeated arguments.
struct Mixed {
    params: Vec<Param<i64>>,
    nodes: Vec<Node<i64>>,
}

fn mixed_sum(values: &[&i64]) -> i64 {
    values.iter().fold(1, |sum, v| (sum * 7 + **v) % 1_000)
}
fn picky(a: &i64, b: &i64) -> std::result::Result<i64, String> {
    let sum = a + b;
    if sum % 11 == 0 {
        Err(format!("rejected {sum}"))
    } else {
        Ok(sum % 1_000)
    }
}

impl ModelDefinition for Mixed {
    type Config = u64;
    fn build(builder: &mut GraphBuilder, seed: u64) -> Result<Self> {
        let random = &mut Random(seed * 7_919 + 1);
        let root = builder.root("mixed", "Mixed", "mixed")?;
        let mut params = Vec::new();
        for index in 0..8 {
            let key = format!("param_{index}");
            // Leave one value out.
            let default = (index != 5).then_some(index * 13 + seed as i64);
            params.push(builder.param(&root, &key, &key, default, ParamOptions::default())?);
        }
        let mut nodes: Vec<_> = params.iter().map(|param| param.node()).collect();
        for index in 0..60 {
            let key = format!("node_{index}");
            let node = builder.reserve(&root, &key, &key, NodeOptions::new("mixed@1"))?;
            let mut pick = || nodes[random.below(nodes.len())];
            match index % 3 {
                0 => {
                    let members = (0..4).map(|i| (i.to_string(), pick())).collect::<Vec<_>>();
                    builder.define(node, (Projection::new(members),), mixed_sum)?;
                }
                1 => builder.try_define(node, (pick(), pick()), picky)?,
                _ => {
                    let (selector, arms) = (pick(), [pick(), pick(), pick()]);
                    builder.define_conditional(node, selector, arms, |v: &i64| {
                        v.rem_euclid(3) as usize
                    })?;
                }
            }
            if index % 4 == 0 {
                builder.cutoff(node)?;
            }
            nodes.push(node);
        }
        Ok(Self { params, nodes })
    }
}

/// Everything in the evidence except runtime identities and timings.
fn observed(run: &Execution) -> BTreeMap<NodeId, String> {
    let archive = run.archive();
    let describe = |(id, r): (&NodeId, &graphwright::engine::NodeRecord)| {
        let text = format!(
            "{:?}",
            (
                r.outcome,
                &r.value,
                &r.error,
                &r.blocked_by,
                &r.actual_dependencies,
                r.selected_branch,
                r.unchanged_from.is_some(),
                r.observations.len(),
                r.source_history.len(),
                r.provenance.as_ref().map(|p| p.dependencies.len()),
            )
        );
        (id.clone(), text)
    };
    archive.records.iter().map(describe).collect()
}

#[test]
fn parallel_runs_record_what_sequential_runs_record() -> Result<()> {
    for seed in 0..60 {
        let engines = [1, 2, 7].map(|count| Engine::new().with_workers(workers(count)));
        let mut scenario = engines[0].create::<Mixed>(seed)?;
        let random = &mut Random(seed + 100);
        for step in 0..6 {
            let nodes = &scenario.model().nodes;
            let targets = (0..=random.below(5)).fold(Targets::new(), |targets, _| {
                targets.with(nodes[random.below(nodes.len())])
            });
            let mut runs = Vec::new();
            for engine in &engines {
                runs.push(observed(&engine.evaluate_with(
                    &scenario,
                    targets.clone(),
                    Default::default(),
                    Retention::All,
                )?));
            }
            assert_eq!(runs[0], runs[1], "seed {seed}, step {step}");
            assert_eq!(runs[0], runs[2], "seed {seed}, step {step}");
            let param = scenario.model().params[random.below(8)];
            let value = random.below(40) as i64;
            scenario = engines[0].edit(&scenario, |tx| tx.set(param, value))?;
        }
    }
    Ok(())
}

type Operation = fn(&i64) -> i64;

/// `width` independent nodes over one param, then their sum.
struct Fan {
    branches: Vec<Node<i64>>,
    sum: Node<i64>,
}

impl ModelDefinition for Fan {
    type Config = (usize, Operation);
    fn build(builder: &mut GraphBuilder, (width, operation): Self::Config) -> Result<Self> {
        let root = builder.root("fan", "Fan", "fan")?;
        let value = builder.param(
            &root,
            "value",
            "value",
            Some(1_i64),
            ParamOptions::default(),
        )?;
        let mut members = Vec::new();
        for index in 0..width {
            let key = format!("branch_{index}");
            let options = NodeOptions::new("branch@1");
            let node = builder.compute(&root, &key, options, (value,), operation)?;
            members.push((key, node));
        }
        let branches = members.iter().map(|(_, node)| *node).collect();
        let sum = builder.compute(
            &root,
            "sum",
            NodeOptions::new("sum@1"),
            (Projection::new(members),),
            |values: &[&i64]| values.iter().copied().sum::<i64>(),
        )?;
        Ok(Self { branches, sum })
    }
}

#[test]
fn independent_operations_overlap() -> Result<()> {
    // Each operation waits for the others, so this only finishes in parallel.
    static MEETING: Barrier = Barrier::new(3);
    let engine = Engine::new().with_workers(workers(3));
    let scenario = engine.create::<Fan>((3, |value| {
        MEETING.wait();
        *value
    }))?;
    let run = engine.evaluate(&scenario, scenario.model().sum)?;
    assert_eq!(*run.get(scenario.model().sum)?, 3);
    let again = engine.evaluate(&scenario, scenario.model().sum)?;
    assert_eq!(again.record(scenario.model().sum)?.outcome, Outcome::Reused);
    Ok(())
}

#[test]
fn a_single_available_operation_stays_on_the_calling_thread() -> Result<()> {
    static THREAD: Mutex<Option<thread::ThreadId>> = Mutex::new(None);
    let engine = Engine::new().with_workers(workers(4));
    let scenario = engine.create::<Fan>((1, |value| {
        *THREAD.lock().unwrap() = Some(thread::current().id());
        *value
    }))?;
    engine.evaluate(&scenario, scenario.model().sum)?;
    assert_eq!(*THREAD.lock().unwrap(), Some(thread::current().id()));
    Ok(())
}

#[test]
fn a_panicking_operation_unwinds_the_caller_and_leaves_the_engine_usable() -> Result<()> {
    let engine = Engine::new().with_workers(workers(4));
    let broken = engine.create::<Fan>((20, |_| panic!("broken operation")))?;
    let target = broken.model().sum;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        engine.evaluate(&broken, target).is_ok()
    }))
    .expect_err("the panic reaches the caller");
    assert_eq!(panic.downcast_ref(), Some(&"broken operation"));

    let working = engine.create::<Fan>((20, |value| *value))?;
    let run = engine.evaluate(&working, working.model().sum)?;
    assert_eq!(*run.get(working.model().sum)?, 20);
    assert_eq!(
        run.outcome(working.model().branches[3])?,
        graphwright::engine::ResultState::Unavailable
    );
    Ok(())
}
