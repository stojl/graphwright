use graphwright::{
    Engine, GraphBuilder, ModelDefinition, Node, Param, Result, Value,
    graph::{NodeOptions, ParamOptions},
    persistence::{
        MigrationRegistry, ParamRecord, ParamRecordState, ScenarioArtifact, read_json, write_json,
        write_json_atomic,
    },
};

struct OldAccount {
    balance: Param<i64>,
    note: Param<String>,
}

impl ModelDefinition for OldAccount {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        builder.build_version("accounts@1");
        let account = builder.root("account", "Account", "account")?;
        Ok(Self {
            balance: builder.param(
                &account,
                "balance",
                "balance",
                Some(5),
                ParamOptions::default(),
            )?,
            note: builder.param(&account, "note", "note", None, ParamOptions::default())?,
        })
    }
}

struct Account {
    balance: Param<i64>,
    tax: Param<i64>,
    unused: Param<i64>,
    net: Node<i64>,
}

impl ModelDefinition for Account {
    type Config = ();
    const SCHEMA_VERSION: u32 = 3;

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        builder.build_version("accounts@3");
        let account = builder.root("account", "Account", "account")?;
        let balance = builder.param(
            &account,
            "balance",
            "principal",
            Some(500),
            ParamOptions::default(),
        )?;
        let tax = builder.param(&account, "tax", "tax", Some(2), ParamOptions::default())?;
        let unused = builder.param(&account, "unused", "unused", None, ParamOptions::default())?;
        let net = builder.compute(
            &account,
            "net",
            NodeOptions::new("after-tax@1"),
            (balance, tax),
            |balance, tax| balance - tax,
        )?;
        Ok(Self {
            balance,
            tax,
            unused,
            net,
        })
    }
}

#[test]
fn configured_manifest_matches_reviewed_fixture() -> Result<()> {
    let scenario = Engine::new().create::<Account>(())?;
    let expected = serde_json::from_str(include_str!("fixtures/account-v3-manifest.json"))?;
    assert_eq!(scenario.manifest(), expected);
    Ok(())
}

#[test]
fn format_one_import_extracts_state_and_identities_from_a_full_inventory() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Account>(())?;
    let saved = engine.save(&scenario)?;
    let mut legacy = serde_json::to_value(&saved)?;
    let fields = legacy.as_object_mut().unwrap();
    let params = fields.remove("params").unwrap();
    fields.remove("entries");
    fields.remove("param_migration_history");
    fields.insert("inputs".into(), params);
    fields.insert("format_version".into(), 1.into());
    fields.insert(
        "saved_scenario".into(),
        serde_json::to_value(scenario.id())?,
    );
    fields.insert(
        "external_artifacts".into(),
        serde_json::json!({"retired_reference": {}}),
    );
    fields.insert(
        "source_history".into(),
        serde_json::json!({"retired_history": []}),
    );
    let mut topology = serde_json::to_value(scenario.graph().description())?;
    for node in topology["nodes"].as_object_mut().unwrap().values_mut() {
        let fields = node.as_object_mut().unwrap();
        let param = fields.remove("param").unwrap();
        fields.insert("input".into(), param);
    }
    fields.insert("topology".into(), topology);
    let imported = ScenarioArtifact::import_v1(serde_json::to_vec(&legacy)?.as_slice())?;
    let mut expected = serde_json::to_value(&saved)?;
    expected
        .as_object_mut()
        .unwrap()
        .remove("param_migration_history");
    assert_eq!(serde_json::to_value(&imported)?, expected);
    let restored = engine.restore::<Account>(&imported)?;
    assert_eq!(restored.get(restored.model().balance)?, &500);
    assert!(restored.get(restored.model().unused).is_err());
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "i64", into = "i64")]
struct Balance<const SCALE: i64>(i64);

impl<const SCALE: i64> Value for Balance<SCALE> {}

impl<const SCALE: i64> TryFrom<i64> for Balance<SCALE> {
    type Error = &'static str;

    fn try_from(value: i64) -> std::result::Result<Self, Self::Error> {
        (value >= 0)
            .then_some(Self(value))
            .ok_or("balance cannot be negative")
    }
}

impl<const SCALE: i64> From<Balance<SCALE>> for i64 {
    fn from(balance: Balance<SCALE>) -> Self {
        balance.0
    }
}

impl Balance<1> {
    fn to_cents(self) -> Result<Balance<100>> {
        let amount = self.0.checked_mul(100).ok_or_else(|| {
            graphwright::Error::State("balance exceeds the cent representation".into())
        })?;
        Balance::try_from(amount).map_err(|error| graphwright::Error::State(error.into()))
    }
}

struct MemberAccounts<const VERSION: u32, const SCALE: i64> {
    left: Param<Balance<SCALE>>,
    right: Param<Balance<SCALE>>,
}

impl<const VERSION: u32, const SCALE: i64> ModelDefinition for MemberAccounts<VERSION, SCALE> {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        let schema = if SCALE == 1 {
            "balance-in-dollars@1"
        } else {
            "balance-in-cents@1"
        };
        builder.register::<Balance<SCALE>>(schema)?;
        let root = builder.root("members", "Members", "member-accounts")?;
        let group = builder.collection(&root, "accounts", "accounts")?;
        let declare = |builder: &mut GraphBuilder, id, amount| {
            let account = builder.module(&group, id, id, "account-template")?;
            builder.module_schema_version(&account, VERSION)?;
            builder.param(
                &account,
                "amount",
                "amount",
                Some(Balance::<SCALE>::try_from(amount).expect("valid default balance")),
                ParamOptions::default(),
            )
        };
        Ok(Self {
            left: declare(builder, "a", 16)?,
            right: declare(builder, "b", 9)?,
        })
    }
}

type DollarAccounts = MemberAccounts<1, 1>;
type CentAccounts = MemberAccounts<2, 100>;

#[test]
fn module_migrations_run_per_instance_and_preserve_lineage() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<DollarAccounts>(())?;
    let updated = engine.edit(&original, |tx| {
        tx.set(tx.model().left, Balance::try_from(22).unwrap())
    })?;
    let saved = engine.save(&updated)?;
    assert!(engine.restore::<CentAccounts>(&saved).is_err());
    assert!(
        engine
            .upgrade::<CentAccounts>(&saved, &MigrationRegistry::default())
            .is_err()
    );
    let mut registry = MigrationRegistry::default();
    registry.register_module("account-template", 1, 2, |local| {
        let id = local
            .candidate()
            .description()
            .nodes
            .iter()
            .find_map(|(id, node)| {
                (node.module == *local.module_id() && node.local_key == "amount")
                    .then_some(id.clone())
            })
            .ok_or_else(|| graphwright::Error::State("missing candidate amount".into()))?;
        let mut record = local
            .param(&id)?
            .cloned()
            .ok_or_else(|| graphwright::Error::State("missing saved amount".into()))?;
        assert_eq!(record.schema, "balance-in-dollars@1");
        if let ParamRecordState::Present(value) = record.state {
            let dollars: Balance<1> = serde_json::from_value(value)?;
            record.state = ParamRecordState::Present(serde_json::to_value(dollars.to_cents()?)?);
        }
        record.schema = "balance-in-cents@1".into();
        local.replace(record)
    })?;
    let upgraded = engine.upgrade::<CentAccounts>(&saved, &registry)?;
    assert_eq!(upgraded.report.module_steps.len(), 2);
    assert_eq!(
        upgraded.scenario.module_migrations,
        upgraded.report.module_steps
    );
    let candidate = engine.restore::<CentAccounts>(&upgraded.scenario)?;
    assert_eq!(candidate.lineage(), updated.lineage());
    assert_eq!(
        candidate.get(candidate.model().left)?,
        &Balance::<100>::try_from(2200).unwrap()
    );
    assert_eq!(
        candidate.get(candidate.model().right)?,
        &Balance::<100>::try_from(900).unwrap()
    );
    assert_eq!(
        updated.get(updated.model().left)?,
        &Balance::<1>::try_from(22).unwrap()
    );
    Ok(())
}

#[test]
fn restore_checks_declared_schema_and_delegates_value_invariants_to_the_codec() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<DollarAccounts>(())?;
    let saved = engine.save(&original)?;
    assert!(matches!(
        Balance::<1>::try_from(-1),
        Err("balance cannot be negative")
    ));

    // The Rust and schema contracts differ even though both types encode as integers
    // and both models have the same model and module schema versions.
    assert!(matches!(
        engine.restore::<MemberAccounts<1, 100>>(&saved),
        Err(graphwright::Error::State(message)) if message.contains("incompatible saved param schema")
    ));

    let mut invalid = saved.clone();
    invalid.params[0].state = ParamRecordState::Present(serde_json::json!(-1));
    assert!(matches!(
        engine.restore::<DollarAccounts>(&invalid),
        Err(graphwright::Error::Serialization(error)) if error.to_string().contains("balance cannot be negative")
    ));
    assert_eq!(engine.save(&original)?.params, saved.params);

    let mut legacy = serde_json::to_value(&saved)?;
    legacy["params"][0]["unit"] = serde_json::json!("Dollars");
    assert!(serde_json::from_value::<ScenarioArtifact>(legacy).is_err());
    Ok(())
}

#[test]
fn strict_restore_preserves_committed_records_and_rejects_tampering() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<Account>(())?;
    let model = original.model();
    let edited = engine.edit(&original, |tx| tx.set(model.balance, 35))?;
    let result = engine.evaluate(&edited, model.net)?;
    let mut buffer = Vec::new();
    write_json(&engine.save(&edited)?, &mut buffer)?;
    let artifact: ScenarioArtifact = read_json(buffer.as_slice())?;
    let restored = engine.restore::<Account>(&artifact)?;
    assert_eq!(restored.lineage(), edited.lineage());
    assert_ne!(restored.id(), edited.id());
    assert_eq!(restored.graph().revision(), edited.graph().revision());
    assert_ne!(restored.graph().revision_id(), edited.graph().revision_id());
    assert_eq!(restored.get(restored.model().balance)?, &35);
    assert_eq!(restored.get(restored.model().tax)?, &2);
    assert_ne!(
        restored.param_version(restored.model().balance)?,
        edited.param_version(model.balance)?
    );
    assert!(restored.param_version(restored.model().unused)?.is_none());
    assert!(result.get(restored.model().net).is_err());
    assert_eq!(
        engine
            .evaluate(&restored, restored.model().net)?
            .get(restored.model().net)?,
        &33
    );

    let mut unknown = artifact.clone();
    unknown.format_version += 1;
    assert!(engine.restore::<Account>(&unknown).is_err());
    let mut duplicate = artifact.clone();
    duplicate.params.push(duplicate.params[0].clone());
    assert!(engine.restore::<Account>(&duplicate).is_err());
    let mut missing = artifact.clone();
    missing.params.pop();
    assert!(engine.restore::<Account>(&missing).is_err());
    let mut incompatible = artifact.clone();
    incompatible.params[0].schema = "other-balance@1".into();
    assert!(engine.restore::<Account>(&incompatible).is_err());
    let mut malformed = artifact.clone();
    malformed.configuration = serde_json::json!({"unexpected": "structure"});
    assert!(engine.restore::<Account>(&malformed).is_err());
    assert_eq!(result.get(model.net)?, &33);
    Ok(())
}

#[test]
fn explicit_historical_upgrade_reports_changes_and_keeps_the_original() -> Result<()> {
    let engine = Engine::new();
    let saved = ScenarioArtifact::import_v1(include_bytes!("fixtures/account-v1.json").as_slice())?;
    let original = engine.restore::<OldAccount>(&saved)?;
    let model = original.model();
    assert_eq!(original.get(model.balance)?, &17);
    assert_eq!(original.get(model.note)?, "legacy entry");
    let current = engine.create::<Account>(())?;
    let note = original.graph().node_id(model.note)?.clone();
    let tax = current.graph().node_id(current.model().tax)?.clone();
    let unused = current.graph().node_id(current.model().unused)?.clone();
    let balance = current.graph().node_id(current.model().balance)?.clone();
    let mut registry = MigrationRegistry::default();
    registry.register("account", 1, 2, {
        let note = note.clone();
        move |draft| draft.remove(&note).map(|_| ())
    })?;
    registry.register("account", 2, 3, {
        let tax = tax.clone();
        let unused = unused.clone();
        move |draft| {
            draft.initialize_default(tax.clone())?;
            draft.add(graphwright::persistence::ParamRecord {
                id: unused.clone(),
                schema: "i64@1".into(),
                state: ParamRecordState::Missing,
            })
        }
    })?;
    let upgrade = engine.upgrade::<Account>(&saved, &registry)?;
    assert_eq!(upgrade.report.steps, [(1, 2), (2, 3)]);
    assert!(upgrade.report.retained.contains(&balance));
    assert!(upgrade.report.defaulted.contains(&tax));
    assert!(upgrade.report.obsolete.contains(&note));
    assert!(upgrade.report.implementation_changed);
    let restored = engine.restore::<Account>(&upgrade.scenario)?;
    let account = restored.model();
    assert_eq!(restored.lineage(), original.lineage());
    assert_eq!(restored.get(account.balance)?, &17);
    assert!(restored.param_version(account.unused)?.is_none());
    assert_eq!(
        engine.evaluate(&restored, account.net)?.get(account.net)?,
        &15
    );
    assert!(saved.params.iter().any(|entry| entry.id == note));
    assert!(engine.restore::<Account>(&saved).is_err());
    assert_eq!(engine.restore::<OldAccount>(&saved)?.config(), &());

    registry.register("account", 1, 3, |_| Ok(()))?;
    assert!(
        engine
            .upgrade::<Account>(&saved, &registry)
            .err()
            .unwrap()
            .to_string()
            .contains("ambiguous")
    );
    Ok(())
}

#[test]
fn atomic_save_preserves_the_existing_file_if_serialization_fails() -> Result<()> {
    struct Unserializable;
    impl serde::Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("serialization failed"))
        }
    }
    let directory = std::env::temp_dir().join(format!("graphwright-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory)?;
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let temp = Temp(directory);
    let file = temp.0.join("scenario.json");
    write_json_atomic(&17, &file)?;
    assert!(write_json_atomic(&Unserializable, &file).is_err());
    assert_eq!(read_json::<i64>(std::fs::File::open(file)?)?, 17);
    assert_eq!(std::fs::read_dir(&temp.0)?.count(), 1);
    Ok(())
}

#[test]
fn encoding_limits_do_not_prevent_typed_execution_or_cache_reuse() -> Result<()> {
    #[derive(Debug, PartialEq, Eq)]
    struct RuntimeValue(u32);
    impl Value for RuntimeValue {}

    struct RuntimeModel {
        param: Param<RuntimeValue>,
        output: Node<RuntimeValue>,
    }

    impl ModelDefinition for RuntimeModel {
        type Config = ();

        fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
            builder.register_codec::<RuntimeValue>(
                "runtime-value@1",
                |_| {
                    Err(graphwright::Error::Query(
                        "value has no portable payload".into(),
                    ))
                },
                |_| {
                    Err(graphwright::Error::Query(
                        "no portable payload can be decoded".into(),
                    ))
                },
            )?;
            let root = builder.root("runtime", "Runtime", "runtime-model")?;
            let param = builder.param(
                &root,
                "param",
                "param",
                Some(RuntimeValue(5)),
                ParamOptions::default(),
            )?;
            let output = builder.compute(
                &root,
                "output",
                NodeOptions::new("next-value@1"),
                (param,),
                |value: &RuntimeValue| RuntimeValue(value.0 + 1),
            )?;
            Ok(Self { param, output })
        }
    }

    let engine = Engine::new();
    let scenario = engine.create::<RuntimeModel>(())?;
    let model = scenario.model();
    assert_eq!(scenario.get(model.param)?, &RuntimeValue(5));
    let execution = engine.evaluate(&scenario, model.output)?;
    assert_eq!(execution.get(model.output)?, &RuntimeValue(6));
    let record = &execution.archive().records[scenario.graph().node_id(model.output)?];
    assert_eq!(
        record.encoding_error.as_deref(),
        Some("value has no portable payload")
    );
    assert!(record.value.is_none());
    assert_eq!(
        engine
            .evaluate(&scenario, model.output)?
            .record(model.output)?
            .outcome,
        graphwright::engine::Outcome::Reused
    );
    assert!(engine.save(&scenario).is_err());
    Ok(())
}

#[test]
fn explicit_wire_compatibility_is_distinct_from_transforming_param_values() -> Result<()> {
    let engine = Engine::new();
    let state = engine.create::<DollarAccounts>(())?;
    let saved = engine.save(&state)?;
    let id = state.graph().node_id(state.model().left)?.clone();
    let right = state.graph().node_id(state.model().right)?.clone();
    let mut registry = MigrationRegistry::default();
    let target = engine.create::<MemberAccounts<1, 100>>(())?;
    for id in [&id, &right] {
        let old = saved.params.iter().find(|param| &param.id == id).unwrap();
        let new = target.graph().description().nodes[id]
            .schema
            .as_deref()
            .unwrap();
        registry.approve_value_schema(&saved.model_definition, id.clone(), &old.schema, new)?;
    }
    assert!(engine.restore::<MemberAccounts<1, 100>>(&saved).is_err());
    let upgrade = engine.upgrade::<MemberAccounts<1, 100>>(&saved, &registry)?;
    assert_eq!(
        upgrade.report.approved_compatible,
        [id.clone(), right].into()
    );
    assert!(upgrade.report.transformed.is_empty());
    let restored = engine.restore::<MemberAccounts<1, 100>>(&upgrade.scenario)?;
    assert_eq!(
        restored.get(restored.model().left)?.0,
        state.get(state.model().left)?.0
    );
    let mut invalid = saved.clone();
    invalid
        .params
        .iter_mut()
        .find(|param| param.id == id)
        .unwrap()
        .state = ParamRecordState::Present((-1).into());
    assert!(matches!(
        engine.upgrade::<MemberAccounts<1, 100>>(&invalid, &registry),
        Err(graphwright::Error::Serialization(_))
    ));
    Ok(())
}

#[derive(Clone)]
struct Inventory<const VERSION: u32>;

impl<const VERSION: u32> ModelDefinition for Inventory<VERSION> {
    type Config = (String, Vec<String>);
    const SCHEMA_VERSION: u32 = VERSION;

    fn build(builder: &mut GraphBuilder, (parent, members): Self::Config) -> Result<Self> {
        if members.is_empty() {
            return Err(graphwright::Error::Build(
                "inventory must have members".into(),
            ));
        }
        let root = builder.root("inventory", "Inventory", "inventory")?;
        builder.build_version("inventory@1");
        builder.param(
            &root,
            "spare",
            "spare",
            Some(10_i64),
            ParamOptions::default(),
        )?;
        if VERSION == 3 {
            builder.param::<i64>(&root, "required", "required", None, ParamOptions::default())?;
        }
        let container = builder.collection(&root, &parent, &parent)?;
        for member in members {
            let item = builder.module(&container, &member, &member, "inventory-item")?;
            let quantity = builder.param(
                &item,
                "quantity",
                "quantity",
                Some(12_i64),
                ParamOptions::default(),
            )?;
            builder.compute(
                &item,
                "twice",
                NodeOptions::new("twice@1"),
                (quantity,),
                twice_inventory,
            )?;
        }
        Ok(Self)
    }
}

fn twice_inventory(n: &i64) -> i64 {
    2 * n
}

fn one_inventory() -> (String, Vec<String>) {
    ("original".into(), vec!["whole".into()])
}

fn two_inventory() -> (String, Vec<String>) {
    ("split".into(), vec!["first".into(), "second".into()])
}

#[test]
fn explicit_cross_parent_split_and_merge_record_structure_and_original_sources() -> Result<()> {
    use graphwright::engine::{SourceKind, UpgradePolicy};
    let engine = Engine::new();
    let original = engine.create::<Inventory<1>>(one_inventory())?;
    let expected_split = engine.create::<Inventory<2>>(two_inventory())?;
    let merged_config = ("merged".to_owned(), vec!["combined".to_owned()]);
    let expected_merge = engine.create::<Inventory<3>>(merged_config.clone())?;
    let old = original
        .graph()
        .description()
        .find("original.whole.quantity")
        .unwrap()
        .clone();
    let first = expected_split
        .graph()
        .description()
        .find("split.first.quantity")
        .unwrap()
        .clone();
    let second = expected_split
        .graph()
        .description()
        .find("split.second.quantity")
        .unwrap()
        .clone();
    let merged = expected_merge
        .graph()
        .description()
        .find("merged.combined.quantity")
        .unwrap()
        .clone();
    let required = expected_merge
        .graph()
        .description()
        .find("required")
        .unwrap()
        .clone();
    let source_module = original
        .graph()
        .description()
        .find_module("original.whole")
        .unwrap()
        .clone();
    let split_modules = ["split.first", "split.second"].map(|path| {
        expected_split
            .graph()
            .description()
            .find_module(path)
            .unwrap()
            .clone()
    });
    let merged_module = expected_merge
        .graph()
        .description()
        .find_module("merged.combined")
        .unwrap()
        .clone();
    let saved = engine.save(&original)?;
    let mut registry = MigrationRegistry::default();
    registry.register("inventory", 1, 2, {
        let (old, first, second, split_modules) = (
            old.clone(),
            first.clone(),
            second.clone(),
            split_modules.clone(),
        );
        move |draft| {
            draft.configuration = serde_json::to_value(two_inventory())?;
            let value = match &draft.param(&old).unwrap().state {
                ParamRecordState::Present(value) => value.as_i64().unwrap(),
                ParamRecordState::Missing => {
                    return Err(graphwright::Error::State("missing original".into()));
                }
            };
            draft.map_modules(std::slice::from_ref(&source_module), &split_modules)?;
            draft.transform_params(
                std::slice::from_ref(&old),
                vec![
                    ParamRecord {
                        id: first.clone(),
                        schema: "i64@1".into(),
                        state: ParamRecordState::Present((value / 3).into()),
                    },
                    ParamRecord {
                        id: second.clone(),
                        schema: "i64@1".into(),
                        state: ParamRecordState::Present((value - value / 3).into()),
                    },
                ],
            )
        }
    })?;
    registry.register("inventory", 2, 3, {
        let (first, second, merged, required) = (
            first.clone(),
            second.clone(),
            merged.clone(),
            required.clone(),
        );
        move |draft| {
            draft.configuration = serde_json::to_value(&merged_config)?;
            let sum = [&first, &second]
                .into_iter()
                .map(|id| match &draft.param(id).unwrap().state {
                    ParamRecordState::Present(value) => value.as_i64().unwrap(),
                    ParamRecordState::Missing => 0,
                })
                .sum::<i64>();
            draft.map_modules(&split_modules, std::slice::from_ref(&merged_module))?;
            draft.transform_params(
                &[first.clone(), second.clone()],
                vec![ParamRecord {
                    id: merged.clone(),
                    schema: "i64@1".into(),
                    state: ParamRecordState::Present(sum.into()),
                }],
            )?;
            draft.add(ParamRecord {
                id: required.clone(),
                schema: "i64@1".into(),
                state: ParamRecordState::Missing,
            })
        }
    })?;
    let split = engine.upgrade::<Inventory<2>>(&saved, &registry)?;
    assert_eq!(
        split.report.identities.params[&old],
        [first.clone(), second.clone()].into()
    );
    assert_eq!(split.report.entries.removed.len(), 2);
    assert_eq!(split.report.entries.added.len(), 4);
    assert!(!split.report.modules.removed.is_empty());
    assert!(matches!(
        engine.upgrade_with_policy::<Inventory<3>>(&split.scenario, &registry, UpgradePolicy::RequireComplete),
        Err(graphwright::Error::MigrationUnresolved { slots }) if slots == [required.clone()]
    ));
    let combined = engine.upgrade::<Inventory<3>>(&split.scenario, &registry)?;
    let direct = engine.upgrade::<Inventory<3>>(&saved, &registry)?;
    assert_eq!(
        direct.report.identities.params[&old],
        [merged.clone()].into()
    );
    assert_eq!(direct.scenario.params, combined.scenario.params);
    assert_eq!(combined.report.unresolved, [required].into());
    assert_eq!(
        combined.report.identities.params[&first],
        [merged.clone()].into()
    );
    assert_eq!(
        combined.report.identities.params[&second],
        [merged.clone()].into()
    );
    let state = engine.restore::<Inventory<3>>(&combined.scenario)?;
    let param = state.graph().rebind_param::<i64>(&merged)?;
    assert_eq!(*state.get(param)?, 12);
    let run = engine.run_all(&state)?;
    assert_eq!(run.snapshot().identity_migrations.len(), 2);
    assert_eq!(run.snapshot().migrations, [(1, 2), (2, 3)]);
    let provenance = &run.record(param)?.source_history;
    let transformed_sources: std::collections::BTreeSet<_> = provenance
        .iter()
        .filter(|origin| {
            origin.kind
                == SourceKind::OfflineMigration(
                    graphwright::engine::ParamMigrationKind::Transformed,
                )
                && origin.value_revision.is_none()
        })
        .map(|origin| &origin.node)
        .collect();
    assert_eq!(transformed_sources, [&old, &first, &second].into());
    assert_eq!(
        direct.scenario.param_migration_history.as_ref().unwrap()[&merged],
        combined.scenario.param_migration_history.as_ref().unwrap()[&merged]
    );
    assert_eq!(run.snapshot().identity_migrations[0].params[&old].len(), 2);
    assert_eq!(provenance.last().unwrap().kind, SourceKind::Restore);
    assert_eq!(engine.save(&original)?.params, saved.params);
    Ok(())
}

#[test]
fn malformed_artifact_headers_and_inventory_are_rejected() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Inventory<1>>(one_inventory())?;
    let original = engine.save(&scenario)?;
    let mut json = serde_json::to_value(&original)?;
    json["unexpected"] = true.into();
    assert!(serde_json::from_value::<ScenarioArtifact>(json).is_err());
    let mut disagrees = original.clone();
    disagrees.entries.push(disagrees.entries[0].clone());
    assert!(matches!(
        engine.restore::<Inventory<1>>(&disagrees),
        Err(graphwright::Error::State(message)) if message.contains("inventory")
    ));
    assert_eq!(engine.save(&scenario)?.params, original.params);
    Ok(())
}

#[test]
fn portable_scenario_from_a_model_with_a_retired_rule_restores_strictly() -> Result<()> {
    // Captured at 2e5a9d3 with the inventory's structural rule still declared.
    let legacy: ScenarioArtifact = serde_json::from_str(include_str!(
        "fixtures/inventory-before-validation-retirement.json"
    ))?;
    let engine = Engine::new();
    let restored = engine.restore::<Inventory<1>>(&legacy)?;
    let graph = restored.graph();
    let id = graph.description().find("original.whole.quantity").unwrap();
    assert_eq!(restored.get(graph.rebind_param::<i64>(id)?)?, &26);
    let saved = engine.save(&restored)?;
    assert_eq!(saved.lineage, legacy.lineage);
    assert_eq!(saved.params, legacy.params);
    assert_eq!(saved.modules, legacy.modules);
    assert_eq!(saved.entries, legacy.entries);
    Ok(())
}

#[test]
fn configured_inventory_manifests_match_reviewed_matrix() -> Result<()> {
    let engine = Engine::new();
    let single = engine.create::<Inventory<1>>(one_inventory())?.manifest();
    let split = engine.create::<Inventory<2>>(two_inventory())?.manifest();
    for (manifest, expected) in [
        (
            single,
            include_str!("fixtures/inventory-single-manifest.json"),
        ),
        (
            split,
            include_str!("fixtures/inventory-split-manifest.json"),
        ),
    ] {
        assert_eq!(manifest, serde_json::from_str(expected)?);
    }
    Ok(())
}
