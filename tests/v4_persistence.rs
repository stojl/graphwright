use graphwright::{
    Engine, GraphBuilder, Input, ModelDefinition, Node, Result, Value,
    graph::{InputOptions, NodeOptions},
    persistence::{
        ExternalArtifact, InputRecord, InputRecordState, MigrationRegistry, ScenarioArtifact,
        read_json, write_json, write_json_atomic,
    },
};

struct OldAccount {
    balance: Input<i64>,
    note: Input<String>,
}

#[test]
fn external_sources_are_checked_on_restore_and_recorded_in_execution() -> Result<()> {
    let engine = Engine::new();
    let initial = engine.create::<Account>(())?;
    let reference = ExternalArtifact::from_bytes("ledger/2026-01", "text", "ledger@1", b"35");
    let imported = engine.edit(&initial, |tx| {
        tx.set_from_artifact(tx.model().balance, 35, reference.clone())
    })?;
    let id = imported.graph().node_id(imported.model().balance)?.clone();
    let result = engine.evaluate(&imported, imported.model().net)?;
    assert_eq!(result.snapshot().input_sources.get(&id), Some(&reference));
    let stored = engine.save(&imported)?;
    assert!(engine.restore::<Account>(&stored).is_err());
    assert!(
        engine
            .restore_verified::<Account>(&stored, |source| source.verify(b"36".as_slice()))
            .is_err()
    );
    let restored =
        engine.restore_verified::<Account>(&stored, |source| source.verify(b"35".as_slice()))?;
    assert_eq!(restored.get(restored.model().balance)?, &35);
    let edited = engine.edit(&restored, |tx| tx.set(tx.model().balance, 40))?;
    assert_eq!(engine.save(&edited)?.external_artifacts.len(), 0);
    assert_eq!(engine.save(&restored)?.external_artifacts.len(), 1);
    Ok(())
}

impl ModelDefinition for OldAccount {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        builder.build_version("accounts@1");
        let account = builder.root("account", "Account", "account")?;
        Ok(Self {
            balance: builder.input(
                &account,
                "balance",
                "balance",
                Some(5),
                InputOptions::default(),
            )?,
            note: builder.input(&account, "note", "note", None, InputOptions::default())?,
        })
    }
}

struct Account {
    balance: Input<i64>,
    tax: Input<i64>,
    unused: Input<i64>,
    net: Node<i64>,
}

impl ModelDefinition for Account {
    type Config = ();
    const SCHEMA_VERSION: u32 = 3;

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        builder.build_version("accounts@3");
        let account = builder.root("account", "Account", "account")?;
        let balance = builder.input(
            &account,
            "balance",
            "principal",
            Some(500),
            InputOptions::default(),
        )?;
        let tax = builder.input(&account, "tax", "tax", Some(2), InputOptions::default())?;
        let unused = builder.input(&account, "unused", "unused", None, InputOptions::default())?;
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
    left: Input<Balance<SCALE>>,
    right: Input<Balance<SCALE>>,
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
            builder.input(
                &account,
                "amount",
                "amount",
                Some(Balance::<SCALE>::try_from(amount).expect("valid default balance")),
                InputOptions::default(),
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
            .input(&id)?
            .cloned()
            .ok_or_else(|| graphwright::Error::State("missing saved amount".into()))?;
        assert_eq!(record.schema, "balance-in-dollars@1");
        if let InputRecordState::Present(value) = record.state {
            let dollars: Balance<1> = serde_json::from_value(value)?;
            record.state = InputRecordState::Present(serde_json::to_value(dollars.to_cents()?)?);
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
        Err(graphwright::Error::State(message)) if message.contains("incompatible saved input schema")
    ));

    let mut invalid = saved.clone();
    invalid.inputs[0].state = InputRecordState::Present(serde_json::json!(-1));
    assert!(matches!(
        engine.restore::<DollarAccounts>(&invalid),
        Err(graphwright::Error::Serialization(error)) if error.to_string().contains("balance cannot be negative")
    ));
    assert_eq!(engine.save(&original)?.inputs, saved.inputs);

    let mut legacy = serde_json::to_value(&saved)?;
    legacy["inputs"][0]["unit"] = serde_json::json!("Dollars");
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
        restored.input_version(restored.model().balance)?,
        edited.input_version(model.balance)?
    );
    assert!(restored.input_version(restored.model().unused)?.is_none());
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
    duplicate.inputs.push(duplicate.inputs[0].clone());
    assert!(engine.restore::<Account>(&duplicate).is_err());
    let mut missing = artifact.clone();
    missing.inputs.pop();
    assert!(engine.restore::<Account>(&missing).is_err());
    let mut incompatible = artifact.clone();
    incompatible.inputs[0].schema = "other-balance@1".into();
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
    let saved: ScenarioArtifact = serde_json::from_str(include_str!("fixtures/account-v1.json"))?;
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
            draft.add(graphwright::persistence::InputRecord {
                id: unused.clone(),
                schema: "i64@1".into(),
                state: InputRecordState::Missing,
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
    assert!(restored.input_version(account.unused)?.is_none());
    assert_eq!(
        engine.evaluate(&restored, account.net)?.get(account.net)?,
        &15
    );
    assert!(saved.inputs.iter().any(|entry| entry.id == note));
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
        input: Input<RuntimeValue>,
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
            let input = builder.input(
                &root,
                "input",
                "input",
                Some(RuntimeValue(5)),
                InputOptions::default(),
            )?;
            let output = builder.compute(
                &root,
                "output",
                NodeOptions::new("next-value@1"),
                (input,),
                |value: &RuntimeValue| RuntimeValue(value.0 + 1),
            )?;
            Ok(Self { input, output })
        }
    }

    let engine = Engine::new();
    let scenario = engine.create::<RuntimeModel>(())?;
    let model = scenario.model();
    assert_eq!(scenario.get(model.input)?, &RuntimeValue(5));
    let execution = engine.evaluate(&scenario, model.output)?;
    assert_eq!(execution.get(model.output)?, &RuntimeValue(6));
    let record = execution.record(model.output)?;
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
fn explicit_wire_compatibility_is_distinct_from_transforming_input_values() -> Result<()> {
    let engine = Engine::new();
    let state = engine.create::<DollarAccounts>(())?;
    let saved = engine.save(&state)?;
    let id = state.graph().node_id(state.model().left)?.clone();
    let right = state.graph().node_id(state.model().right)?.clone();
    let mut registry = MigrationRegistry::default();
    let target = engine.create::<MemberAccounts<1, 100>>(())?;
    for id in [&id, &right] {
        let old = saved.inputs.iter().find(|input| &input.id == id).unwrap();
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
        .inputs
        .iter_mut()
        .find(|input| input.id == id)
        .unwrap()
        .state = InputRecordState::Present((-1).into());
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
        let root = builder.root("inventory", "Inventory", "inventory")?;
        builder.build_version("inventory@1");
        builder.input(
            &root,
            "spare",
            "spare",
            Some(10_i64),
            InputOptions::default(),
        )?;
        if VERSION == 3 {
            builder.input::<i64>(&root, "required", "required", None, InputOptions::default())?;
        }
        let container = builder.collection(&root, &parent, &parent)?;
        builder.validate_structure(
            &root,
            "nonempty",
            "member-count@1",
            members.len(),
            check_inventory_size,
        )?;
        for member in members {
            let item = builder.module(&container, &member, &member, "inventory-item")?;
            let quantity = builder.input(
                &item,
                "quantity",
                "quantity",
                Some(12_i64),
                InputOptions::default(),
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

fn check_inventory_size(count: &usize) -> Result<()> {
    (*count > 0)
        .then_some(())
        .ok_or_else(|| graphwright::Error::State("inventory must have members".into()))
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
            let value = match &draft.input(&old).unwrap().state {
                InputRecordState::Present(value) => value.as_i64().unwrap(),
                InputRecordState::Missing => {
                    return Err(graphwright::Error::State("missing original".into()));
                }
            };
            draft.map_modules(std::slice::from_ref(&source_module), &split_modules)?;
            draft.transform_inputs(
                std::slice::from_ref(&old),
                vec![
                    InputRecord {
                        id: first.clone(),
                        schema: "i64@1".into(),
                        state: InputRecordState::Present((value / 3).into()),
                    },
                    InputRecord {
                        id: second.clone(),
                        schema: "i64@1".into(),
                        state: InputRecordState::Present((value - value / 3).into()),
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
                .map(|id| match &draft.input(id).unwrap().state {
                    InputRecordState::Present(value) => value.as_i64().unwrap(),
                    InputRecordState::Missing => 0,
                })
                .sum::<i64>();
            draft.map_modules(&split_modules, std::slice::from_ref(&merged_module))?;
            draft.transform_inputs(
                &[first.clone(), second.clone()],
                vec![InputRecord {
                    id: merged.clone(),
                    schema: "i64@1".into(),
                    state: InputRecordState::Present(sum.into()),
                }],
            )?;
            draft.add(InputRecord {
                id: required.clone(),
                schema: "i64@1".into(),
                state: InputRecordState::Missing,
            })
        }
    })?;
    let split = engine.upgrade::<Inventory<2>>(&saved, &registry)?;
    assert_eq!(
        split.report.identities.inputs[&old],
        [first.clone(), second.clone()].into()
    );
    assert_eq!(
        split.report.topology.as_ref().unwrap().nodes.removed.len(),
        2
    );
    assert_eq!(split.report.topology.as_ref().unwrap().nodes.added.len(), 4);
    assert!(!split.report.modules.removed.is_empty());
    assert!(matches!(
        engine.upgrade_with_policy::<Inventory<3>>(&split.scenario, &registry, UpgradePolicy::RequireComplete),
        Err(graphwright::Error::MigrationUnresolved { slots }) if slots == [required.clone()]
    ));
    let combined = engine.upgrade::<Inventory<3>>(&split.scenario, &registry)?;
    let direct = engine.upgrade::<Inventory<3>>(&saved, &registry)?;
    assert_eq!(
        direct.report.identities.inputs[&old],
        [merged.clone()].into()
    );
    assert_eq!(direct.scenario.inputs, combined.scenario.inputs);
    assert_eq!(combined.report.unresolved, [required].into());
    assert_eq!(
        combined.report.identities.inputs[&first],
        [merged.clone()].into()
    );
    assert_eq!(
        combined.report.identities.inputs[&second],
        [merged.clone()].into()
    );
    let state = engine.restore::<Inventory<3>>(&combined.scenario)?;
    let input = state.graph().rebind_input::<i64>(&merged)?;
    assert_eq!(*state.get(input)?, 12);
    let run = engine.run_all(&state)?;
    assert_eq!(run.snapshot().identity_migrations.len(), 2);
    assert_eq!(run.snapshot().migrations, [(1, 2), (2, 3)]);
    let provenance = &run.record(input)?.source_history;
    assert!(
        provenance
            .iter()
            .any(|origin| origin.node == old && origin.kind == SourceKind::Default)
    );
    assert_eq!(provenance.last().unwrap().kind, SourceKind::Restore);
    assert_eq!(engine.save(&original)?.inputs, saved.inputs);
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
    disagrees.topology.as_mut().unwrap().nodes.clear();
    assert!(matches!(
        engine.restore::<Inventory<1>>(&disagrees),
        Err(graphwright::Error::State(message)) if message.contains("inventory")
    ));
    assert_eq!(engine.save(&scenario)?.inputs, original.inputs);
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
