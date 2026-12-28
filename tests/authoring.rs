use graphwright::{
    Codec, Engine, Error, GraphBuilder, KeyedList, ModelDefinition, Result, Value, module,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, PartialEq, Serialize, Deserialize, Value)]
#[graph(schema = "test-quantity@1")]
struct Quantity(u32);

#[derive(Serialize, Deserialize, Value)]
#[graph(schema = "test-quantity@1")]
struct OtherQuantity(u32);

module! {
    DefaultRoot() {
        /// Source quantity in the model.
        pub param input_quantity @ "input": Quantity = Quantity(2);
        /// A copy of the input.
        #[graph(label = "Calculated quantity")]
        pub node output_quantity: u32 = quantity(input_quantity);
    }
}

module! {
    #[graph(config_schema = "test-configuration@2", model_schema_version = 2)]
    ConfiguredRoot(config initial: u32) {
        pub param input_quantity: Quantity = Quantity(initial);
    }
}

module! {
    CollidingRoot() {
        param quantity: Quantity = Quantity(1);
        param other: OtherQuantity = OtherQuantity(1);
    }
}

fn quantity(value: &Quantity) -> u32 {
    value.0
}

#[test]
fn derived_schemas_and_metadata_for_both_macro_root_shapes() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<DefaultRoot>(())?;
    let graph = scenario.graph();
    let input = graph.inspect_node(scenario.model().input_quantity)?;
    assert_eq!(input.local_key, "input");
    let input = input.param.as_ref().unwrap();
    assert_eq!(input.label, "Input quantity");
    assert_eq!(input.description, "Source quantity in the model.");
    let output = graph.inspect_node(scenario.model().output_quantity)?;
    assert_eq!(output.label, "Calculated quantity");
    assert_eq!(output.description, "A copy of the input.");
    let saved = engine.save(&scenario)?;
    assert_eq!(saved.params[0].schema, "test-quantity@1");
    let restored = engine.restore::<DefaultRoot>(&saved)?;
    assert_eq!(restored.get(restored.model().input_quantity)?, &Quantity(2));

    let configured = engine.create::<ConfiguredRoot>(18)?;
    let saved = engine.save(&configured)?;
    assert_eq!(saved.configuration_schema, ConfiguredRoot::CONFIG_SCHEMA);
    assert_eq!(saved.model_schema_version, 2);
    let restored = engine.restore::<ConfiguredRoot>(&saved)?;
    assert_eq!(
        restored.get(restored.model().input_quantity)?,
        &Quantity(18)
    );
    assert!(
        matches!(engine.create::<CollidingRoot>(()), Err(Error::Build(message)) if message.contains("test-quantity@1"))
    );
    Ok(())
}

/// Encoded as text rather than with Serde.
struct Custom(u32);

impl Value for Custom {
    fn codec() -> Option<Codec<Self>> {
        Some(Codec::new(
            "test-manual@1",
            |value: &Self| Ok(value.0.to_string().into()),
            |json| {
                json.as_str()
                    .and_then(|value| value.parse().ok())
                    .map(Self)
                    .ok_or_else(|| Error::State("expected an encoded quantity".into()))
            },
        ))
    }
}

#[test]
fn types_can_supply_their_own_codec() -> Result<()> {
    module! {
        ManualRoot() {
            pub param custom: Custom = Custom(42);
        }
    }

    let engine = Engine::new();
    let scenario = engine.create::<ManualRoot>(())?;
    let custom = scenario.model().custom;
    let description = scenario.graph().inspect_node(custom)?;
    assert_eq!(description.schema.as_deref(), Some("test-manual@1"));
    assert_eq!(
        description.param.as_ref().unwrap().default,
        Some("42".into())
    );
    let scenario = engine.edit(&scenario, |tx| tx.set(custom, Custom(43)))?;
    let restored = engine.restore::<ManualRoot>(&engine.save(&scenario)?)?;
    assert_eq!(restored.get(restored.model().custom)?.0, 43);
    Ok(())
}

#[test]
fn params_without_a_schema_are_rejected_when_the_model_is_created() -> Result<()> {
    #[derive(Value)]
    struct Opaque;

    module! {
        OpaqueParam() {
            pub param quantity: u32 = 1;
            pub param opaque: Vec<Opaque> = vec![];
        }
    }
    module! {
        OpaqueNode() {
            param quantity: u32 = 1;
            pub node opaque: Opaque = opaque(quantity);
        }
    }
    fn opaque(_: &u32) -> Opaque {
        Opaque
    }

    let engine = Engine::new();
    let Err(Error::Build(message)) = engine.create::<OpaqueParam>(()) else {
        panic!("accepted a param that cannot be saved");
    };
    assert!(message.contains("param opaque"), "{message}");
    assert!(message.contains("Opaque>"), "{message}");

    let scenario = engine.create::<OpaqueNode>(())?;
    engine.evaluate(&scenario, scenario.model().opaque)?;
    engine.restore::<OpaqueNode>(&engine.save(&scenario)?)?;
    Ok(())
}

module! {
    Containers() {
        pub param list: Vec<Quantity> = vec![Quantity(1), Quantity(2)];
        pub param absent: Option<Quantity> = None;
        pub param nested: Option<Vec<Quantity>> = Some(vec![Quantity(3)]);
        pub param shared: Arc<Quantity> = Arc::new(Quantity(4));
    }
}

#[test]
fn containers_of_derived_values_round_trip_without_registration() -> Result<()> {
    let engine = Engine::new();
    let initial = engine.create::<Containers>(())?;
    let edited = engine.edit(&initial, |tx| {
        let model = initial.model();
        tx.set(model.absent, Some(Quantity(5)))?;
        tx.set(model.list, vec![])
    })?;
    let saved = serde_json::to_vec(&engine.save(&edited)?)?;
    let restored = Engine::new().restore::<Containers>(&serde_json::from_slice(&saved)?)?;
    let model = restored.model();
    assert_eq!(restored.get(model.list)?, &[]);
    assert_eq!(restored.get(model.absent)?, &Some(Quantity(5)));
    assert_eq!(restored.get(model.nested)?, &Some(vec![Quantity(3)]));
    assert_eq!(**restored.get(model.shared)?, Quantity(4));

    let graph = restored.graph();
    let mut schemas = std::collections::BTreeSet::new();
    schemas.insert(graph.inspect_node(model.list)?.schema.clone().unwrap());
    schemas.insert(graph.inspect_node(model.absent)?.schema.clone().unwrap());
    schemas.insert(graph.inspect_node(model.nested)?.schema.clone().unwrap());
    schemas.insert(graph.inspect_node(model.shared)?.schema.clone().unwrap());
    assert_eq!(schemas.len(), 4);
    assert!(
        schemas
            .iter()
            .all(|schema| schema.contains("test-quantity@1"))
    );
    Ok(())
}

fn round_trip<T: Value + PartialEq + std::fmt::Debug>(value: T, schema: &str, json: Json) {
    let codec = T::codec().expect("persistent contents");
    assert_eq!(codec.schema(), schema);
    assert_eq!(codec.encode(&value).unwrap(), json);
    assert_eq!(codec.decode(&json).unwrap(), value);
}

#[test]
fn every_container_is_persistent_when_its_contents_are() {
    let q = "test-quantity@1";
    round_trip(
        [Quantity(1), Quantity(2)],
        &format!("array<{q};2>"),
        json!([1, 2]),
    );
    round_trip(
        Arc::<[Quantity]>::from(vec![Quantity(1)]),
        &format!("slice<{q}>"),
        json!([1]),
    );
    round_trip(
        (Quantity(1), true),
        &format!("tuple<{q},bool@1>"),
        json!([1, true]),
    );
    round_trip(
        (1_u8, Quantity(2), "x".to_owned()),
        &format!("tuple<u8@1,{q},string@1>"),
        json!([1, 2, "x"]),
    );
    round_trip(BTreeSet::from([2_u8, 1]), "set<u8@1>", json!([1, 2]));
    round_trip(
        BTreeMap::from([((1_u8, 2_u8), Quantity(3))]),
        &format!("map<tuple<u8@1,u8@1>,{q}>"),
        json!([[[1, 2], 3]]),
    );
    let schema = format!("result<{q},string@1>");
    round_trip::<Result<_, String>>(Ok(Quantity(1)), &schema, json!({ "ok": 1 }));
    round_trip::<Result<Quantity, _>>(Err("no".to_owned()), &schema, json!({ "err": "no" }));

    assert!(<[u8; 2]>::codec().unwrap().decode(&json!([1])).is_err());
    assert!(
        <(u8, u8)>::codec()
            .unwrap()
            .decode(&json!([1, 2, 3]))
            .is_err()
    );
    assert!(
        BTreeSet::<u8>::codec()
            .unwrap()
            .decode(&json!([1, 1]))
            .is_err()
    );
    let map = BTreeMap::<u8, u8>::codec().unwrap();
    assert!(map.decode(&json!([[1, 1], [1, 2]])).is_err());
    assert!(Vec::<&'static str>::codec().is_none());
}

/// The schema arrives through an outer macro's literal fragment.
macro_rules! generated {
    ($name:ident, $schema:literal) => {
        #[derive(Serialize, Deserialize, Value)]
        #[graph(schema = $schema)]
        struct $name(u32);
    };
}
generated!(Generated, "test-generated@1");

#[test]
fn schemas_can_be_forwarded_through_another_macro() -> Result<()> {
    module! {
        GeneratedRoot() {
            pub param value: Generated = Generated(1);
        }
    }
    let scenario = Engine::new().create::<GeneratedRoot>(())?;
    let node = scenario.graph().inspect_node(scenario.model().value)?;
    assert_eq!(node.schema.as_deref(), Some("test-generated@1"));
    Ok(())
}

module! {
    Member(config initial: u32) {
        pub param value: u32 = initial;
    }
}

module! {
    Members(config list: KeyedList<u32>) {
        pub module members = for entry in list {
            entry.collection_key() => Member(entry.into_value())
        };
    }
}

#[test]
fn structural_interfaces_bind_by_key_and_iterate_in_declaration_order() -> Result<()> {
    let mut builder = GraphBuilder::new();
    let root = builder.root("root", "Root", "root@1")?;
    let members = builder.collection(&root, "members", "Members")?;
    let b = builder.module(&members, "b", "First", "member@1")?;
    let a = builder.module(&members, "a", "Second", "member@1")?;
    let first = builder.param(&b, "value", "Value", Some(1_u32), Default::default())?;
    let second = builder.param(&a, "value", "Value", Some(2_u32), Default::default())?;
    let typed = builder.collection_interfaces(&members, [("a", second), ("b", first)])?;
    let graph = builder.compile()?;

    assert_eq!(graph.node_id(*typed.get("b")?)?, graph.node_id(first)?);
    assert!(typed.get("First").is_err());
    assert!(typed.get("0").is_err());
    let entries: Vec<_> = typed.entries(&graph)?.collect();
    assert_eq!([entries[0].key(), entries[1].key()], ["b", "a"]);
    for entry in entries {
        assert_eq!(
            &graph.inspect_node(*entry.module())?.module,
            entry.module_id()
        );
    }
    let projection = typed.project(|param| param.node());
    let projected = projection
        .iter()
        .map(|(key, node)| Ok((key, graph.node_id(node)?)))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(
        projected,
        [("b", graph.node_id(first)?), ("a", graph.node_id(second)?)]
    );
    Ok(())
}

#[test]
fn structural_interfaces_require_exactly_one_per_declared_key() -> Result<()> {
    let mut builder = GraphBuilder::new();
    let root = builder.root("root", "Root", "root@1")?;
    let members = builder.collection(&root, "members", "Members")?;
    builder.module(&members, "a", "First", "member@1")?;
    builder.module(&members, "b", "Second", "member@1")?;
    for (keys, issue, key) in [
        (vec!["a", "a"], "duplicate", "a"),
        (vec!["a", "Second"], "unknown", "Second"),
        (vec!["b"], "missing", "a"),
    ] {
        let interfaces = keys.into_iter().map(|key| (key, ()));
        let err = builder
            .collection_interfaces(&members, interfaces)
            .unwrap_err();
        assert!(matches!(err, Error::Build(ref message)
            if message.contains(issue) && message.contains(&format!("{key:?}"))));
    }
    Ok(())
}

#[test]
fn structural_identity_survives_reordering_renaming_and_restore() -> Result<()> {
    let engine = Engine::new();
    let list = KeyedList::try_from_entries([("a", "One", 1), ("b", "Two", 2)])?;
    let initial = engine.create::<Members>(list)?;
    let a = initial.model().members.get("a")?;
    let edited = engine.edit(&initial, |tx| tx.set(a.value, 42))?;
    let moved = engine.reconfigure(
        &edited,
        |list| {
            list.move_by("a", 1)?;
            list.rename("a", "Moved")
        },
        |_| Ok(()),
    )?;
    let restored = engine.restore::<Members>(&engine.save(&moved)?)?;
    let entry = restored
        .model()
        .members
        .entry(restored.graph(), "a")?
        .unwrap();
    assert_eq!((entry.position(), entry.name()), (1, "Moved"));
    assert_eq!(entry.module_id(), a.module_id());
    assert_eq!(restored.get(entry.module().value)?, &42);
    assert_eq!(restored.get(restored.model().members.get("b")?.value)?, &2);
    Ok(())
}

#[test]
fn keyed_configuration_round_trips_order_and_exposes_captured_metadata() -> Result<()> {
    assert!(KeyedList::try_from_entries([("a", "One", 1), ("a", "Two", 2)]).is_err());
    let duplicate = r#"[{"key":"a","name":"One","value":1},{"key":"a","name":"Two","value":2}]"#;
    assert!(serde_json::from_str::<KeyedList<u32>>(duplicate).is_err());
    let mut list = KeyedList::try_from_entries([("a", "One", 1), ("b", "Two", 2)])?;
    assert!(list.move_by("a", -1).is_err());
    assert!(list.move_by("b", isize::MAX).is_err());
    assert!(list.remove("missing").is_err());
    assert!(list.rename("a", "").is_err());
    let inserted = list.add("Three", 3)?;
    list.move_by(&inserted, -2)?;
    assert_eq!(list.get(&inserted)?, &3);
    list.rename("a", "Renamed")?;
    let round_trip = serde_json::from_value(serde_json::to_value(list)?)?;
    let engine = Engine::new();
    let scenario = engine.create::<Members>(round_trip)?;
    let collection = &scenario.model().members;
    let entries: Vec<_> = collection.entries(scenario.graph())?.collect();
    assert_eq!(
        (entries[0].key(), entries[0].name()),
        (inserted.as_str(), "Three")
    );
    assert_eq!(
        (entries[1].key(), entries[1].name(), entries[1].position()),
        ("a", "Renamed", 1)
    );
    assert_eq!(entries[1].module_id(), entries[1].module().module_id());
    assert_eq!(scenario.get(entries[1].module().value)?, &1);
    let found = collection.entry(scenario.graph(), "a")?.unwrap();
    assert_eq!(
        (
            found.key(),
            found.name(),
            found.position(),
            found.module_id()
        ),
        ("a", "Renamed", 1, entries[1].module_id())
    );
    assert!(std::ptr::eq(found.module(), entries[1].module()));
    assert!(collection.entry(scenario.graph(), "missing")?.is_none());
    let foreign = engine.create::<Members>(scenario.config().clone())?;
    assert!(matches!(
        collection.entries(foreign.graph()),
        Err(Error::ForeignHandle { .. })
    ));
    assert!(matches!(
        collection.entry(foreign.graph(), "a"),
        Err(Error::ForeignHandle { .. })
    ));
    Ok(())
}
