//! Independent formula and demand oracle for a keyed capacity allocation model.

use graphwright::engine::{ExecutionSettings, Outcome, ResultState, Retention};
use graphwright::graph::{NodeOptions, ParamOptions};
use graphwright::{
    Computed, Diagnostic, Engine, Error, GraphBuilder, ModelDefinition, ModuleCollection, Node,
    Param, Result, Scenario, Targets,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
struct GroupSpec {
    key: String,
    initial: i64,
}

#[derive(Clone, Debug)]
struct Config {
    groups: Vec<GroupSpec>,
    reverse_adjustment: bool,
}

struct Group {
    population: Param<i64>,
    demand: Node<i64>,
    allocation: Node<i64>,
}

struct Allocation {
    groups: ModuleCollection<Group>,
    adjustment_a: Param<i64>,
    adjustment_b: Param<i64>,
    capacity: Param<i64>,
    use_allocations: Param<bool>,
    fallback: Param<i64>,
    total: Node<i64>,
    checksum: Node<i64>,
    selected: Node<i64>,
}

fn estimate(
    population: &i64,
    adjustment: &i64,
) -> std::result::Result<Computed<i64>, &'static str> {
    if *population < 0 {
        return Err("negative population");
    }
    let mut forecast = Computed::new(population * adjustment);
    if *population < 3 {
        forecast.diagnostics.push(Diagnostic {
            code: "small-sample".into(),
            message: "population estimate is sparse".into(),
            details: None,
        });
    }
    Ok(forecast)
}

fn sum(demands: &[&i64]) -> i64 {
    demands.iter().copied().sum()
}

fn allocate(demand: &i64, total: &i64, capacity: &i64) -> i64 {
    if *total == 0 {
        0
    } else {
        demand * (*capacity).min(*total) / total
    }
}

fn checksum(demands: &[(&str, &i64)]) -> i64 {
    demands.iter().fold(0_i64, |code, (key, allocation)| {
        (code * 257 + key.bytes().map(i64::from).sum::<i64>() + *allocation) % 1_000_003
    })
}

fn check_capacity(capacity: &i64) -> Result<()> {
    if *capacity >= 0 {
        Ok(())
    } else {
        Err(Error::State("negative capacity".into()))
    }
}

impl ModelDefinition for Allocation {
    type Config = Config;

    fn build(builder: &mut GraphBuilder, config: Config) -> Result<Self> {
        builder.build_version("allocation-oracle-build");
        let root = builder.root("allocation", "Allocation", "allocation")?;
        let source = ParamOptions::default();
        let adjustment_a = builder.param(&root, "a", "a", Some(2_i64), source)?;
        let adjustment_b = builder.param(&root, "b", "b", Some(3_i64), source)?;
        let capacity = builder.param(&root, "capacity", "capacity", Some(52_i64), source)?;
        let use_allocations = builder.param(
            &root,
            "use_allocations",
            "use_allocations",
            Some(true),
            source,
        )?;
        let fallback = builder.param(&root, "fallback", "fallback", Some(83_i64), source)?;
        let total = builder.reserve(&root, "total", "total", NodeOptions::new("sum@1"))?;
        let collection = builder.collection(&root, "groups", "groups")?;
        let mut members = Vec::new();
        for (index, group) in config.groups.into_iter().enumerate() {
            let scope = builder.module(&collection, &group.key, &group.key, "group")?;
            let population = builder.param(
                &scope,
                "population",
                "population",
                Some(group.initial),
                source,
            )?;
            let adjustment = if (index % 2 == 0) ^ config.reverse_adjustment {
                adjustment_a
            } else {
                adjustment_b
            };
            let demand =
                builder.reserve(&scope, "demand", "demand", NodeOptions::new("estimate@1"))?;
            builder.try_define(demand, (population, adjustment), estimate)?;
            let allocation = builder.compute(
                &scope,
                "allocation",
                NodeOptions::new("prorate@1"),
                (demand, total, capacity),
                allocate,
            )?;
            members.push((
                group.key,
                Group {
                    population,
                    demand,
                    allocation,
                },
            ));
        }
        let groups = builder.collection_interfaces(&collection, members)?;
        builder.define(total, (groups.project(|group| group.demand),), sum)?;
        let weighted = builder.compute(
            &root,
            "checksum",
            NodeOptions::new("checksum@1"),
            (groups.project(|group| group.allocation).keyed(),),
            checksum,
        )?;
        let selected =
            builder.reserve(&root, "selected", "selected", NodeOptions::new("select@1"))?;
        builder.define_conditional(
            selected,
            use_allocations,
            [fallback.node(), weighted],
            |choice| usize::from(*choice),
        )?;
        Ok(Self {
            groups,
            adjustment_a,
            adjustment_b,
            capacity,
            use_allocations,
            fallback,
            total,
            checksum: weighted,
            selected,
        })
    }
}

#[derive(Clone, Debug)]
struct ModelState {
    config: Config,
    populations: BTreeMap<String, Option<i64>>,
    adjustments: [i64; 2],
    capacity: i64,
    use_allocations: bool,
    fallback: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
enum Expected {
    Ready(i64),
    Blocked(BTreeSet<String>),
}

impl ModelState {
    fn expect_selected(&self) -> Expected {
        if !self.use_allocations {
            return match self.fallback {
                Some(value) => Expected::Ready(value),
                None => Expected::Blocked([String::from("fallback")].into()),
            };
        }
        let mut blocked = BTreeSet::new();
        let mut demands = Vec::new();
        for (index, spec) in self.config.groups.iter().enumerate() {
            match self.populations[&spec.key] {
                Some(n) if n >= 0 => {
                    let column = (index + usize::from(self.config.reverse_adjustment)) % 2;
                    demands.push(n * self.adjustments[column]);
                }
                population => {
                    let field = if population.is_some() {
                        "demand"
                    } else {
                        "population"
                    };
                    blocked.insert(format!("{}.{}", spec.key, field));
                }
            }
        }
        if !blocked.is_empty() {
            return Expected::Blocked(blocked);
        }
        let total: i64 = demands.iter().sum();
        let available = self.capacity.min(total);
        let result =
            demands
                .iter()
                .zip(&self.config.groups)
                .fold(0, |previous, (demand, group)| {
                    let allocation = demand
                        .checked_mul(available)
                        .unwrap()
                        .checked_div(total)
                        .unwrap_or(0);
                    let name_weight: i64 = group.key.bytes().map(i64::from).sum();
                    (previous * 257 + name_weight + allocation) % 1_000_003
                });
        Expected::Ready(result)
    }
}

fn assert_observation(
    engine: &Engine,
    scenario: &Scenario<Allocation>,
    state: &ModelState,
) -> Result<()> {
    let model = scenario.model();
    let observe = |engine: &Engine| {
        engine.evaluate_with(
            scenario,
            Targets::new().with(model.selected),
            ExecutionSettings::default(),
            Retention::All,
        )
    };
    let hot = observe(engine)?;
    let cold = observe(&Engine::with_cache_capacity(0))?;
    let observed = hot.record(model.selected)?;
    let expected_branch = usize::from(state.use_allocations);
    assert_eq!(observed.selected_branch, Some(expected_branch));
    match state.expect_selected() {
        Expected::Ready(expected) => assert_eq!(*hot.get(model.selected)?, expected, "{state:?}"),
        Expected::Blocked(expected) => {
            assert_eq!(hot.outcome(model.selected)?, ResultState::Blocked);
            let paths = observed
                .blocked_by
                .iter()
                .map(|id| {
                    let node = &scenario.graph().description().nodes[id];
                    if node.module == scenario.graph().description().root {
                        node.name.clone()
                    } else {
                        format!(
                            "{}.{}",
                            scenario.graph().description().modules[&node.module].local_key,
                            node.name
                        )
                    }
                })
                .collect::<BTreeSet<_>>();
            assert_eq!(paths, expected, "{state:?}");
        }
    }
    assert_eq!(
        hot.outcome(model.checksum)? == ResultState::NotRequested,
        !state.use_allocations
    );
    assert_eq!(
        hot.outcome(model.total)? == ResultState::NotRequested,
        !state.use_allocations || state.config.groups.is_empty()
    );
    for (key, group) in model.groups.iter() {
        let record = hot.record(group.demand)?;
        let expected = match (state.use_allocations, state.populations[key]) {
            (false, _) => ResultState::NotRequested,
            (true, None) => ResultState::Blocked,
            (true, Some(n)) if n < 0 => ResultState::Failed,
            (true, Some(_)) => ResultState::Ready,
        };
        assert_eq!(hot.outcome(group.demand)?, expected);
        assert_eq!(
            record.error.as_deref(),
            (expected == ResultState::Failed).then_some("negative population")
        );
        let sparse =
            state.use_allocations && state.populations[key].is_some_and(|n| (0..3).contains(&n));
        assert_eq!(
            record.diagnostics.first().map(|d| d.code.as_str()),
            sparse.then_some("small-sample")
        );
    }
    for (id, cached) in &hot.archive().records {
        let clean = &cold.archive().records[id];
        let outcome = if cached.outcome == Outcome::Reused {
            Outcome::Evaluated
        } else {
            cached.outcome
        };
        assert_ne!(clean.outcome, Outcome::Reused);
        assert_eq!(outcome, clean.outcome, "{id}, {state:?}");
        assert_eq!(cached.value, clean.value, "{id}, {state:?}");
        assert_eq!(cached.error, clean.error, "{id}, {state:?}");
        assert_eq!(cached.blocked_by, clean.blocked_by, "{id}, {state:?}");
        assert_eq!(cached.diagnostics, clean.diagnostics, "{id}, {state:?}");
        assert_eq!(
            cached.actual_dependencies, clean.actual_dependencies,
            "{id}, {state:?}"
        );
    }
    Ok(())
}

#[test]
fn incremental_allocation_matches_a_direct_oracle_across_seeded_histories() -> Result<()> {
    let mut transitions = [0; 11];
    for mut seed in [11_u64, 1948, 19357, 407824] {
        let engine = Engine::with_cache_capacity(36);
        let config = Config {
            groups: Vec::new(),
            reverse_adjustment: false,
        };
        let base = engine.create::<Allocation>(config.clone())?;
        let expected = ModelState {
            config,
            populations: BTreeMap::new(),
            adjustments: [2, 3],
            capacity: 52,
            use_allocations: true,
            fallback: Some(83),
        };
        assert_observation(&engine, &base, &expected)?;
        let mut history = vec![(base, expected)];
        for step in 0..96 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let sample = (seed >> 32) as usize;
            let index = if step % 5 == 0 {
                sample % history.len()
            } else {
                history.len() - 1
            };
            let (base, old) = &history[index];
            let mut next = old.clone();
            let action = sample % transitions.len();
            let group = old
                .config
                .groups
                .get(sample / 11 % old.config.groups.len().max(1));
            let value = (sample / 121 % 15) as i64 - 2;
            let candidate = match action {
                0 => {
                    let key = format!("group.[{step}]/α");
                    next.config.groups.push(GroupSpec {
                        key: key.clone(),
                        initial: 4,
                    });
                    next.populations.insert(key.clone(), Some(value));
                    engine.reconfigure(
                        base,
                        |config| {
                            *config = next.config.clone();
                            Ok(())
                        },
                        |tx| tx.set(tx.model().groups.get(&key)?.population, value),
                    )?
                }
                1 if group.is_some() => {
                    let key = &group.unwrap().key;
                    next.populations.remove(key);
                    next.config.groups.retain(|group| &group.key != key);
                    engine.reconfigure(
                        base,
                        |config| {
                            *config = next.config.clone();
                            Ok(())
                        },
                        |_| Ok(()),
                    )?
                }
                2 => {
                    next.config.groups.reverse();
                    next.config.reverse_adjustment = !next.config.reverse_adjustment;
                    engine.reconfigure(
                        base,
                        |config| {
                            *config = next.config.clone();
                            Ok(())
                        },
                        |_| Ok(()),
                    )?
                }
                3 | 4 if group.is_some() => {
                    let key = &group.unwrap().key;
                    next.populations
                        .insert(key.clone(), (action == 3).then_some(value));
                    engine.edit(base, |tx| {
                        let param = tx.model().groups.get(key)?.population;
                        if action == 3 {
                            tx.set(param, value)
                        } else {
                            tx.clear(param)
                        }
                    })?
                }
                5 => {
                    next.use_allocations = !next.use_allocations;
                    engine.edit(base, |tx| {
                        tx.set(tx.model().use_allocations, next.use_allocations)
                    })?
                }
                6 => {
                    next.fallback = if next.fallback.is_some() {
                        None
                    } else {
                        Some(value)
                    };
                    engine.edit(base, |tx| {
                        let param = tx.model().fallback;
                        if let Some(value) = next.fallback {
                            tx.set(param, value)
                        } else {
                            tx.clear(param)
                        }
                    })?
                }
                7 => {
                    next.adjustments = [value.abs() + 1, value.abs() + 2];
                    engine.edit(base, |tx| {
                        tx.set(tx.model().adjustment_a, next.adjustments[0])?;
                        tx.set(tx.model().adjustment_b, next.adjustments[1])
                    })?
                }
                8 => {
                    next.capacity = value.abs();
                    engine.edit(base, |tx| tx.set(tx.model().capacity, next.capacity))?
                }
                9 => {
                    let failure = engine.reconfigure(
                        base,
                        |config| {
                            config.reverse_adjustment = !config.reverse_adjustment;
                            Ok(())
                        },
                        |tx| {
                            let capacity = tx.model().capacity;
                            tx.set(capacity, -1)?;
                            check_capacity(tx.get(capacity)?)
                        },
                    );
                    assert!(
                        matches!(failure, Err(Error::State(message)) if message == "negative capacity")
                    );
                    assert_eq!(*base.get(base.model().capacity)?, old.capacity);
                    assert_eq!(
                        base.config().reverse_adjustment,
                        old.config.reverse_adjustment
                    );
                    base.clone()
                }
                10 => {
                    engine.clear_cache()?;
                    base.clone()
                }
                _ => continue,
            };
            transitions[action] += 1;
            for (key, group) in candidate.model().groups.iter() {
                assert_eq!(
                    candidate.get(group.population).ok().copied(),
                    next.populations[key]
                );
                if let Ok(prior) = base.model().groups.get(key) {
                    let before = base.graph().node_id(prior.population)?;
                    assert_eq!(candidate.graph().node_id(group.population)?, before);
                    if matches!(action, 0..=2) {
                        assert_eq!(
                            candidate.param_version(group.population)?,
                            base.param_version(prior.population)?
                        );
                    }
                }
            }
            assert_observation(&engine, &candidate, &next)?;
            history.push((candidate, next));
        }
    }
    assert!(
        transitions.iter().all(|count| *count > 0),
        "{transitions:?}"
    );
    Ok(())
}

#[derive(Clone)]
struct DagShape(Vec<(usize, usize, bool)>);

struct RandomDag {
    sources: [Param<i64>; 3],
    nodes: Vec<Node<i64>>,
}

fn sum_scalars(a: &i64, b: &i64) -> i64 {
    a + b
}

fn quotient(a: &i64, b: &i64) -> std::result::Result<i64, &'static str> {
    a.checked_div(*b).ok_or("division by zero")
}

impl ModelDefinition for RandomDag {
    type Config = DagShape;

    fn build(builder: &mut GraphBuilder, shape: DagShape) -> Result<Self> {
        let root = builder.root("dag", "DAG", "random-dag")?;
        let sources = ["x", "y", "z"]
            .map(|key| builder.param(&root, key, key, Some(1_i64), ParamOptions::default()));
        let [x, y, z] = sources;
        let sources = [x?, y?, z?];
        let mut nodes: Vec<_> = sources.iter().map(|source| source.node()).collect();
        for (index, (a, b, divide)) in shape.0.into_iter().enumerate() {
            let key = format!("node_{index}");
            let node = builder.reserve(
                &root,
                &key,
                &key,
                NodeOptions::new(if divide { "quotient@1" } else { "sum@1" }),
            )?;
            let arguments = (nodes[a], nodes[b]);
            if divide {
                builder.try_define(node, arguments, quotient)?;
            } else {
                builder.define(node, arguments, sum_scalars)?;
            }
            nodes.push(node);
        }
        Ok(Self { sources, nodes })
    }
}

#[derive(Clone, Debug)]
enum DagValue {
    Ready(i64),
    Missing,
    Failed,
    Blocked(BTreeSet<usize>),
}

fn expected_dag(shape: &DagShape, source: [Option<i64>; 3]) -> Vec<DagValue> {
    let mut values: Vec<_> = source
        .into_iter()
        .map(|value| value.map_or(DagValue::Missing, DagValue::Ready))
        .collect();
    for &(a, b, divide) in &shape.0 {
        let next = match (&values[a], &values[b]) {
            (DagValue::Ready(_), DagValue::Ready(0)) if divide => DagValue::Failed,
            (DagValue::Ready(left), DagValue::Ready(right)) => {
                DagValue::Ready(if divide { left / right } else { left + right })
            }
            _ => {
                let mut causes = BTreeSet::new();
                for index in [a, b] {
                    match &values[index] {
                        DagValue::Missing | DagValue::Failed => {
                            causes.insert(index);
                        }
                        DagValue::Blocked(upstream) => causes.extend(upstream),
                        DagValue::Ready(_) => {}
                    }
                }
                DagValue::Blocked(causes)
            }
        };
        values.push(next);
    }
    values
}

fn random_dag_value(state: &mut u64, limit: usize) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state as usize) % limit
}

#[test]
fn incremental_matches_clean_and_direct_evaluation_across_generated_dags() -> Result<()> {
    for mut seed in [29, 101, 1009, 64007] {
        let make_shape = |seed: &mut u64| {
            DagShape(
                (3..19)
                    .map(|bound| {
                        (
                            random_dag_value(seed, bound),
                            random_dag_value(seed, bound),
                            random_dag_value(seed, 4) == 0,
                        )
                    })
                    .collect(),
            )
        };
        let engine = Engine::with_cache_capacity(28);
        let clean = Engine::with_cache_capacity(0);
        let mut shape = make_shape(&mut seed);
        let mut scenario = engine.create::<RandomDag>(shape.clone())?;
        let mut source = [Some(1); 3];
        let mut branch = None;
        for step in 0..64 {
            if step % 8 == 0 {
                branch = Some((scenario.clone(), source, shape.clone()));
            }
            if step % 8 == 4 {
                (scenario, source, shape) = branch.take().unwrap();
            }
            if step % 5 == 0 {
                shape = make_shape(&mut seed);
                scenario = engine.reconfigure(
                    &scenario,
                    |config| {
                        *config = shape.clone();
                        Ok(())
                    },
                    |_| Ok(()),
                )?;
            } else if step % 7 == 0 {
                let index = 3 + random_dag_value(&mut seed, shape.0.len());
                scenario = engine.edit(&scenario, |tx| tx.invalidate(tx.model().nodes[index]))?;
            } else {
                let index = random_dag_value(&mut seed, 3);
                let value = random_dag_value(&mut seed, 7) as i64;
                source[index] = (value != 6).then_some(value);
                scenario = engine.edit(&scenario, |tx| {
                    let handle = tx.model().sources[index];
                    if let Some(value) = source[index] {
                        tx.set(handle, value)
                    } else {
                        tx.clear(handle)
                    }
                })?;
            }
            let warm = engine.run_all(&scenario)?;
            let fresh = clean.run_all(&scenario)?;
            assert_eq!(fresh.archive().count(Outcome::Reused), 0);
            let graph = scenario.graph();
            let nodes = &scenario.model().nodes;
            for (index, expected) in expected_dag(&shape, source).into_iter().enumerate() {
                let handle = nodes[index];
                let record = warm.record(handle)?;
                let cold = fresh.record(handle)?;
                assert_eq!(record.error, cold.error);
                assert_eq!(record.blocked_by, cold.blocked_by);
                assert_eq!(record.value, cold.value);
                match expected {
                    DagValue::Ready(value) => {
                        assert_eq!((*warm.get(handle)?, *fresh.get(handle)?), (value, value))
                    }
                    DagValue::Missing => assert_eq!(
                        (record.outcome, cold.outcome),
                        (Outcome::MissingParam, Outcome::MissingParam)
                    ),
                    DagValue::Failed => assert_eq!(
                        (record.outcome, cold.outcome),
                        (Outcome::Failed, Outcome::Failed)
                    ),
                    DagValue::Blocked(roots) => {
                        let roots: BTreeSet<_> = roots
                            .into_iter()
                            .map(|root| graph.node_id(nodes[root]).unwrap().clone())
                            .collect();
                        assert_eq!(record.outcome, Outcome::Blocked);
                        assert_eq!(roots, record.blocked_by.iter().cloned().collect());
                    }
                }
            }
        }
    }
    Ok(())
}
