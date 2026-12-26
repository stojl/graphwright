use graphwright::{Engine, Error, Graph, KeyedList, ModelDefinition, Result, Value, module};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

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

#[test]
fn manual_codecs_remain_available_to_macro_roots() -> Result<()> {
    struct Custom(u32);
    impl Value for Custom {}

    module! {
        ManualRoot() {
            pub param custom: Custom = Custom(42);
        }
    }

    let (graph, root) = Graph::build(|builder| {
        builder.register_codec::<Custom>(
            "test-manual@1",
            |value| Ok(value.0.to_string().into()),
            |encoded| {
                let value = encoded
                    .as_str()
                    .and_then(|value| value.parse().ok())
                    .ok_or_else(|| Error::State("expected an encoded quantity".into()))?;
                Ok(Custom(value))
            },
        )?;
        ManualRoot::build(builder)
    })?;
    let description = graph.inspect_node(root.custom)?;
    assert_eq!(description.schema.as_deref(), Some("test-manual@1"));
    assert_eq!(
        description.param.as_ref().unwrap().default,
        Some("42".into())
    );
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

#[test]
fn explicit_codecs_take_precedence_over_derived_ones() -> Result<()> {
    let (graph, root) = Graph::build(|builder| {
        builder.register_codec::<Quantity>(
            "test-explicit@1",
            |value| Ok(format!("{} units", value.0).into()),
            |_| Err(Error::State("not needed".into())),
        )?;
        DefaultRoot::build(builder)
    })?;
    let input = graph.inspect_node(root.input_quantity)?;
    assert_eq!(input.schema.as_deref(), Some("test-explicit@1"));
    assert_eq!(
        input.param.as_ref().unwrap().default,
        Some("2 units".into())
    );
    Ok(())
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
