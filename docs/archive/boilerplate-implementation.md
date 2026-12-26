# Graphwright boilerplate reduction

Started from commit `2e5a9d33917af982041c6d301e8e5fdbec379cd3`. The workspace baseline passed 129 tests, including the original workforce save and restore test. Its saved JSON was copied before the test removed its temporary file. The fixture contains an edited budget and company code, three edited headcounts, reordered Northwind groups, a removed group recorded in the tombstones, and the saved `operations` choice that the updated directory retires. [Legacy fixture](../../apps/graphwright-demo/tests/fixtures/workforce-v1.json)

## Implementation checklist

- [x] Record the baseline commit, test run, source counts and native visuals. Capture and round-trip a representative legacy artifact.
- [x] Add checked workforce values, opt-in codec registration, macro root and module schema options, descriptive metadata and construction defaults.
- [x] Implement and test explicit legacy migration, strict restore and failed-open retention.
- [x] Add keyed configuration, named collection entries and configuration-only commands.
- [x] Add the captured rendering context and stable traversal through native layouts.
- [x] Add default and custom bindings, typed tuple forms and coherent multi-input presentation.
- [x] Add explicit collection sources and reusable structural controls. Preserve keyboard reordering and focused drafts.
- [x] Add host construction, file controls and projected refresh and retry. Use them in the workforce demo.
- [x] Document the APIs and migration policy. Compile the minimal example, run the regression gates and record the results.
- [x] Delete the workforce root wrapper, handwritten registration, validation declarations and initialization transaction.
- [x] Delete redundant configuration searches, structural command factories and file, refresh and retry wiring. Recheck the cleaned implementation.

## Physical lines

The counts include every production source file for the workforce executable and exclude its tests. The sample executable adds 36 lines separately.

| Workforce code | Baseline | Current |
| --- | ---: | ---: |
| Domain types, model and defaults | 142 | 300 |
| Native layout, widgets and editor opt-ins | 157 | 217 |
| Directory simulator | 49 | 59 |
| Routine coordination | 317 | 64 |
| Legacy migration | 0 | 120 |
| **Total** | **665** | **760** |

Routine coordination dropped by 253 lines, about 80%. The total grew by 95 lines. Checked domain types, explicit artifact migration and native layout callbacks account for the difference. Initial groups now receive headcount eight from configuration in the construction step. Added groups receive one. The narrative line target of 325–400 was a stretch target and was missed.

The totals come from physical lines in the executable sources. For the breakdown, the baseline domain slices are `model.rs` lines 16–53, 76–135 and 185–228. The simulator is lines 136–184. The rest of the baseline model contributes 155 coordination lines. The main-file coordination slices are 39–70, 86–126, 142–169, 181, 193–196, 203–209, 218–223, 230–243, 247–258 and 262–278. In the revised app, `model.rs` and `domain.rs` are the domain, `directory.rs` is the simulator, and `migration.rs` is migration. Routine coordination covers `main.rs` lines 42–67, 86–87, 91–98, 144–145, 158–164, 178, 184–191, 199 and 205–213. The remaining main-file lines are presentation. [Workforce source](../../apps/graphwright-demo/src) · [Minimal example](../../apps/graphwright-demo/examples/minimal.rs)

## Persistence

Workforce Open recognizes model schema 1 with configuration schema `workforce-plan-configuration@1` and runs `Engine::upgrade_with_policy` with `RequireComplete`. The versioned migration converts legacy configuration to keyed lists and transforms the four saved numeric parameter records through the checked decoders. The restored plan keeps its committed values, member order, module and node IDs, lineage and retired IDs. The next Save writes model schema 2 with the new configuration and numeric schemas. Strict restore checks those schemas directly. A rejected or unreadable file leaves the active plan available.

The fixture's budget remains 1625. Northwind's Office and Field teams remain in that order with headcounts 34 and 21. Atlas retains the saved `operations` selection when the directory reports it unavailable. Tests check the full saved parameter and module inventories, values, order, lineage, tombstones and rejection of invalid legacy budget, headcount and company code. [Migration implementation](../apps/graphwright-demo/src/migration.rs) · [Workforce tests](../../apps/graphwright-demo/src/tests.rs)

## Behavior and verification

- The ready workforce screen matched the baseline pixel for pixel in a 1080 × 850 X11 window. During directory refresh, the saved selections stayed visible, selectors were disabled and independent allocations stayed current. [Ready screen](../research/experiments/boilerplate-native/ready.png) · [Baseline refresh](../research/experiments/boilerplate-native/baseline-refresh-pending.png) · [Current refresh](../research/experiments/boilerplate-native/refresh-pending.png)
- The native walkthrough covered group addition and removal, Alt+Down with a draft, typing after reorder, invalid Apply, save of committed values, New, Open, failed Open, offline refresh and successful Retry. It also checked that opening legacy JSON showed the edited workforce values while directory acquisition was still pending. [Focused draft after reorder](../research/experiments/boilerplate-native/reorder-draft.png) · [Rejected draft](../research/experiments/boilerplate-native/invalid-draft.png) · [Legacy plan while pending](../research/experiments/boilerplate-native/legacy-pending.png) · [Legacy plan when ready](../research/experiments/boilerplate-native/legacy-ready.png)
- The workspace suite covers typed constructors and codecs, macro roots and collisions, keyed order and identity, occurrence conflicts, obsolete completions, multi-pass submission, and post-edit saving. The facade tests use gated directory reads to check coherent tuples, deduplicated demand, pending and historical values, stale commands, custom native widgets, and projected actions with edits in the same frame. [Core authoring tests](../../tests/authoring.rs) · [Egui tests](../../crates/graphwright-egui/src/tests_model_ui.rs) · [Session lifecycle tests](../../crates/graphwright-session/tests/lifecycle.rs)

| Gate | Result |
| --- | --- |
| `cargo fmt --all -- --check` | Pass |
| `cargo check --locked --workspace --all-targets` | Pass, including both native executables |
| `cargo test --locked --workspace` | 138 passed |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Pass |
| `cargo check --locked -p graphwright` | Pass |
| `cargo run --locked -p graphwright-demo` | Native X11 walkthrough passed |

Builds used Rust 1.100.1 with debug symbols and incremental compilation disabled to fit the workspace disk. Tuple forms and multi-input presentations support one to four handles per tuple. Compiled members in the same collection still require distinct readable names under the graph's module path rules. Generic actions require an explicit one-to-one configuration source. Refresh invalidates its targets, while Retry acts only on failures on the captured revision. After a successful frame edit, demand is collected again from the next revision.
