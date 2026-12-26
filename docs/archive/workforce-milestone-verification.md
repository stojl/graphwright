# Workforce milestone verification

The comparison uses baseline revision `4ca7f7b` and the workforce milestone worktree on the same x86-64 Linux host with Rust 1.100.1 and egui 0.34.3. Native captures are from the actual 1080 × 850 eframe window on X11. [Milestone plan](../graphwright-improvement-plan.md) · [UI design](https://github.com/stojl/graphwright/blob/11ea526352b6f1d02067c4e2a4e1e2148d14bd0d/graphwright-ui-api-design-v3.md) · [Research](../research/related-projects.md)

## Exit checks

| Phase | Evidence |
| --- | --- |
| 0. Baseline | The new department readiness regression failed on the first budget edit with `Missing` and an available historical value. A second demand returned the same choices with zero additional reads. The gated trace showed the cheap operation completing before the slow one started and staying unpublished until that gate opened. A later cheap request also waited. Two budget edits during a held lookup caused a second read for the same key. The native trace captured the disabled selector transition and the draft following the reordered row. [Probe](../research/experiments/graphwright-probe/src/main.rs) · [UI regressions](../../crates/graphwright-egui/src/tests.rs) |
| 1. Current results | The candidate publishes verified values with the scenario. Core tests cover ordered and repeated arguments, reordered aggregates, retired nodes, constants, operation signatures, resource context, lineage, branch mapping, active and inactive inputs, and insufficient intermediate evidence. The eviction test clears the engine cache, obtains a different value in an independent execution, then verifies that the interactive consumer still uses the original value occurrence and producer. A session test completes the lookup while an edit is preparing its candidate and checks the published provenance. [Core reuse tests](../../tests/retained_results.rs) · [Session lifecycle tests](../../crates/graphwright-session/tests/lifecycle.rs) |
| 2. Scheduling | In the gated tests, cheap work becomes ready before release in both request orders. A two-request comparison using the ordinary executor acquires the shared input twice and returns different values. The session's bounded workers share the full key and park requests behind a held dependency, freeing a worker for independent demand. Consumers observe one acquisition, one value occurrence and one producer. Tests cover failure, retry, queue saturation, two superseding edits, refresh, same-file reopen, same-scenario replacement, late delivery and shutdown. [Session lifecycle tests](../../crates/graphwright-session/tests/lifecycle.rs) |
| 3. Commands | One captured view supplies compatible typed writes, structural edits, initialization and refresh to a single candidate. Tests cover a combined structure, edit, refresh and Save, replay from an old draft occurrence, conflicting editors, editing a removed target, validation failure, and failed Open and Save. A two-pass egui click commits one edit and adds one group. A rejected frame preserves drafts and still requests current results. [Session commands](../../crates/graphwright-session/src/command.rs) · [UI regressions](../../crates/graphwright-egui/src/tests.rs) |
| 4. Controls | The same binding drives native text, selector and slider controls. A two-input section reveals coherent current data only after both inputs resolve. The stacked and two-column geometry checks pass within 1 px across missing, pending, current, historical, failed and dirty views, with viewport widths of 254, 399, 400, 401 and 860 px. Controlled egui input time produces zero spinner frames for fast completion, a spinner after 180 ms of slow work, and zero spinner frames or demand notifications after settlement. Focus and drafts follow a reordered group, and deleting or reopening clears inapplicable state. [UI regressions](../../crates/graphwright-egui/src/tests.rs) |
| 5. Demo | The standard frame integration handles New, Open, Save, Add, Remove, reordering, typed edits, Refresh and Retry. Native input, visible transitions and the saved artifact were checked through the walkthrough below. The same render functions handle a fresh or restored model. [Workforce demo](../../apps/graphwright-demo/src/main.rs) · [Artifact round-trip](../../apps/graphwright-demo/src/model.rs) |

## Measurements

The 50 ms hold is a timing comparison window. The correctness tests use channel releases, operation counters and captured views. The measurements use unoptimized builds with debug information disabled. Repaint requests count session wake callbacks, separate from rendered frames. RSS includes runtime and allocator memory.

| Measure | Baseline | Workforce milestone |
| --- | ---: | ---: |
| Cheap publication, same batch | 50.31 ms | 0.30 ms |
| Cheap publication, later request | 50.35 ms | 0.16 ms |
| Directory demotions during 128 budget edits | 128 | 0 |
| Directory acquisitions across the trace | 4 | 3 |
| Session repaint requests across the trace | 535 | 151 |
| Peak queued targets, small gated fixture | 2 | 2 |
| Peak active requests, small gated fixture | 1 | 3 |
| Peak process RSS, small gated fixture | 5,060 KiB | 5,376 KiB |
| Budget commit p50 / p95 | 10.7 / 11.4 µs | 23.8 / 25.5 µs |
| 512-group unrelated commit p50 / p95 | 2.52 / 3.67 ms | 7.49 / 8.10 ms |
| 512-group peak queued targets | 512 | 128 |
| 512-group settled process RSS | 10,704 KiB | 16,444 KiB |
| Settled egui layout render p50 / p95 | 486 / 580 µs | 728 / 824 µs |
| Same layout fixture, following-control y positions | 22, 57.3, 78.3, 96.3 px | 22, 65, 86, 107 px |

The large fixture settles 512 allocation targets and edits an unrelated parameter 32 times. Baseline queue counts follow the number of unique targets inserted under the enqueue lock before its worker can dequeue. The new scheduler reported its sampled peaks directly. The shared-dependency gate with two workers reached two active requests and three queued targets, with one actual acquisition. The larger commit, render and memory costs are visible in the measurements. Per-target completions retain visited evidence, with skipped records materialized on inspection. [Probe](../research/experiments/graphwright-probe/src/main.rs) · [Scheduler tests](../../crates/graphwright-session/tests/lifecycle.rs)

Run the probe with `--features scheduler-stats` in the milestone worktree. Pass `--large` after `--` for the large collection. Copy the probe to the same relative path in a baseline checkout and pass `--baseline` without the feature. Set `GRAPHWRIGHT_MEASURE_LAYOUT=1` and run the existing `drafts_and_computation_states_keep_following_controls_in_place` test with `--nocapture` for layout timings. The baseline uses the same timing loop around its existing ready layout.

## Native walkthrough

- On the baseline, the ready view showed enabled selectors. Editing Northwind's code with a draft present disabled Atlas's unrelated selector and left allocations labeled as loading. The original pointer reorder carried the draft to its keyed row. [Ready baseline](../research/experiments/workforce-native/baseline-ready.png) · [Held baseline](../research/experiments/workforce-native/baseline-budget-edit-held.png) · [Baseline draft](../research/experiments/workforce-native/baseline-reordered-field-draft.png)
- On the milestone build, budget edits to 1450, 1550 and 1600 and headcount edits to 9, 10 and 12 kept ready choices enabled. The native field rejected a malformed headcount draft. Selecting Finance persisted through subsequent changes. With Northwind's read held, the 1700 budget and all allocations were visible and the independent Atlas selector stayed enabled. [Invalid draft](../research/experiments/workforce-native/final-invalid-draft.png) · [Held lookup](../research/experiments/workforce-native/final-company-and-budget-held.png)
- Offline followed by Refresh kept existing selections and showed historical feedback during the delay and a directory error on failure. Switching to Standard and invoking Retry restored choices. Updated followed by Refresh made Operations unavailable where it remained the committed selection. [Offline failure](../research/experiments/workforce-native/final-offline-failed.png) · [Unavailable restored choice](../research/experiments/workforce-native/final-reopened-settled.png)
- Alt+Down moved the focused Field team below Office team while headcount was an unsaved `15`. Typing `6` after reordering edited the same draft to `156`. Save during Updated directory work captured headcount `12`, Finance and the keyed order. Open before that work settled cleared the draft and old choices, restored the captured values and displayed fresh choices after the new reads. [Focused draft after reorder](../research/experiments/workforce-native/final-keyboard-reordered-typing.png) · [Reopened during work](../research/experiments/workforce-native/final-reopened-while-held.png)
- Add created a keyed group with headcount 1, verified from the artifact saved through the UI. Remove retired it from the saved structure. New returned to the default plan and Open restored the same edited order and parameters.

## Workspace checks

The workspace checks and native walkthrough passed. Each workspace test configuration passed 129 tests, including 9 doctests. Documentation built with warnings denied.

```sh
cargo +stable fmt --all -- --check
git diff --check
cargo +stable check --locked -p graphwright
cargo +stable check --locked --workspace --all-targets
cargo +stable test --locked --workspace
cargo +stable test --locked --workspace --release
cargo +stable clippy --locked --workspace --all-targets -- -D warnings
cargo +stable test --locked --workspace --doc
RUSTDOCFLAGS='-D warnings' cargo +stable doc --locked --workspace --no-deps
cargo +stable test --locked --workspace --all-features
cargo +stable test --locked --workspace --no-default-features
```

Independent work uses workers with available capacity. When every worker is inside a blocking operation, new demand waits for a slot. The default admits up to 128 targets in the active view and keeps up to 16,384 successful cache entries per model lifetime. A result can pin the realized evidence needed by its consumers beyond ordinary cache eviction.
