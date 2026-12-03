use graphwright::{
    Engine, GraphBuilder, Input, ModelDefinition, Node, Result,
    graph::{InputOptions, NodeOptions},
    persistence::{
        ExternalArtifact, InputRecordState, MigrationRegistry, ScenarioArtifact, read_json,
        write_json, write_json_atomic,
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

struct MemberAccounts<const VERSION: u32> {
    left: Input<i64>,
    right: Input<i64>,
}

impl<const VERSION: u32> ModelDefinition for MemberAccounts<VERSION> {
    type Config = ();

    fn build(builder: &mut GraphBuilder, (): ()) -> Result<Self> {
        let root = builder.root("members", "Members", "member-accounts")?;
        let group = builder.collection(&root, "accounts", "accounts")?;
        let declare = |builder: &mut GraphBuilder, id, amount| {
            let account = builder.module(&group, id, id, "account-template")?;
            builder.module_schema_version(&account, VERSION)?;
            builder.input(
                &account,
                "amount",
                "amount",
                Some(amount),
                InputOptions {
                    unit: Some(if VERSION == 1 { "Dollar" } else { "Cent" }),
                    ..InputOptions::default()
                },
            )
        };
        Ok(Self {
            left: declare(builder, "a", 16)?,
            right: declare(builder, "b", 9)?,
        })
    }
}

#[test]
fn module_migrations_run_per_instance_and_preserve_lineage() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<MemberAccounts<1>>(())?;
    let updated = engine.edit(&original, |tx| tx.set(tx.model().left, 22))?;
    let saved = engine.save(&updated)?;
    assert!(engine.restore::<MemberAccounts<2>>(&saved).is_err());
    assert!(
        engine
            .upgrade::<MemberAccounts<2>>(&saved, &MigrationRegistry::default())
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
        record.unit = Some("Cent".into());
        if let InputRecordState::Present(value) = &record.state {
            let cents = value
                .as_i64()
                .and_then(|dollars| dollars.checked_mul(100))
                .ok_or_else(|| graphwright::Error::State("invalid dollar balance".into()))?;
            record.state = InputRecordState::Present(serde_json::json!(cents));
        }
        local.replace(record)
    })?;
    let upgraded = engine.upgrade::<MemberAccounts<2>>(&saved, &registry)?;
    assert_eq!(upgraded.report.module_steps.len(), 2);
    assert_eq!(
        upgraded.scenario.module_migrations,
        upgraded.report.module_steps
    );
    let candidate = engine.restore::<MemberAccounts<2>>(&upgraded.scenario)?;
    assert_eq!(candidate.lineage(), updated.lineage());
    assert_eq!(candidate.get(candidate.model().left)?, &2200);
    assert_eq!(candidate.get(candidate.model().right)?, &900);
    assert_eq!(updated.get(updated.model().left)?, &22);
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
    incompatible.inputs[0].schema = "another-unit@1".into();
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
                unit: None,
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
