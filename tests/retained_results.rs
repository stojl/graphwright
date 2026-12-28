use graphwright::{
    Engine, ExecutionContext, GraphBuilder, ModelDefinition, Node, Param, Result, Targets,
    engine::{RetainedCache, ReuseVerifier},
    graph::NodeOptions,
};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

struct Reader {
    next: AtomicU32,
    selections: AtomicU32,
}

fn engine(version: &str) -> Result<Engine> {
    let reader = Reader {
        next: AtomicU32::new(1),
        selections: AtomicU32::new(0),
    };
    Ok(Engine::with_context_and_cache_capacity(
        ExecutionContext::new().with_resource(reader, version)?,
        1,
    ))
}

#[derive(Clone, Default)]
struct Config {
    reverse: bool,
    fallback: u32,
    alternate: bool,
    retire: bool,
}

struct Plan {
    reader: Arc<Reader>,
    unrelated: Param<u32>,
    code: Param<u32>,
    preferred: Param<bool>,
    lookup: Node<u32>,
    pair: Node<u32>,
    combined: Node<u32>,
    selection: Node<u32>,
    ordered: Node<u32>,
    group: Option<Node<u32>>,
}

fn fold(a: &u32, b: &u32, c: &u32) -> u32 {
    100 * a + 10 * b + c
}

impl ModelDefinition for Plan {
    type Config = Config;

    fn build(builder: &mut GraphBuilder, config: Config) -> Result<Self> {
        let root = builder.root("plan", "Plan", "plan@1")?;
        let unrelated = builder.param(&root, "budget", "Budget", Some(100), Default::default())?;
        let code = builder.param(&root, "code", "Code", Some(2), Default::default())?;
        let preferred = builder.param(
            &root,
            "use-lookup",
            "Use lookup",
            Some(true),
            Default::default(),
        )?;
        let fallback = builder.constant(
            &root,
            "fallback",
            "Fallback",
            config.fallback,
            NodeOptions::new("fallback@1"),
        )?;
        let reader = builder.context().resource::<Reader>()?;
        let directory = reader.clone();
        let selector = reader.clone();
        let lookup = builder.reserve(
            &root,
            "lookup",
            "Lookup",
            NodeOptions::new(if config.alternate {
                "lookup@2"
            } else {
                "lookup@1"
            }),
        )?;
        builder.operation_binding(lookup, "Reader::next")?;
        builder.define(lookup, (code,), move |n: &u32| {
            n * directory.next.fetch_add(1, Ordering::SeqCst)
        })?;
        let selection = builder.reserve(
            &root,
            "selection",
            "Selection",
            NodeOptions::new("selection@1"),
        )?;
        builder.operation_binding(selection, "select")?;
        let branches = if config.reverse {
            [lookup, fallback]
        } else {
            [fallback, lookup]
        };
        builder.define_conditional(selection, preferred, branches, move |preferred| {
            selector.selections.fetch_add(1, Ordering::SeqCst);
            usize::from(*preferred)
        })?;
        let arguments = if config.reverse {
            (code, unrelated, code)
        } else {
            (code, code, unrelated)
        };
        let pair = builder.compute(&root, "pair", NodeOptions::new("fold@1"), arguments, fold)?;
        let combined = builder.compute(
            &root,
            "combined",
            NodeOptions::new("fold@1"),
            (lookup, pair, lookup),
            fold,
        )?;
        let collection = builder.collection(&root, "groups", "Groups")?;
        let mut groups = Vec::new();
        let keys = if config.reverse {
            ["b", "a"]
        } else {
            ["a", "b"]
        };
        for key in keys {
            if config.retire && key == "b" {
                continue;
            }
            let module = builder.module(&collection, key, key, "group@1")?;
            let amount = builder.param(
                &module,
                "amount",
                "Amount",
                Some(if key == "a" { 1_u32 } else { 2 }),
                Default::default(),
            )?;
            groups.push((key, amount.node()));
        }
        let groups = builder.collection_interfaces(&collection, groups)?;
        let group = if config.retire {
            None
        } else {
            Some(*groups.get("b")?)
        };
        let ordered = builder.compute(
            &root,
            "ordered",
            NodeOptions::new("fold@1"),
            (groups.project(|node| *node),),
            |values: &[&u32]| values.iter().fold(0, |sum, value| sum * 10 + *value),
        )?;
        Ok(Self {
            reader,
            unrelated,
            code,
            preferred,
            lookup,
            selection,
            pair,
            combined,
            ordered,
            group,
        })
    }
}

#[test]
fn verified_occurrence_is_authoritative_for_later_consumers_after_eviction() -> Result<()> {
    let engine = engine("directory@1")?;
    let original = engine.create::<Plan>(Config::default())?;
    let node = original.model().lookup;
    let execution = engine.evaluate_retaining(
        &original,
        Targets::new().with(node),
        &RetainedCache::new(&original),
    )?;
    let saved = execution.archive().clone();
    let old = execution.record(node)?.provenance.as_ref().unwrap();
    assert_eq!(engine.cached_entry_count()?, 1);
    let ordinary = engine.evaluate(&original, node)?;
    assert_eq!(ordinary.record(node)?.provenance.as_ref(), Some(old));
    assert!(
        ReuseVerifier::new(&original)
            .verify(&ordinary, node)?
            .is_none()
    );
    engine.clear_cache()?;
    assert_eq!(engine.cached_entry_count()?, 0);

    let candidate = engine.edit(&original, |tx| tx.set(original.model().unrelated, 110))?;
    let mut verifier = ReuseVerifier::new(&candidate);
    let verified = verifier.verify(&execution, node)?.unwrap();
    assert_eq!(
        (*verified.value, verified.scenario, verified.provenance),
        (2, candidate.id(), old)
    );
    assert!(!execution.is_for(&candidate));
    assert_eq!(&saved, execution.archive());
    // A standalone engine evaluation sees a fresh value from the same
    // external source. The interactive candidate must keep its pinned one.
    let fresh = engine.evaluate(&candidate, candidate.model().lookup)?;
    assert_eq!(fresh.get(candidate.model().lookup)?, &4);
    assert!(verifier.verify(&fresh, candidate.model().lookup)?.is_none());
    let combined = engine.evaluate_retaining(
        &candidate,
        Targets::new().with(candidate.model().combined),
        &verifier.finish(),
    )?;
    let origin = combined
        .record(candidate.model().combined)?
        .provenance
        .as_ref()
        .unwrap();
    assert_eq!(origin.dependencies[0], origin.dependencies[2]);
    assert_eq!(origin.dependencies[0].value_revision, old.value_revision);
    assert_eq!(origin.dependency_producers[0], old.execution);
    assert_eq!(combined.get(candidate.model().combined)?, &3502);
    Ok(())
}

#[test]
fn reuse_checks_structure_order_constants_operations_resources_and_conditional_arms() -> Result<()>
{
    let engine = engine("directory@1")?;
    let base = engine.create::<Plan>(Config::default())?;
    let model = base.model();
    let observed = engine.evaluate_retaining(
        &base,
        Targets::new()
            .with(model.lookup)
            .with(model.selection)
            .with(model.pair)
            .with(model.ordered)
            .with(model.group.unwrap()),
        &RetainedCache::new(&base),
    )?;

    let no_change = engine.reconfigure(&base, |_| Ok(()), |_| Ok(()))?;
    let mut verifier = ReuseVerifier::new(&no_change);
    for node in [model.lookup, model.selection, model.pair, model.ordered] {
        assert!(verifier.verify(&observed, node)?.is_some());
    }
    let rebound = no_change.model().selection;
    let selected =
        engine.evaluate_retaining(&no_change, Targets::new().with(rebound), &verifier.finish())?;
    assert_eq!(selected.get(rebound)?, observed.get(model.selection)?);
    let resource = &model.reader;
    assert_eq!(resource.selections.load(Ordering::SeqCst), 1);
    assert_eq!(resource.next.load(Ordering::SeqCst), 2);

    let inactive = engine.reconfigure(
        &base,
        |config| {
            config.fallback = 6;
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert!(
        ReuseVerifier::new(&inactive)
            .verify(&observed, model.selection)?
            .is_some()
    );
    let active = engine.edit(&base, |tx| tx.set(model.preferred, false))?;
    assert!(
        ReuseVerifier::new(&active)
            .verify(&observed, model.selection)?
            .is_none()
    );
    let captured = engine.evaluate_retaining(
        &active,
        Targets::new().with(model.selection),
        &RetainedCache::new(&active),
    )?;
    let changed = engine.reconfigure(
        &active,
        |config| {
            config.fallback = 6;
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert!(
        ReuseVerifier::new(&changed)
            .verify(&captured, model.selection)?
            .is_none()
    );
    let code = engine.edit(&base, |tx| tx.set(model.code, 7))?;
    let mut verifier = ReuseVerifier::new(&code);
    assert!(verifier.verify(&observed, model.selection)?.is_none());
    assert!(verifier.verify(&observed, model.ordered)?.is_some());

    let reordered = engine.reconfigure(
        &base,
        |config| {
            config.reverse = true;
            Ok(())
        },
        |_| Ok(()),
    )?;
    let mut verifier = ReuseVerifier::new(&reordered);
    assert!(verifier.verify(&observed, model.pair)?.is_none());
    assert!(verifier.verify(&observed, model.ordered)?.is_none());
    assert!(verifier.verify(&observed, model.selection)?.is_none());
    assert!(verifier.verify(&observed, model.group.unwrap())?.is_some());
    let pure = engine.evaluate_retaining(
        &reordered,
        Targets::new()
            .with(reordered.model().ordered)
            .with(reordered.model().pair),
        &verifier.finish(),
    )?;
    let clean = Engine::with_cache_capacity(0).evaluate(
        &reordered,
        Targets::new()
            .with(reordered.model().ordered)
            .with(reordered.model().pair),
    )?;
    assert_eq!(pure.get(reordered.model().ordered)?, &21);
    assert_eq!(pure.get(reordered.model().pair)?, &1202);
    for node in [reordered.model().ordered, reordered.model().pair] {
        assert_eq!(pure.get(node)?, clean.get(node)?);
    }
    let replaced = engine.reconfigure(
        &base,
        |config| {
            config.retire = true;
            config.alternate = true;
            Ok(())
        },
        |_| Ok(()),
    )?;
    let mut verifier = ReuseVerifier::new(&replaced);
    assert!(verifier.verify(&observed, model.group.unwrap())?.is_none());
    assert!(verifier.verify(&observed, model.lookup)?.is_none());
    let other_engine = self::engine("directory@2")?;
    let new_context = other_engine.reconfigure(&base, |_| Ok(()), |_| Ok(()))?;
    assert!(
        ReuseVerifier::new(&new_context)
            .verify(&observed, model.lookup)?
            .is_none()
    );
    let new_lineage = engine.create::<Plan>(Config::default())?;
    assert!(
        ReuseVerifier::new(&new_lineage)
            .verify(&observed, model.lookup)?
            .is_none()
    );
    Ok(())
}
