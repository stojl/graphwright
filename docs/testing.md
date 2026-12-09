# Test a model

Keep tests at the layer that owns the behavior. Test domain functions with ordinary Rust assertions. Test wiring with typed handles and the graph description. For execution and reuse, assert both the value and the outcome. A matching value alone cannot tell you whether it was recalculated.

This test exercises all three layers. The shared intermediate has two consumers and neither consumer needs to name the other.

```rust
use graphwright::{Engine, Result, engine::Outcome, module};

fn scale(input: &u32) -> u32 { input * 3 }
fn plus_one(input: &u32) -> u32 { input + 1 }
fn plus_two(input: &u32) -> u32 { input + 2 }

module! {
    Totals() {
        pub param input: u32 = 4;
        pub param label: String = "Initial".into();
        pub node subtotal: u32 = scale(input);
        pub node first: u32 = plus_one(subtotal);
        pub node second: u32 = plus_two(subtotal);
    }
}

fn main() -> Result<()> {
    assert_eq!(scale(&6), 18);
    let engine = Engine::new();
    let initial = engine.create::<Totals>(())?;
    let model = initial.model();
    let graph = initial.graph();
    assert_eq!(graph.dependencies(model.first)?, &[graph.node_id(model.subtotal)?.clone()]);
    assert_eq!(graph.consumers(model.subtotal)?.count(), 2);

    let run = engine.evaluate(&initial, (model.first, model.second))?;
    assert_eq!((*run.get(model.first)?, *run.get(model.second)?), (13, 14));
    assert_eq!(run.record(model.subtotal)?.outcome, Outcome::Evaluated);
    assert_eq!(run.record(model.first)?.observations, run.record(model.second)?.observations);

    let edited = engine.edit(&initial, |tx| tx.set(model.label, "Revised".into()))?;
    let warm = engine.evaluate(&edited, model.first)?;
    assert_eq!(warm.record(model.subtotal)?.outcome, Outcome::Reused);
    let saved = engine.save(&edited)?;
    let restored = Engine::new().restore::<Totals>(&saved)?;
    let restored_model = restored.model();
    assert_eq!(restored.get(restored_model.label)?, "Revised");
    assert_eq!(*Engine::new().evaluate(&restored, restored_model.first)?.get(restored_model.first)?, 13);
    Ok(())
}
```

For deterministic models, compare results from an edited scenario against a fresh engine evaluating the same scenario. For models with external observations, inject a fake repository and control when it changes, fails and completes. Assert that an unrelated edit reuses a realization and that explicit invalidation changes the observed version seen by consumers. Distinguish a failed node, a blocked consumer and a skipped independent branch.

To test persistence, round-trip `ScenarioArtifact` and the run archive independently. Compare after dropping all references to the original engine. Test restored inputs, migration diagnostics, raw differences, missing retained evidence and the original baseline bytes. The CLI comparison can run in a separate process.

For the UI, exercise transactions through the captured view and run egui headlessly to verify what editors display. Hold a choices request, restore another active model, then release the old request and verify its values cannot publish. Verify a missing choice in both the editor and a headless resolving node.

| Behavior | Executable coverage |
|---|---|
| Diamond, overlapping selections, unrelated edits, refresh, scope isolation and pinned results | `cargo test --test elegance tuple_demand` |
| Saved model, baseline custody, migration, target resolution, tolerances and comparison after restart | `cargo test --test elegance recorded_runs` |
| Randomized incremental evaluation against a cold oracle | `cargo test --test v4_conformance_oracle` |
| Structural changes, identity and persistence compatibility | `cargo test --test reconciliation --test v4_persistence` |
| Concurrency, failure, refresh and stale delivery | `cargo test --test v4_acquisition` and `cargo test -p graphwright-session --test lifecycle` |
| Draft validation, enum and data-dependent choice restoration, late results and headless missing-record semantics | `cargo test -p graphwright-egui -p graphwright-demo` |
