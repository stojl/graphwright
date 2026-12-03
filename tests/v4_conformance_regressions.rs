//! Public-API regressions discovered by the independent v4 audit.
//! All regressions run in the ordinary workspace suite.

use graphwright::audit::Status;
use graphwright::engine::{ExecutionSettings, MigrationRegistry, Outcome};
use graphwright::graph::{Module, NodeOptions, ParamOptions};
use graphwright::{
    Engine, Error, Graph, GraphBuilder, LiveHistory, ModelDefinition, Node, Param, Result, Targets,
    module,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn double(value: &i64) -> i64 {
    value * 2
}

fn triple(value: &i64) -> i64 {
    value * 3
}

struct Kernel {
    result: Node<i64>,
}

impl ModelDefinition for Kernel {
    type Config = bool;

    fn build(builder: &mut GraphBuilder, alternate: bool) -> Result<Self> {
        builder.build_version("kernel-build-2026-12-03");
        let root = builder.root("kernel", "Kernel", "kernel")?;
        let source = builder.param(
            &root,
            "source",
            "source",
            Some(7_i64),
            ParamOptions::default(),
        )?;
        let implementation: fn(&i64) -> i64 = if alternate { triple } else { double };
        let result = builder.compute(
            &root,
            "result",
            NodeOptions::new("scale@1"),
            (source,),
            implementation,
        )?;
        Ok(Self { result })
    }
}

#[test]
fn changed_function_pointer_cannot_reuse_old_result() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<Kernel>(false)?;
    assert_eq!(
        *engine
            .evaluate(&original, original.model().result)?
            .get(original.model().result)?,
        14
    );
    let alternative = engine.reconfigure(
        &original,
        |method| {
            *method = true;
            Ok(())
        },
        |_| Ok(()),
    )?;
    let target = alternative.model().result;
    let clean = Engine::with_cache_capacity(0).evaluate(&alternative, target)?;
    assert_eq!(*clean.get(target)?, 21);
    let incremental = engine.evaluate(&alternative, target)?;
    assert_eq!(
        (
            *incremental.get(target)?,
            incremental.record(target)?.outcome
        ),
        (21, Outcome::Evaluated)
    );
    Ok(())
}

struct ConfiguredConstant {
    value: Node<bool>,
}

impl ModelDefinition for ConfiguredConstant {
    type Config = Option<f64>;

    fn build(builder: &mut GraphBuilder, config: Self::Config) -> Result<Self> {
        let root = builder.root("constant", "Constant", "configured-constant")?;
        let value = builder.constant(
            &root,
            "value",
            "value",
            config.is_some(),
            NodeOptions::new("constant@1"),
        )?;
        Ok(Self { value })
    }
}

#[test]
fn strict_restore_does_not_turn_present_configuration_into_absence() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<ConfiguredConstant>(Some(f64::INFINITY))?;
    // An unsupported representation may be rejected explicitly at either boundary.
    let Ok(saved) = engine.save(&original) else {
        return Ok(());
    };
    let Ok(restored) = engine.restore::<ConfiguredConstant>(&saved) else {
        return Ok(());
    };
    let value = restored.model().value;
    let before = original.model().value;
    assert_eq!(
        engine.evaluate(&restored, value)?.get(value)?,
        engine.evaluate(&original, before)?.get(before)?,
        "strict persistence changed {:#?} to {:#?}",
        original.config(),
        restored.config(),
    );
    assert!(restored.config().is_some_and(f64::is_infinite));
    Ok(())
}

fn entry(builder: &mut GraphBuilder, parent: &Module, name: &str) -> Result<Param<i64>> {
    builder.param(parent, "amount", name, Some(12), ParamOptions::default())
}

struct VersionedParam {
    value: Param<i64>,
}

impl ModelDefinition for VersionedParam {
    type Config = u32;

    fn build(builder: &mut GraphBuilder, version: u32) -> Result<Self> {
        let root = builder.root("model", "Model", "model")?;
        let account = builder.module(&root, "account", "account", "account")?;
        builder.module_schema_version(&account, version)?;
        let value = entry(builder, &account, "amount")?;
        builder.validate_candidate(&account, "nonnegative", (value,), |amount: &i64| {
            (*amount >= 0).then_some(()).ok_or("negative amount")
        })?;
        Ok(Self { value })
    }
}

#[test]
fn refresh_rejects_an_incompatible_module_contract() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<VersionedParam>(1)?;
    let candidate = engine.reconfigure_with(
        &old,
        |version| {
            *version = 2;
            Ok(())
        },
        |migration| {
            let id = old.graph().node_id(old.model().value)?;
            let target = migration.candidate().rebind_param(id)?;
            migration.set(target, 120_i64)
        },
        |_| Ok(()),
    )?;
    assert_eq!(*candidate.get(candidate.model().value)?, 120);
    assert!(
        candidate
            .graph()
            .refresh_param(old.graph(), old.model().value)
            .is_err()
    );
    let unrelated = engine.create::<VersionedParam>(1)?;
    assert!(matches!(
        old.refresh_param(&unrelated, unrelated.model().value),
        Err(Error::Query(message)) if message.contains("lineage")
    ));
    Ok(())
}

#[test]
fn candidate_initializer_can_replace_an_incompatible_slot() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<VersionedParam>(1)?;
    let candidate = engine.reconfigure(
        &old,
        |version| {
            *version = 2;
            Ok(())
        },
        |tx| {
            assert!(tx.get(tx.model().value).is_err());
            tx.set(tx.model().value, 120)
        },
    )?;
    assert_eq!(*candidate.get(candidate.model().value)?, 120);
    assert_eq!(*old.get(old.model().value)?, 12);
    let update = |version: &mut u32| {
        *version = 2;
        Ok(())
    };
    assert!(engine.reconfigure(&old, update, |_| Ok(())).is_err());
    assert!(matches!(
        engine.reconfigure(&old, update, |tx| tx.set(tx.model().value, -1)),
        Err(Error::Validation(_))
    ));
    assert_eq!(*old.get(old.model().value)?, 12);
    Ok(())
}

struct EvolvingAccounts<const VERSION: u32>;

impl<const VERSION: u32> ModelDefinition for EvolvingAccounts<VERSION> {
    type Config = bool;
    const SCHEMA_VERSION: u32 = VERSION;

    fn build(builder: &mut GraphBuilder, has_account: bool) -> Result<Self> {
        let root = builder.root("accounts", "Accounts", "accounts")?;
        if has_account {
            let account = builder.module(&root, "retired", "retired", "account")?;
            entry(builder, &account, "amount")?;
            builder.compute(
                &root,
                "headcount",
                NodeOptions::new("headcount@1"),
                (),
                || 1_i64,
            )?;
        }
        Ok(Self)
    }
}

#[test]
fn upgrading_a_removed_account_retires_its_key() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<EvolvingAccounts<1>>(true)?;
    let saved = engine.save(&original)?;
    let old_id = original
        .graph()
        .description()
        .find("retired.amount")
        .unwrap()
        .clone();
    let mut registry = MigrationRegistry::default();
    registry.register("accounts", 1, 2, move |draft| {
        draft.configuration = false.into();
        draft.remove(&old_id)?;
        Ok(())
    })?;
    let upgrade = engine.upgrade::<EvolvingAccounts<2>>(&saved, &registry)?;
    assert_eq!(upgrade.report.obsolete.len(), 1);
    assert_eq!(saved.params.len(), 1);
    let upgraded = engine.restore::<EvolvingAccounts<2>>(&upgrade.scenario)?;
    let original_module = original
        .graph()
        .description()
        .find_module("retired")
        .unwrap();
    let original_computation = original.graph().description().find("headcount").unwrap();
    assert!(
        engine
            .reconfigure(
                &upgraded,
                |config| {
                    *config = true;
                    Ok(())
                },
                |_| Ok(())
            )
            .is_err()
    );
    let readd = |config: &mut bool| {
        *config = true;
        Ok(())
    };
    assert!(matches!(
        engine.reconfigure_with(&upgraded, readd, |migration| migration.restore_module(original_module), |_| Ok(())),
        Err(Error::State(message)) if message.contains("retired node identity") && message.contains("headcount")
    ));
    let restored = engine.reconfigure_with(
        &upgraded,
        readd,
        |migration| {
            migration.restore_module(original_module)?;
            migration.restore_node(original_computation)
        },
        |_| Ok(()),
    )?;
    assert!(
        restored
            .graph()
            .description()
            .find("retired.amount")
            .is_some()
    );
    assert!(restored.graph().description().find("headcount").is_some());
    let param = saved.params[0].clone();
    let original_module = original_module.clone();
    let original_computation = original_computation.clone();
    registry.register("accounts", 2, 3, move |draft| {
        draft.configuration = true.into();
        draft.restore_node(original_computation.clone());
        draft.restore_module(original_module.clone());
        draft.add(param.clone())
    })?;
    let recovered = engine.upgrade::<EvolvingAccounts<3>>(&upgrade.scenario, &registry)?;
    assert_eq!(recovered.report.identities.restored_nodes.len(), 1);
    let state = engine.restore::<EvolvingAccounts<3>>(&recovered.scenario)?;
    assert!(state.graph().description().find("headcount").is_some());
    Ok(())
}

module! {
    ValidationScope() {
        param a: i64;
        param b: i64 = 10;
        validate bounds = valid_bounds(a, b);
        param isolated: i64 = 20;
        pub node unrelated: i64 = double(isolated);
    }
}

fn valid_bounds(low: &i64, high: &i64) -> std::result::Result<(), &'static str> {
    if low <= high {
        Ok(())
    } else {
        Err("invalid bounds")
    }
}

#[test]
fn unrelated_request_omits_pending_validation() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<ValidationScope>(())?;
    assert_eq!(scenario.pending_validations(), ["bounds"]);
    let computed = engine.evaluate(&scenario, scenario.model().unrelated)?;
    assert!(computed.snapshot().pending_validations.is_empty());
    Ok(())
}

#[test]
fn late_incoming_port_cannot_shadow_a_validator_path() {
    let built = Graph::build(|builder| {
        let root = builder.root("root", "Root", "root")?;
        let low = builder.param(&root, "low", "low", Some(1_i64), ParamOptions::default())?;
        let high = builder.param(&root, "high", "high", Some(2_i64), ParamOptions::default())?;
        builder.validate_candidate(&root, "bounds", (low, high), valid_bounds)?;
        let port = builder.incoming::<i64>(&root, "bounds")?;
        builder.bind(port, low)
    });
    assert!(built.is_err());
}

#[test]
fn evidence_only_comparison_identifies_a_changed_param_version() -> Result<()> {
    let engine = Engine::new();
    let old = engine.create::<VersionedParam>(1)?;
    let new = engine.edit(&old, |tx| tx.set(tx.model().value, 23))?;
    let id = old.graph().node_id(old.model().value)?;
    let before = engine.run_all(&old)?.snapshot().evidence_only();
    let after = engine.run_all(&new)?.snapshot().evidence_only();
    let difference = &before.compare(&after)?.nodes[id];
    assert_eq!(difference.status, Status::Unavailable);
    assert!(difference.param_changed);
    assert_eq!(difference.param_occurrence_changed, Some(true));
    let equal = engine.edit(&old, |tx| tx.set(tx.model().value, 12))?;
    let report = engine.run_all(&old)?.compare(&engine.run_all(&equal)?)?;
    assert_eq!(report.nodes[id].status, Status::Equal);
    assert_eq!(report.nodes[id].param_occurrence_changed, Some(true));
    let missing = engine.edit(&old, |tx| tx.clear(tx.model().value))?;
    let missing = engine.run_all(&missing)?.snapshot().evidence_only();
    assert_eq!(
        before.compare(&missing)?.nodes[id].param_occurrence_changed,
        Some(true)
    );
    let unrelated = engine.create::<VersionedParam>(1)?;
    let unrelated = engine.run_all(&unrelated)?.snapshot().evidence_only();
    assert!(before.compare(&unrelated).is_err());
    let aligned =
        before.compare_with(&unrelated, None, graphwright::audit::Alignment::StableKeys)?;
    assert_eq!(aligned.nodes[id].param_occurrence_changed, None);
    Ok(())
}

#[test]
fn live_reset_without_default_rejects_the_transaction() -> Result<()> {
    let (graph, param) = Graph::build(|builder| {
        let root = builder.root("root", "Root", "root")?;
        builder.param::<i64>(&root, "source", "source", None, ParamOptions::default())
    })?;
    let live = LiveHistory::new(graph)?;
    live.transaction(|tx| tx.set(param, 42))?;
    assert!(live.transaction(|tx| tx.reset(param)).is_err());
    assert_eq!(*live.view().scenario.get(param)?, 42);
    Ok(())
}

static CALLS: AtomicUsize = AtomicUsize::new(0);

fn counted_double(value: &i64) -> i64 {
    CALLS.fetch_add(1, Ordering::Relaxed);
    double(value)
}

module! {
    Counted() {
        pub param source: i64 = 6;
        pub param unused: i64 = 1;
        pub node result: i64 = counted_double(source);
    }
}

#[test]
fn cache_reuse_is_measured_across_branch_context_and_retention_boundaries() -> Result<()> {
    let engine = Engine::with_cache_capacity(2);
    let base = engine.create::<Counted>(())?;
    let output = base.model().result;
    let settings = |precision| ExecutionSettings {
        context: [("precision".to_owned(), serde_json::json!(precision))].into(),
    };
    let evaluate = |scenario, precision| {
        engine.evaluate_with_settings(scenario, Targets::new().with(output), settings(precision))
    };
    let old = evaluate(&base, 1)?;
    assert_eq!(*old.get(output)?, 12);
    let independent = engine.edit(&base, |tx| tx.set(tx.model().unused, 9))?;
    let reused = evaluate(&independent, 1)?;
    assert_eq!(*reused.get(output)?, 12);
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(
        reused
            .record(output)?
            .provenance
            .as_ref()
            .unwrap()
            .execution,
        old.snapshot().id
    );
    assert_eq!(*evaluate(&independent, 2)?.get(output)?, 12);
    assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    let changed = engine.edit(&base, |tx| tx.set(tx.model().source, 7))?;
    assert_eq!(*evaluate(&changed, 2)?.get(output)?, 14);
    assert_eq!(CALLS.load(Ordering::Relaxed), 3);
    assert_eq!(*evaluate(&base, 1)?.get(output)?, 12);
    assert_eq!(CALLS.load(Ordering::Relaxed), 4);
    assert_eq!(*old.get(output)?, 12);
    Ok(())
}

#[path = "../examples/portfolio/model.rs"]
mod portfolio;

#[test]
fn portfolio_rejects_invalid_discount_in_the_domain_constructor_and_restore_codec() -> Result<()> {
    use graphwright::persistence::ParamRecordState;
    use portfolio::{Portfolio, Rate};

    let engine = Engine::new();
    let initial = engine.create::<Portfolio>(portfolio::groups(1, 1))?;
    assert!(Rate::from_fraction(0.26).is_err());
    let discount = initial.model().market.discount;
    let id = initial.graph().node_id(discount)?;
    let mut saved = engine.save(&initial)?;
    let record = saved
        .params
        .iter_mut()
        .find(|record| &record.id == id)
        .unwrap();
    record.state = ParamRecordState::Present(serde_json::json!(0.26));
    assert!(
        matches!(engine.restore::<Portfolio>(&saved), Err(Error::Serialization(error)) if error.to_string().contains("rate must be between"))
    );
    assert_eq!(initial.get(discount)?, &Rate::from_fraction(0.05).unwrap());
    Ok(())
}

#[test]
fn missing_migration_paths_and_duplicate_destinations_leave_state_unpublished() -> Result<()> {
    let engine = Engine::new();
    let original = engine.create::<EvolvingAccounts<1>>(true)?;
    let artifact = engine.save(&original)?;
    let unchanged = serde_json::to_value(&artifact)?;
    let mut registry = MigrationRegistry::default();
    registry.register("accounts", 1, 2, |_| Ok(()))?;
    assert!(
        matches!(engine.upgrade::<EvolvingAccounts<3>>(&artifact, &registry), Err(Error::State(message)) if message.contains("no registered migration path"))
    );
    let param = artifact.params[0].clone();
    registry.register("accounts", 2, 3, move |draft| draft.add(param.clone()))?;
    assert!(
        matches!(engine.upgrade::<EvolvingAccounts<3>>(&artifact, &registry), Err(Error::State(message)) if message.contains("duplicate migration destination"))
    );
    assert_eq!(serde_json::to_value(&artifact)?, unchanged);
    assert_eq!(
        engine.restore::<EvolvingAccounts<1>>(&artifact)?.config(),
        &true
    );
    Ok(())
}

#[test]
fn a_second_definition_is_rejected_with_the_node_path() {
    let error = Graph::build(|builder| {
        let root = builder.root("root", "Root", "root")?;
        let child = builder.module(&root, "child", "child", "child")?;
        let source = entry(builder, &child, "amount")?;
        let node = builder.reserve(&child, "net", "net", NodeOptions::new("net@1"))?;
        builder.define(node, (source,), double)?;
        builder.define(node, (source,), triple)
    });
    assert!(
        matches!(error, Err(Error::Build(message)) if message.contains("multiple definitions for child.net"))
    );
}

#[test]
fn two_typed_session_writers_cannot_publish_from_the_same_base() -> Result<()> {
    use graphwright::Session;
    use std::{sync::Barrier, thread};

    let engine = Engine::new();
    let base = engine.create::<VersionedParam>(1)?;
    let source = base.model().value;
    let session = Session::new(base.clone());
    let first = engine.edit(&base, |tx| tx.set(source, 40))?;
    let second = engine.edit(&base, |tx| tx.set(source, 50))?;
    let start = Barrier::new(2);
    let wins = thread::scope(|scope| {
        let publish = |candidate| {
            start.wait();
            session.commit(base.id(), candidate)
        };
        let left = scope.spawn(move || publish(first));
        let right = scope.spawn(move || publish(second));
        [left.join().unwrap(), right.join().unwrap()]
    });
    assert_eq!(wins.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        wins.iter()
            .filter(|result| matches!(result, Err(Error::Conflict(_))))
            .count(),
        1
    );
    assert_eq!(*base.get(source)?, 12);
    assert!([40, 50].contains(session.snapshot()?.get(source)?));
    Ok(())
}

struct AccountView {
    amount: Param<i64>,
    published: Node<i64>,
    published_alias: Node<i64>,
}

impl ModelDefinition for AccountView {
    type Config = bool;

    fn build(builder: &mut GraphBuilder, renamed: bool) -> Result<Self> {
        let root = builder.root("view", "View", "account-view")?;
        let name = if renamed { "principal" } else { "amount" };
        let amount = entry(builder, &root, name)?;
        let published = builder.compute(
            &root,
            "result",
            NodeOptions::new("scale@1"),
            (amount,),
            double,
        )?;
        let published_alias = builder.alias(&root, "public", "public", true)?;
        builder.bind(published_alias, published)?;
        Ok(Self {
            amount,
            published,
            published_alias,
        })
    }
}

#[test]
fn a_stable_key_survives_source_rename_and_aliases_remain_canonical() -> Result<()> {
    let engine = Engine::new();
    let base = engine.create::<AccountView>(false)?;
    let before = engine.run_all(&base)?;
    let changed = engine.reconfigure(
        &base,
        |name| {
            *name = true;
            Ok(())
        },
        |_| Ok(()),
    )?;
    let after = engine.run_all(&changed)?;
    let model = changed.model();
    let id = changed.graph().node_id(model.amount)?;
    assert_eq!(base.graph().description().find("amount"), Some(id));
    assert_eq!(changed.graph().description().find("principal"), Some(id));
    assert_eq!(
        base.param_version(base.model().amount)?,
        changed.param_version(model.amount)?
    );
    assert_eq!(
        changed.graph().node_id(model.published)?,
        changed.graph().node_id(model.published_alias)?
    );
    assert_eq!(
        after.record(model.published_alias)?.outcome,
        Outcome::Reused
    );
    assert_eq!(*after.get(model.published_alias)?, 24);
    let comparison = before.compare(&after)?;
    assert!(comparison.matches());
    assert_eq!(comparison.nodes.len(), 2);
    assert!(comparison.nodes[id].metadata_changed);
    Ok(())
}
