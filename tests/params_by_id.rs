//! Reading and editing parameters by identity, without their Rust types.
use graphwright::{Codec, Engine, Error, NodeId, Result, Scenario, Value, module};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Value)]
#[serde(try_from = "f64")]
#[graph(schema = "test-rate@1")]
struct Rate(f64);

impl TryFrom<f64> for Rate {
    type Error = &'static str;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        let valid = (0.0..=0.25).contains(&value);
        valid
            .then_some(Self(value))
            .ok_or("rate must be between 0% and 25%")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Value)]
#[graph(schema = "test-cover@1")]
enum Cover {
    Life { insured: f64 },
    Pension { contribution: f64 },
}

/// What a user entered over loaded defaults. A new `a` forgets `b`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Value)]
#[graph(schema = "test-entered@1")]
struct Entered {
    #[serde(skip_serializing_if = "Option::is_none")]
    a: Option<f64>,
    b: Option<f64>,
}

module! {
    Model() {
        pub param rate: Rate = Rate(0.05);
        pub param shock: Rate;
        pub param interest: f64 = 0.03;
        pub param limit: Option<f64> = None;
        pub param covers: BTreeMap<String, Cover> = BTreeMap::new();
        pub param tags: BTreeSet<String> = BTreeSet::new();
        pub param entered: Entered = Entered::default();
        param hidden: u32 = 1;
        pub node doubled: f64 = double(rate);
    }
}

fn double(rate: &Rate) -> f64 {
    rate.0 * 2.0
}

fn id(scenario: &Scenario<Model>, path: &str) -> NodeId {
    scenario.graph().description().find(path).unwrap().clone()
}

fn set(base: &Scenario<Model>, path: &str, value: Json) -> Result<Scenario<Model>> {
    Engine::new().edit(base, |tx| tx.set_json(&id(base, path), &value))
}

fn refused(base: &Scenario<Model>, path: &str, value: Json) -> String {
    set(base, path, value).err().expect("refused").to_string()
}

fn model() -> Scenario<Model> {
    Engine::new().create(()).unwrap()
}

#[test]
fn a_param_set_by_id_behaves_like_a_typed_one() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Model>(())?;
    let rate = id(&base, "rate");
    assert_eq!(base.get_json(&rate)?, Some(json!(0.05)));

    let edited = engine.edit(&base, |tx| {
        tx.set_json(&rate, &json!(0.04))?;
        assert_eq!(tx.get_json(&rate)?, Some(json!(0.04)));
        Ok(())
    })?;
    assert_eq!(edited.get(edited.model().rate)?, &Rate(0.04));
    assert_eq!(base.get(base.model().rate)?, &Rate(0.05));
    let doubled = edited.model().doubled;
    assert_eq!(engine.evaluate(&edited, doubled)?.get(doubled)?, &0.08);

    let restored = engine.restore::<Model>(&engine.save(&edited)?)?;
    assert_eq!(restored.get_json(&rate)?, Some(json!(0.04)));
    let reset = engine.edit(&edited, |tx| tx.reset_id(&rate))?;
    assert_eq!(reset.get_json(&rate)?, Some(json!(0.05)));
    Ok(())
}

#[test]
fn a_missing_param_differs_from_an_empty_option() -> Result<()> {
    let base = model();
    assert_eq!(base.get_json(&id(&base, "shock"))?, None);
    assert_eq!(base.get_json(&id(&base, "limit"))?, Some(Json::Null));

    let shocked = set(&base, "shock", json!(0.01))?;
    let shock = id(&base, "shock");
    let cleared = Engine::new().edit(&shocked, |tx| tx.clear_id(&shock))?;
    assert_eq!(cleared.get_json(&shock)?, None);
    let error = Engine::new().edit(&shocked, |tx| tx.reset_id(&shock)).err();
    assert!(matches!(error, Some(Error::MissingDefault { path }) if path == "shock"));
    Ok(())
}

#[test]
fn only_params_can_be_read_or_changed() {
    let base = model();
    let doubled = id(&base, "doubled");
    let read_only =
        |error| matches!(error, Some(Error::ReadOnlyHandle { path }) if path == "doubled");
    assert!(read_only(base.get_json(&doubled).err()));
    assert!(read_only(set(&base, "doubled", json!(1.0)).err()));
    let engine = Engine::new();
    assert!(read_only(
        engine.edit(&base, |tx| tx.clear_id(&doubled)).err()
    ));
    assert!(read_only(
        engine.edit(&base, |tx| tx.reset_id(&doubled)).err()
    ));

    let unknown: NodeId = serde_json::from_value(json!("/m5:Other/n1:x")).unwrap();
    assert!(base.get_json(&unknown).is_err());
}

#[test]
fn a_private_param_is_reachable_and_marked() -> Result<()> {
    let base = model();
    let hidden = id(&base, "hidden");
    assert!(!base.graph().description().nodes[&hidden].public);
    assert_eq!(
        set(&base, "hidden", json!(2))?.get_json(&hidden)?,
        Some(json!(2))
    );
    Ok(())
}

#[test]
fn errors_name_the_param_and_keep_the_message_of_its_type() {
    let base = model();
    assert_eq!(
        refused(&base, "rate", json!(0.4)),
        "rate: rate must be between 0% and 25%"
    );
    let error = refused(
        &base,
        "covers",
        json!([["income", { "Lif": { "insured": 1 } }]]),
    );
    assert!(error.contains("expected `Life` or `Pension`"), "{error}");
}

#[test]
fn text_is_not_read_as_the_bits_of_a_number() -> Result<()> {
    let base = model();
    for text in ["10", "3", "abc", "0.04", ""] {
        let error = refused(&base, "interest", json!(text));
        assert_eq!(error, format!("interest: expected a number, not {text:?}"));
    }
    // Saved models still hold these.
    let codec = f64::codec().unwrap();
    for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
        let decoded = codec.decode(&codec.encode(&value)?)?;
        assert_eq!(decoded.to_bits(), value.to_bits());
    }
    let codec: Codec<f32> = f32::codec().unwrap();
    assert!(codec.decode(&json!("10")).is_err());
    assert_eq!(codec.decode(&codec.encode(&f32::INFINITY)?)?, f32::INFINITY);
    Ok(())
}

#[test]
fn a_field_that_the_type_ignores_is_refused() -> Result<()> {
    let base = model();
    let life = json!([["income", { "Life": { "insured": 1, "benefit": 3 } }]]);
    assert_eq!(
        refused(&base, "covers", life),
        "covers: unknown field [0][1].Life.benefit"
    );
    assert_eq!(
        refused(&base, "entered", json!({ "aa": 7 })),
        "entered: unknown field .aa"
    );

    // Order is not significant in a map or a set, and an omitted null is no loss.
    let covers = json!([
        ["retirement", { "Pension": { "contribution": 4000 } }],
        ["family", { "Life": { "insured": 500000 } }],
    ]);
    assert!(set(&base, "covers", covers).is_ok());
    assert!(set(&base, "tags", json!(["b", "a"])).is_ok());
    assert!(set(&base, "entered", json!({ "a": null, "b": 1 })).is_ok());

    let misspelled = json!([
        ["retirement", { "Pension": { "contribution": 4000 } }],
        ["family", { "Life": { "insured": 500000, "insurd": 1 } }],
    ]);
    assert!(refused(&base, "covers", misspelled).contains("unknown field [1]"));
    Ok(())
}

#[test]
fn an_input_that_is_left_out_is_not_entered() -> Result<()> {
    let base = set(&model(), "entered", json!({ "b": 90 }))?;
    let next = set(&base, "entered", json!({ "a": 7 }))?;
    let entered = next.get(next.model().entered)?;
    assert_eq!(
        entered,
        &Entered {
            a: Some(7.0),
            b: None
        }
    );
    Ok(())
}

#[test]
fn one_failed_edit_leaves_the_scenario_unchanged() {
    let base = model();
    let (rate, shock) = (id(&base, "rate"), id(&base, "shock"));
    let result = Engine::new().edit(&base, |tx| {
        tx.set_json(&rate, &json!(0.04))?;
        tx.set_json(&shock, &json!(4))
    });
    assert!(result.is_err());
    assert_eq!(base.get_json(&rate).unwrap(), Some(json!(0.05)));
}
