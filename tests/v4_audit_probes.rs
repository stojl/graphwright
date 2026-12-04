//! Regression coverage for the v4 conformance audit findings.

use graphwright::{
    Engine, Error, GraphBuilder, ModelDefinition, Node, Param, ParamState, Result, Targets,
    engine::MigrationRegistry,
    graph::{NodeOptions, ParamOptions},
};
use serde::{Deserialize, Serialize};

struct ChangingEntryKind<
    const COMPUTED: bool,
    const PARAM: bool = false,
    const EXTRA: bool = false,
    const VERSION: u32 = 1,
>;

impl<const COMPUTED: bool, const PARAM: bool, const EXTRA: bool, const VERSION: u32> ModelDefinition
    for ChangingEntryKind<COMPUTED, PARAM, EXTRA, VERSION>
{
    type Config = ();
    const SCHEMA_VERSION: u32 = VERSION;

    fn build(builder: &mut GraphBuilder, (): Self::Config) -> Result<Self> {
        let root = builder.root("kind", "Kind", "entry-kind")?;
        if PARAM {
            builder.param(
                &root,
                "amount",
                "amount",
                Some(7_i64),
                ParamOptions::default(),
            )?;
        } else if COMPUTED {
            builder.compute(&root, "amount", NodeOptions::new("amount@1"), (), || 21_i64)?;
        } else {
            builder.constant(
                &root,
                "amount",
                "amount",
                7_i64,
                NodeOptions::new("amount@1"),
            )?;
        }
        if EXTRA {
            builder.compute(&root, "extra", NodeOptions::new("extra@1"), (), || 13_i64)?;
        }
        Ok(Self)
    }
}

#[test]
fn offline_upgrade_must_reject_an_unapproved_retained_entry_kind_change() -> Result<()> {
    let engine = Engine::new();
    let source = engine.create::<ChangingEntryKind<false>>(())?;
    let saved = engine.save(&source)?;
    let strict = engine.restore::<ChangingEntryKind<true>>(&saved);
    assert!(matches!(strict, Err(Error::State(message)) if message.contains("changes kind")));

    let result = engine.upgrade::<ChangingEntryKind<true>>(&saved, &MigrationRegistry::default());
    if let Ok(upgraded) = result {
        let candidate = engine.restore::<ChangingEntryKind<true>>(&upgraded.scenario)?;
        let id = candidate.graph().description().find("amount").unwrap();
        let target = candidate.graph().rebind::<i64>(id)?;
        panic!(
            "an empty registry changed the kind of {id} in lineage {:?}; restored amount = {}",
            candidate.lineage(),
            engine.evaluate(&candidate, target)?.get(target)?
        );
    }
    assert!(matches!(result, Err(Error::State(message)) if message.contains("changes kind")));

    let computed = engine.save(&engine.create::<ChangingEntryKind<true>>(())?)?;
    assert!(matches!(
        engine.upgrade::<ChangingEntryKind<false>>(&computed, &MigrationRegistry::default()),
        Err(Error::State(message)) if message.contains("changes kind")
    ));
    Ok(())
}

#[test]
fn offline_upgrade_requires_an_explicit_policy_for_param_kind_changes() -> Result<()> {
    type StoredParam = ChangingEntryKind<false, true>;
    let engine = Engine::new();
    let empty = MigrationRegistry::default();
    let param = engine.save(&engine.create::<StoredParam>(())?)?;
    let constant = engine.save(&engine.create::<ChangingEntryKind<false>>(())?)?;
    let computed = engine.save(&engine.create::<ChangingEntryKind<true>>(())?)?;
    for saved in [&constant, &computed] {
        assert!(matches!(
            engine.upgrade::<StoredParam>(saved, &empty),
            Err(Error::State(message)) if message.contains("changes kind")
        ));
    }
    assert!(matches!(
        engine.upgrade::<ChangingEntryKind<false>>(&param, &empty),
        Err(Error::State(message)) if message.contains("changes kind")
    ));
    assert!(matches!(
        engine.upgrade::<ChangingEntryKind<true>>(&param, &empty),
        Err(Error::State(message)) if message.contains("changes kind")
    ));
    assert!(engine.restore::<ChangingEntryKind<true>>(&param).is_err());

    type ApprovedComputation = ChangingEntryKind<true, false, false, 2>;
    let amount = param.params[0].id.clone();
    let mut registry = MigrationRegistry::default();
    registry.register("entry-kind", 1, 2, {
        let amount = amount.clone();
        move |draft| draft.remove(&amount).map(|_| ())
    })?;
    let upgrade = engine.upgrade::<ApprovedComputation>(&param, &registry)?;
    assert!(upgrade.report.obsolete.contains(&amount));
    assert!(upgrade.report.entries.changed.contains(&amount));
    let restored = engine.restore::<ApprovedComputation>(&upgrade.scenario)?;
    let handle = restored.graph().rebind::<i64>(&amount)?;
    assert_eq!(restored.lineage(), param.lineage);
    assert_eq!(*engine.evaluate(&restored, handle)?.get(handle)?, 21);
    assert_eq!(param.params.len(), 1);
    Ok(())
}

#[test]
fn offline_upgrade_allows_unrelated_computation_additions_and_removals() -> Result<()> {
    type Source = ChangingEntryKind<false, true>;
    type WithExtra = ChangingEntryKind<false, true, true>;
    let engine = Engine::new();
    let empty = MigrationRegistry::default();
    let base = engine.create::<Source>(())?;
    let amount = base.graph().description().find("amount").unwrap();
    let param = base.graph().rebind_param::<i64>(amount)?;
    let saved = engine.save(&engine.edit(&base, |tx| tx.set(param, 42))?)?;

    let added = engine.upgrade::<WithExtra>(&saved, &empty)?;
    let candidate = engine.restore::<WithExtra>(&added.scenario)?;
    let extra = candidate.graph().description().find("extra").unwrap();
    assert_eq!(added.report.entries.added, [extra.clone()].into());
    assert_eq!(
        *candidate.get(candidate.graph().rebind_param::<i64>(amount)?)?,
        42
    );
    let removed = engine.upgrade::<Source>(&added.scenario, &empty)?;
    assert_eq!(removed.report.entries.removed, [extra.clone()].into());
    let candidate = engine.restore::<Source>(&removed.scenario)?;
    assert_eq!(candidate.lineage(), base.lineage());
    assert_eq!(
        *candidate.get(candidate.graph().rebind_param::<i64>(amount)?)?,
        42
    );
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
struct OwnerConfig {
    owner_version: u32,
    ancestor_version: u32,
    renamed: bool,
    require_amount: bool,
}

impl Default for OwnerConfig {
    fn default() -> Self {
        Self {
            owner_version: 1,
            ancestor_version: 1,
            renamed: false,
            require_amount: false,
        }
    }
}

struct OwnedParam {
    amount: Param<i64>,
    optional: Param<i64>,
    unaffected: Param<i64>,
    output: Node<i64>,
}

impl ModelDefinition for OwnedParam {
    type Config = OwnerConfig;

    fn build(builder: &mut GraphBuilder, config: Self::Config) -> Result<Self> {
        let root = builder.root("owner", "Owner", "versioned-owner")?;
        let ancestor = builder.module(&root, "ancestor", "ancestor", "ancestor")?;
        builder.module_schema_version(&ancestor, config.ancestor_version)?;
        let name = if config.renamed { "renamed" } else { "group" };
        let group = builder.module(&ancestor, "group", name, "group")?;
        builder.module_schema_version(&group, config.owner_version)?;
        let amount = builder.param(
            &group,
            "amount",
            "amount",
            Some(7_i64),
            ParamOptions::default(),
        )?;
        let optional = builder.param(
            &root,
            "optional",
            "optional",
            Some(11_i64),
            ParamOptions::default(),
        )?;
        let unaffected = builder.param(
            &root,
            "unaffected",
            "unaffected",
            Some(3_i64),
            ParamOptions::default(),
        )?;
        let output = builder.compute(
            &root,
            "output",
            NodeOptions::new("output@1"),
            (amount, unaffected),
            |amount: &i64, unaffected: &i64| amount + unaffected,
        )?;
        builder.validate_candidate(
            &root,
            "bounds",
            (amount, unaffected),
            |amount: &i64, unaffected: &i64| {
                (amount >= unaffected)
                    .then_some(())
                    .ok_or("amount below minimum")
            },
        )?;
        if config.require_amount {
            builder.validate_absence(
                &root,
                "amount_required",
                "amount-required@1",
                Targets::new().with(amount).with(unaffected),
                move |sources| {
                    if sources.get(amount)?.is_none()
                        && sources.get(unaffected)?.is_some_and(|minimum| *minimum > 0)
                    {
                        return Err(Error::State("amount required above zero".into()));
                    }
                    Ok(())
                },
            )?;
        }
        Ok(Self {
            amount,
            optional,
            unaffected,
            output,
        })
    }
}

#[test]
fn portable_param_migration_must_check_the_owning_module_contract() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<OwnedParam>(OwnerConfig::default())?;
    let new = engine.create::<OwnedParam>(OwnerConfig {
        owner_version: 2,
        ..old.config().clone()
    })?;
    let mut params = ParamState::with_defaults(old.graph())?;
    params.set(old.model().amount, 42)?;
    let mut saved = engine.save(&old)?;
    saved.configuration = serde_json::to_value(new.config())?;
    assert!(matches!(
        engine.restore::<OwnedParam>(&saved),
        Err(Error::State(message)) if message.contains("membership or schema")
    ));
    assert!(matches!(
        new.graph().refresh_param(old.graph(), old.model().amount),
        Err(Error::IncompatibleHandle { .. })
    ));
    let lineage = params.lineage();
    let encoded = serde_json::to_vec(&params)?;
    let portable: ParamState = serde_json::from_slice(&encoded)?;
    match portable.migrate_saved(new.graph()) {
        Ok(migrated) => {
            assert_eq!(migrated.lineage(), lineage);
            panic!(
                "incompatible owner accepted the old amount {} in the same lineage",
                migrated.get(new.model().amount)?
            );
        }
        Err(error) => assert!(
            matches!(&error, Error::State(message) if message.contains("incompatible saved owner contract")),
            "{error}"
        ),
    }
    Ok(())
}

#[test]
fn portable_param_migration_checks_ancestors_and_allows_stable_key_renames() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<OwnedParam>(OwnerConfig::default())?;
    let mut params = ParamState::with_defaults(old.graph())?;
    params.set(old.model().amount, 42)?;
    params.set(old.model().unaffected, 8)?;
    params.clear(old.model().optional)?;
    let saved: ParamState = serde_json::from_slice(&serde_json::to_vec(&params)?)?;
    let changed = engine.create::<OwnedParam>(OwnerConfig {
        ancestor_version: 2,
        ..old.config().clone()
    })?;
    assert!(matches!(
        changed
            .graph()
            .refresh_param(old.graph(), old.model().amount),
        Err(Error::IncompatibleHandle { .. })
    ));
    assert!(matches!(
        saved.clone().migrate_saved(changed.graph()),
        Err(Error::State(message)) if message.contains("incompatible saved owner contract")
    ));

    let renamed = engine.create::<OwnedParam>(OwnerConfig {
        renamed: true,
        ..old.config().clone()
    })?;
    assert_ne!(old.graph().revision(), renamed.graph().revision());
    let refreshed = renamed
        .graph()
        .refresh_param(old.graph(), old.model().amount)?;
    assert_eq!(
        renamed.graph().node_id(refreshed)?,
        renamed.graph().node_id(renamed.model().amount)?
    );
    let migrated = saved.migrate_saved(renamed.graph())?;
    assert_eq!(migrated.lineage(), params.lineage());
    assert_eq!(*migrated.get(renamed.model().amount)?, 42);
    assert_eq!(*migrated.get(renamed.model().unaffected)?, 8);
    assert_eq!(migrated.param_revision(renamed.model().optional)?, None);

    let mut legacy = serde_json::to_value(&params)?;
    legacy.as_object_mut().unwrap().remove("modules").unwrap();
    for param in legacy["params"].as_object_mut().unwrap().values_mut() {
        param.as_object_mut().unwrap().remove("owner").unwrap();
    }
    let legacy: ParamState = serde_json::from_value(legacy)?;
    assert!(matches!(
        legacy.clone().migrate_saved(renamed.graph()),
        Err(Error::State(message)) if message.contains("lacks owner contracts")
    ));
    let restored = legacy.migrate_saved(old.graph())?;
    assert_eq!(*restored.get(old.model().amount)?, 42);
    assert_eq!(restored.param_revision(old.model().optional)?, None);
    Ok(())
}

#[test]
fn typed_initializer_must_preserve_an_explicit_clear_of_an_incompatible_param() -> Result<()> {
    let engine = Engine::new();
    let previous = engine.create::<OwnedParam>(OwnerConfig::default())?;
    let upgrade_owner = |config: &mut OwnerConfig| {
        config.owner_version = 2;
        Ok(())
    };
    assert!(
        engine
            .reconfigure(&previous, upgrade_owner, |_| Ok(()))
            .is_err()
    );
    let cleared = engine
        .reconfigure(&previous, upgrade_owner, |tx| tx.clear(tx.model().amount))
        .unwrap_or_else(|error| {
            panic!("the explicit replacement with missing state failed: {error}")
        });
    assert_eq!(cleared.param_version(cleared.model().amount)?, None);
    assert_eq!(*previous.get(previous.model().amount)?, 7);
    let amount = cleared.graph().node_id(cleared.model().amount)?.clone();
    let readiness = cleared.readiness(Targets::new().with(cleared.model().output))?;
    assert_eq!(readiness.missing, [amount.clone()].into());
    assert!(matches!(
        cleared.check_complete(),
        Err(Error::Incomplete { missing, pending }) if missing == [amount] && pending == ["bounds"]
    ));

    let set = engine.reconfigure(&previous, upgrade_owner, |tx| tx.set(tx.model().amount, 20))?;
    let reset = engine.reconfigure(&previous, upgrade_owner, |tx| tx.reset(tx.model().amount))?;
    assert_eq!(*set.get(set.model().amount)?, 20);
    assert_eq!(*reset.get(reset.model().amount)?, 7);
    assert_ne!(
        reset.param_version(reset.model().amount)?,
        previous.param_version(previous.model().amount)?
    );
    set.check_complete()?;
    reset.check_complete()?;
    Ok(())
}

#[test]
fn typed_initializer_validates_clears_and_keeps_the_original_on_failure() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<OwnedParam>(OwnerConfig::default())?;
    let base = engine.edit(&base, |tx| tx.set(tx.model().amount, 42))?;
    let old_version = base.param_version(base.model().amount)?;
    let unaffected_version = base.param_version(base.model().unaffected)?;
    let recorded = engine.evaluate(&base, base.model().output)?;
    let configure = |config: &mut OwnerConfig| {
        config.owner_version = 2;
        config.require_amount = true;
        Ok(())
    };
    let session = graphwright::Session::new(base.clone());
    let result = engine.reconfigure(&base, configure, |tx| tx.clear(tx.model().amount));
    assert!(matches!(
        result,
        Err(Error::Validation(rules)) if rules.len() == 1 && rules[0].path == "amount_required"
    ));
    let active = session.snapshot()?;
    assert_eq!(active.id(), base.id());
    assert_eq!(*active.get(active.model().amount)?, 42);
    assert_eq!(active.param_version(active.model().amount)?, old_version);
    assert_eq!(*active.get(active.model().unaffected)?, 3);
    assert_eq!(
        active.param_version(active.model().unaffected)?,
        unaffected_version
    );

    let repaired = engine.reconfigure(&base, configure, |tx| {
        tx.clear(tx.model().amount)?;
        tx.set(tx.model().unaffected, 0)
    })?;
    assert_eq!(repaired.param_version(repaired.model().amount)?, None);
    assert_eq!(*repaired.get(repaired.model().unaffected)?, 0);
    session.commit(base.id(), repaired)?;
    assert_eq!(*recorded.get(base.model().output)?, 45);
    Ok(())
}
