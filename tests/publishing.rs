use graphwright::{
    Engine, Error, GraphBuilder, Publish, PublishKey, PublishedShape as Shape, PublishedValue as V,
    Result, Value,
    engine::{Outcome, Retention, Snapshot},
    module,
    publish::Segment::*,
};
use std::collections::BTreeMap;

#[derive(Publish, Value)]
struct Money(i64);

#[derive(PublishKey, Eq, PartialEq, Ord, PartialOrd)]
struct CoverageId(String);

#[derive(Publish)]
enum Terms {
    #[publish(key = "life", label = "Life insurance")]
    Life {
        #[publish]
        insured: Money,
    },
    Disability(Disability),
    Unknown,
}

#[derive(Publish)]
struct Disability {
    #[publish]
    months: u32,
}

#[derive(Publish)]
struct Flow {
    #[publish(key = "net", label = "Net cash flow")]
    amount: Money,
}

#[derive(Publish)]
struct Coverage {
    #[publish]
    terms: Terms,
    #[publish]
    cashflows: Vec<Option<Flow>>,
    _internal: Hidden,
}
struct Hidden;

#[derive(Value, Publish)]
struct Policy {
    #[publish]
    coverages: BTreeMap<CoverageId, Coverage>,
}

fn calculate(price: &i64) -> Policy {
    let coverage = |terms| Coverage {
        terms,
        cashflows: vec![
            Some(Flow {
                amount: Money(*price),
            }),
            None,
        ],
        _internal: Hidden,
    };
    Policy {
        coverages: [
            (
                CoverageId("a.b".into()),
                coverage(Terms::Life {
                    insured: Money(900),
                }),
            ),
            (
                CoverageId("b".into()),
                coverage(Terms::Disability(Disability { months: 3 })),
            ),
        ]
        .into(),
    }
}

module! {
    Member(config initial: i64) {
        pub param price: i64 = initial;
        pub node policy: Policy = calculate(price);
        pub node detail: i64 = double(price);
        publish { policy }
    }
}

fn double(n: &i64) -> i64 {
    2 * n
}

module! {
    Portfolio(config keys: Vec<String>) {
        publish { summary.amount, policies[*].policy, policies["b"].policy }
        pub module policies = for key in keys {
            key => Member(50)
        };
        pub module summary {
            publish { amount }
            pub node amount: i64 = double(policies["b"].price);
        }
        pub node other: i64 = double(summary.amount);
    }
}

#[test]
fn discovery_and_evaluation_are_local_explicit_and_ordered() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Portfolio>(vec!["b".into(), "a".into()])?;
    let graph = scenario.graph();
    let m = scenario.model();
    let b = m.policies.get("b")?;
    let a = m.policies.get("a")?;
    let amount = graph.node_id(m.summary.amount)?;
    let policy = graph.node_id(b.policy)?;
    let other = graph.node_id(m.other)?;
    assert_eq!(
        graph.published(m.module_id())?,
        &[
            amount.clone(),
            policy.clone(),
            graph.node_id(a.policy)?.clone()
        ]
    );
    assert_eq!(
        graph.published(b.module_id())?,
        std::slice::from_ref(policy)
    );
    assert!(graph.published_target(other).is_err());
    let path = [
        Field("coverages".into()),
        Each,
        Field("cashflows".into()),
        Each,
        Field("net".into()),
    ];
    let shape = graph
        .inspect_node(b.policy)?
        .published_shape
        .as_ref()
        .unwrap();
    assert_eq!(
        shape.project(&path)?,
        Shape::Collection(Box::new(Shape::Series(Box::new(Shape::Optional(
            Box::new(Money::shape())
        )))))
    );
    assert_eq!(engine.cached_entry_count()?, 0);
    let child = engine.evaluate(&scenario, b.published())?;
    assert_eq!(child.evidence().requested, std::slice::from_ref(policy));
    assert_eq!(child.record(m.summary.amount)?.outcome, Outcome::Skipped);
    let run = engine.evaluate(&scenario, scenario.published())?;
    assert_eq!(run.evidence().requested, graph.published(m.module_id())?);
    assert_eq!(run.record(m.other)?.outcome, Outcome::Skipped);
    assert_eq!(run.record(b.detail)?.outcome, Outcome::Skipped);
    assert_eq!(run.published_value(amount)?, &V::Signed(100));
    assert!(run.published_value(other).is_err());
    let p = run.published_value(policy)?;
    assert_eq!(
        p.project(&path)?,
        V::Collection(vec![
            ("a.b".into(), V::Series(vec![V::Signed(50), V::Empty])),
            ("b".into(), V::Series(vec![V::Signed(50), V::Empty])),
        ])
    );
    let terms = [
        Field("coverages".into()),
        Each,
        Field("terms".into()),
        Variant("life".into()),
        Field("insured".into()),
    ];
    assert_eq!(
        p.project(&terms)?,
        V::Collection(vec![
            ("a.b".into(), V::Signed(900)),
            ("b".into(), V::NotApplicable)
        ])
    );
    assert!(shape.project(&[Field("_internal".into())]).is_err());
    assert!(p.project(&[Field("coverages".into()), Index(0)]).is_err());
    assert!(
        p.project(&[Field("coverages".into()), Key("deleted".into())])
            .is_err()
    );
    assert_eq!(
        p.project(&[
            Field("coverages".into()),
            Key("b".into()),
            Field("terms".into()),
            Discriminant
        ])?,
        V::Text("Disability".into())
    );
    assert_eq!(
        Terms::Unknown.publish()?.project(&[Discriminant])?,
        V::Text("Unknown".into())
    );
    assert!(std::ptr::eq(p, run.published_value(policy)?));
    assert!(run.evidence().records[policy].published.is_none());
    let snapshot: Snapshot = serde_json::from_slice(&serde_json::to_vec(run.archive())?)?;
    assert_eq!(
        snapshot.graph.nodes[policy].published_shape.as_ref(),
        Some(shape)
    );
    assert_eq!(snapshot.records[policy].published.as_deref(), Some(p));
    assert!(snapshot.records[policy].value.is_none());
    assert!(snapshot.evidence_only().records[policy].published.is_none());
    let only = engine.evaluate(&scenario, graph.published_target(policy)?)?;
    assert_eq!(only.evidence().requested, std::slice::from_ref(policy));
    let unretained = engine.evaluate_with(
        &scenario,
        m.published(),
        Default::default(),
        Retention::Evidence,
    )?;
    assert!(matches!(
        unretained.published_value(policy),
        Err(Error::ResultUnavailable { .. })
    ));
    assert!(unretained.archive().records[policy].published.is_none());
    let other = engine.create::<Portfolio>(scenario.config().clone())?;
    assert!(matches!(
        engine.evaluate(&other, m.published()),
        Err(Error::ForeignHandle { .. })
    ));
    Ok(())
}

module! {
    Parent() {
        pub module child = Member(2);
        pub node visible: i64 = double(child.price);
    }
}

#[test]
fn no_implicit_promotion_or_publication_and_legacy_flags_are_ignored() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Parent>(())?;
    assert_eq!(
        scenario
            .graph()
            .published(scenario.model().child.module_id())?
            .len(),
        1
    );
    let run = engine.evaluate(&scenario, scenario.model().published())?;
    assert!(run.evidence().requested.is_empty());
    assert_eq!(
        run.record(scenario.model().visible)?.outcome,
        Outcome::Skipped
    );
    let mut legacy = serde_json::to_value(run.archive())?;
    for (_, node) in legacy["graph"]["nodes"].as_object_mut().unwrap() {
        node.as_object_mut().unwrap().remove("published_shape");
        node["output"] = true.into();
    }
    for module in legacy["graph"]["modules"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        module.as_object_mut().unwrap().remove("published");
    }
    let old: Snapshot = serde_json::from_value(legacy)?;
    assert!(old.graph.modules.values().all(|m| m.published.is_empty()));
    assert!(
        serde_json::to_value(old)?["graph"]["nodes"]
            .as_object()
            .unwrap()
            .values()
            .all(|n| n.get("output").is_none())
    );
    Ok(())
}

#[test]
fn builder_checks_ownership_and_resolves_aliases() -> Result<()> {
    let mut builder = GraphBuilder::new();
    let root = builder.root("root", "Root", "root")?;
    let alias = builder.alias::<u32>(&root, "alias", "Alias", true)?;
    builder.publish(&root, alias)?;
    let param = builder.param(&root, "param", "Param", Some(1_u32), Default::default())?;
    builder.bind(alias, param)?;
    builder.publish(&root, param)?;
    let mut other = GraphBuilder::new();
    let foreign = other.root("root", "Root", "root")?;
    let foreign_node = other.param(&foreign, "param", "Param", Some(1_u32), Default::default())?;
    assert!(builder.publish(&foreign, alias).is_err());
    assert!(builder.publish(&root, foreign_node).is_err());
    let graph = builder.compile()?;
    assert_eq!(
        graph.published(root.module_id())?,
        std::slice::from_ref(graph.node_id(param)?)
    );
    Ok(())
}

#[test]
fn saved_column_rebinds_by_stable_keys_and_validates_inactive_fields() -> Result<()> {
    use graphwright::PublishedPath;
    let engine = Engine::new();
    let scenario = engine.create::<Portfolio>(vec!["a".into(), "b".into()])?;
    let column = PublishedPath {
        node: scenario
            .graph()
            .node_id(scenario.model().policies.get("b")?.policy)?
            .clone(),
        segments: vec![
            Field("coverages".into()),
            Key("a.b".into()),
            Field("cashflows".into()),
            Index(0),
            Field("net".into()),
        ],
    };
    let saved = serde_json::to_string(&column)?;
    let next = engine.reconfigure(
        &scenario,
        |keys| {
            keys.reverse();
            Ok(())
        },
        |tx| tx.set(tx.model().policies.get("b")?.price, 88),
    )?;
    let mut column: PublishedPath = serde_json::from_str(&saved)?;
    let run = engine.evaluate(&next, column.targets(next.graph())?)?;
    assert_eq!(column.read(&run)?, V::Signed(88));
    let archive: Snapshot = serde_json::from_slice(&serde_json::to_vec(run.archive())?)?;
    assert_eq!(column.archived(&archive)?, V::Signed(88));
    assert!(column.archived(&archive.evidence_only()).is_err());
    column.segments = vec![
        Field("coverages".into()),
        Each,
        Field("terms".into()),
        Variant("missing".into()),
    ];
    assert!(column.targets(next.graph()).is_err());
    assert!(column.archived(&archive).is_err());
    Ok(())
}

#[test]
fn nested_series_keep_positions_and_collections_require_real_keys() -> Result<()> {
    use graphwright::KeyedList;
    use std::collections::HashMap;
    let history = vec![BTreeMap::from([("id", vec![2_u8, 3])]), BTreeMap::new()];
    assert_eq!(
        history.publish()?,
        V::Series(vec![
            V::Collection(vec![(
                "id".into(),
                V::Series(vec![V::Unsigned(2), V::Unsigned(3)])
            )]),
            V::Collection(vec![]),
        ])
    );
    let values = KeyedList::try_from_entries([("b", "B", 2), ("a", "A", 1)])?;
    assert_eq!(
        values.publish()?,
        V::Collection(vec![("b".into(), V::Signed(2)), ("a".into(), V::Signed(1))])
    );
    let values = HashMap::from([("b", 2), ("a", 1)]);
    assert_eq!(
        values.publish()?,
        V::Collection(vec![("a".into(), V::Signed(1)), ("b".into(), V::Signed(2))])
    );
    assert!(BTreeMap::from([("", 3)]).publish().is_err());
    assert_ne!(("AB", "C").publish_key(), ("A", "BC").publish_key());
    let series = vec![
        Terms::Life {
            insured: Money(100),
        },
        Terms::Unknown,
    ];
    assert_eq!(
        series
            .publish()?
            .project(&[Each, Variant("life".into()), Field("insured".into())])?,
        V::Series(vec![V::Signed(100), V::NotApplicable])
    );
    assert!(series.publish()?.project(&[Key("0".into())]).is_err());
    Ok(())
}

fn unavailable(_: &i64) -> Result<i64, &'static str> {
    Err("offline")
}
fn invalid_keys(_: &i64) -> BTreeMap<String, i64> {
    BTreeMap::from([(String::new(), 3)])
}

module! {
    Diagnostics() {
        param input: i64 = 10;
        try node failed: i64 = unavailable(input);
        node blocked: i64 = double(failed);
        node bad: BTreeMap<String,i64> = invalid_keys(input);
        node ready: i64 = double(input);
        publish { failed, blocked, bad, ready }
    }
}

#[test]
fn failures_and_invalid_publications_stay_local() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Diagnostics>(())?;
    let run = engine.evaluate(&scenario, scenario.published())?;
    let ids = run.graph().published(scenario.model().module_id())?;
    assert_eq!(run.published_record(&ids[0])?.outcome, Outcome::Failed);
    assert_eq!(run.published_record(&ids[1])?.outcome, Outcome::Blocked);
    assert!(run.published_value(&ids[1]).is_err());
    assert!(run.published_value(&ids[2]).is_err());
    assert_eq!(run.published_value(&ids[3])?, &V::Signed(20));
    assert!(run.archive().records[&ids[2]].publication_error.is_some());
    assert!(run.archive().records[&ids[2]].value.is_some());
    Ok(())
}

#[test]
fn all_published_includes_inner_modules_once() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Portfolio>(vec!["a".into(), "b".into()])?;
    let graph = scenario.graph().description();
    let expected: std::collections::BTreeSet<_> = graph
        .modules
        .values()
        .flat_map(|module| module.published.iter().cloned())
        .collect();
    // The root repeats results of its members.
    let listed: usize = graph.modules.values().map(|m| m.published.len()).sum();
    assert!(listed > expected.len());
    let run = engine.evaluate(&scenario, scenario.all_published())?;
    let requested = &run.evidence().requested;
    assert_eq!(requested.len(), expected.len());
    assert!(expected.iter().all(|id| requested.contains(id)));
    Ok(())
}
