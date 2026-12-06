# Graphwright — UI boilerplate reduction, phase 2

**Implementation specification**  
**Baseline:** [`cc4b5a02e15d96c15a09448c226fb289d213b172`](https://github.com/stojl/graphwright/commit/cc4b5a02e15d96c15a09448c226fb289d213b172)  
**Primary scope:** `crates/graphwright-egui` and `apps/graphwright-demo`  
**Status:** Proposed; API sketches below are target interfaces, not existing or compiled code.

## 1. Objective

Make native Graphwright applications substantially easier to author without changing their computational or interaction semantics. The next iteration should make the workforce demo read as a description of its interface: which controls, values and collections to present, and how to arrange them.

The previous implementation already solved most computational coordination. Do not redesign that infrastructure. Focus on the remaining native layout adapters, repetitive editor opt-ins, collection presentation and small pieces of application startup plumbing.

The desired experience is inspired by Param and Panel: concise defaults, composable bindings, and an unrestricted escape hatch to native widgets. Graphwright must not become a general-purpose UI framework.

### Baseline and success measures

The [implementation report](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/docs/boilerplate-implementation.md) records an approximately 80% reduction in routine coordination (317 to 64 physical lines), but an increase in native layout, widgets and editor opt-ins (157 to 217 lines). The current demo `main.rs` is 281 lines. The report records 138 passing workspace tests and a native X11 walkthrough; these are repository-reported results, not independently rerun for this specification.

Aim for **150–180 physical lines in the demo's `main.rs`**, with the same functionality and substantially the same appearance. This is a stretch target, not a reason to obscure code, remove functionality or move application-specific boilerplate to another file. Measure total production code as well as `main.rs`; separate domain, migration, simulator, native layout and coordination code in the final report.

## 2. Scope and invariants

Keep the current `Host`, `ModelUi`, `Frame`, `Binding`, `Inputs`, `EditableCollection`, `RowActions`, session and engine architecture. All new conveniences should delegate to those existing mechanisms.

- Domain types continue to own validation through checked constructors, parsing and deserialization. Do not add Graphwright ranges, validation annotations, a constraint DSL or UI-specific model metadata.
- Preserve immutable scenarios, explicit transactions, demand-driven evaluation, stable identities and coherent captured views.
- Do not introduce mutable reactive objects, a second event system, a second dependency engine or a new layout language.
- Retain native egui interoperability, arbitrary custom widgets and all existing low-level APIs unless a separately justified compatibility change is agreed.
- Keep `eframe` optional and outside the headless core. Do not make it a mandatory dependency of the egui adapter solely for a convenience runner.
- Preserve current model/configuration schemas, migration behavior, saved artifacts, simulation behavior and keyboard interactions. No migration should be needed for this UI-only phase.

## 3. Milestone A — make native layout composition natural

### Current problem

`ModelUi::with_ui` is a useful general escape hatch, but the demo repeatedly spells out two closures just to enter a native container. For example, `main.rs` lines 92–98 and 180–193 wrap horizontal layouts; lines 68–76, 129–139 and 168–177 wrap panels, scrolling and frames. The helper `right_controls` (152–156) exists principally to adapt another native layout.

```rust
gw.with_ui(
    |ui, render| ui.horizontal(|ui| render(ui)),
    |gw| {
        gw.refresh_button("Refresh", &departments);
        gw.retry_button("Retry", &departments);
    },
);
```

### Target

```rust
gw.horizontal(|gw| {
    gw.refresh_button("Refresh", &departments);
    gw.retry_button("Retry", &departments);
});
```

Provide a small set of direct adapters on `ModelUi`:

```rust
gw.horizontal(|gw| { /* ... */ });
gw.horizontal_wrapped(|gw| { /* ... */ });
gw.vertical(|gw| { /* ... */ });
gw.with_layout(egui::Layout::right_to_left(egui::Align::Center), |gw| { /* ... */ });
gw.frame(egui::Frame::new().fill(SURFACE), |gw| { /* ... */ });
gw.scroll_area(egui::ScrollArea::vertical().auto_shrink([false, false]), |gw| { /* ... */ });
gw.panel(egui::Panel::left("plan_sidebar"), |gw| { /* ... */ });
gw.central_panel(egui::CentralPanel::default(), |gw| { /* ... */ });
```

These are sketches. Match the exact pinned egui version's types, callback and return contracts. Preserve native response information where meaningful; document any `Option` caused by skipped content. Avoid adding adapters for containers not needed by the demo or a concrete second example.

### Implementation

1. Implement adapters in `crates/graphwright-egui/src/model_ui.rs` (or a small `layout.rs` if warranted), using `with_ui` and the existing captured frame and view.
2. Do not introduce new host captures, demand submissions, widget ID scopes or commits per container. Invoke each content closure at most once per adapter call; native repeated passes remain governed by `Host`.
3. Keep all layout configuration in native egui builders and keep direct access to `gw.ui`. Do not implement CSS, style registries or Graphwright-specific panel/frame builders.
4. Migrate the sidebar, plan and company card to the adapters. Remove `right_controls` if no longer necessary. Keep native styling and explicit spacing where these express actual presentation choices.

### Acceptance

- Ordinary nested containers require one content closure, not two.
- The workforce demo no longer uses `with_ui` for the supported common layouts; the escape hatch remains available and tested.
- Native layout responses, scroll behavior, keyboard focus, stable scopes and multi-pass submission retain existing semantics.
- A test nests multiple adapters and verifies that edits and observed demand reach the same frame and snapshot, with no duplicate command on a discarded pass.

## 4. Milestone B — concise default editors for domain types

### Current problem

`main.rs` lines 241–263 implement the same `DefaultEditor::edit` three times for `Headcount`, `Budget` and `CompanyId`. Each delegates to `editor.text()`. These domain types already implement `Display` and `FromStr`.

### Target

```rust
graphwright_egui::text_editors!(Headcount, Budget, CompanyId);
```

### Implementation

Export a small opt-in macro based on the existing internal `text_editors!` macro in `editors.rs` (lines 136–148). Use hygienic `$crate` references and an accessible egui `Response` path or a documented public alias, so users need no extra imports solely for expansion. Accept Rust type paths and a trailing comma. The expansion must be legal for application-owned types and report ordinary trait-bound errors when parsing or display is unavailable.

The macro generates only `DefaultEditor` implementations. It must not generate parsers, validation, serialization or model registration. Do not implement a blanket `DefaultEditor` for every `Display + FromStr` type: this would obstruct specialization by applications, including bool and custom domain editors.

Keep handwritten `DefaultEditor` implementations for custom widgets and `gw.bind(param).text()` for ad hoc explicit selection. Do not introduce a separate proc-macro crate for this small convenience.

### Acceptance

- The three repetitive implementations disappear from the demo.
- Valid input commits the typed value; invalid text remains an editable draft with the existing error feedback; no invalid domain value is committed.
- Conflict, discard, reapply, Enter and Apply behavior remain unchanged.
- A downstream/example compile test exercises macro hygiene without importing `ParamEditor` or `ModelDefinition`.

## 5. Milestone C — standard editable collection presentation

### Current problem

The current `company_card` spans lines 166–239 of `main.rs`. It uses `EditableCollection::add_button`, `rows` and `RowActions`, which already correctly stage structural transactions, but repeats the standard heading, empty state, add/remove/reorder controls and keyboard handling. The actual group content is three bindings.

### Proposed API

Build an optional standard presentation on top of `EditableCollection`, not another collection model. A possible interface is:

```rust
let groups = gw.collection(&company.groups, company_groups(entry.key()));

groups.editable("Group", GroupConfig::for_added_group)
    .empty_text("No groups")
    .show(gw, |gw, group, row| {
        let input = gw.param(group.module().headcount);
        row.reorder_on_focus(gw, input.as_ref());

        gw.bind(group.module().department)
            .select_from(company.departments);
        gw.observe(group.module().allocation)
            .historical()
            .format(|v| format!("${v}"));
    });
```

Here `gw.collection` continues to verify an explicit writable configuration source. The builder owns presentation options but not authoritative state. The closure receives the existing `ModuleEntry` and row actions (or a small wrapper around them). Passing the context explicitly to `.show(gw, ...)` fits the current `EditableCollection` borrowing design; do not make a builder hold a mutable `ModelUi` across nested rendering unless a compile-tested API warrants it.

The demo currently puts its Add group button in the **company** heading, not immediately above its group rows. Preserve that placement without forcing the standard presentation into a particular layout. For example, the builder could offer a split `add_button(gw)` and `show_rows(gw, ...)` API in addition to the complete `show` convenience. The exact method names may change during the prototype; test the target call sites before committing to a public API.

### Implementation

1. Implement the standard row chrome in `collection.rs` or a small companion presentation module. Use the existing `rows`, `RowActions`, `add_button` and scoped traversal. Default chrome includes readable member name, remove, up/down controls, separator, and an empty collection message. Use native style rather than hard-coded application colors.
2. Allow the caller to choose the add label, entry-name factory, and new configuration factory. Preserve the demo's `Group {first six key characters}` naming and `GroupConfig::for_added_group` defaults. Never derive persistent identity from a display label or collection index.
3. Offer the full layout and split header/body presentation. Keep existing low-level primitives for custom layouts. Do not build drag-and-drop, renaming UI or a generic inspector in this milestone.
4. Add an opt-in keyboard helper on `RowActions` (e.g. `reorder_on_focus`) that accepts the specific editor response and consumes Alt+Up/Down only when that editor has focus and movement is allowed. The demo currently permits this shortcut only while editing headcount; preserve that scope rather than triggering reorder from arbitrary focused controls. Use the existing staged row operations and avoid duplicate command submission across passes.
5. Keep `ConfigCollection` source checks before and after a structural transaction. Failed/stale actions must not mutate the active model or silently edit the wrong collection. Preserve current single-structural-action conflict policy.
6. Migrate the workforce `company_card` to the standard presentation, retaining native frame colors, spacing and the company heading. Keep explicit company-specific layout in the application.

### Acceptance

- Group content stays at approximately 5–9 lines, including its focused keyboard opt-in.
- Application code does not repeat remove/reorder buttons, boundary checks, common shortcut consumption or row headings.
- Add/remove/reorder works with a zero-member collection and nested collections, with stable module and widget identity.
- Existing focused drafts, disabled buttons at boundaries, hover hints and visible feedback remain correct.
- Explicit custom row rendering remains possible; no independent list of UI objects is maintained.
- A deliberately mismatched `ConfigCollection` still fails without publishing a change.

## 6. Milestone D — reduce configuration accessor repetition, cautiously

### Current problem

`company_groups` in `main.rs` lines 158–164 constructs an explicit `ConfigCollection` with nearly identical read and write paths:

```rust
ConfigCollection::new(
    key.to_owned(),
    |config: &Config, key| Ok(&config.companies.get(key)?.groups),
    |config, key| Ok(&mut config.companies.get_mut(key)?.groups),
)
```

This explicit association is valuable. A compiled module collection can be filtered, reordered or derived from arbitrary configuration, so its writable source cannot generally be inferred.

### Target and decision gate

First investigate whether a narrowly scoped typed accessor helper can remove duplicate path declarations without hiding the relationship. For example, an adapter-only declarative macro could generate both accessors from a restricted sequence of named fields and keyed lookups:

```rust
// Illustrative restricted path syntax, not existing Rust API.
config_collection!(Config, key, companies[key].groups)
```

If implemented, use normal typed field access and `get`/`get_mut` inside generated closures, retaining errors and lifetimes. Support only direct one-to-one paths, with no runtime reflection or string parsing. Keep `ConfigCollection::new` as the general solution.

**Defer this change if the prototype is more complex than the seven-line accessor it replaces.** A second example with deeper nested editable collections must demonstrate a genuine benefit. Do not modify the core module macro or add configuration lens machinery merely to shorten this demo.

### Acceptance if implemented

- Compile-time errors for invalid fields or key types.
- Missing keys propagate the existing errors; stale and mismatched source checks remain active.
- At least two genuinely different collection paths become simpler.
- The explicit handwritten alternative continues to work for arbitrary domain mappings.

## 7. Milestone E — optional native application runner

The current demo startup (`main.rs` lines 23–64) is not excessively complicated for a customized native app. Nevertheless, a simple Param/Panel-style entry point is useful for examples.

Prototype an optional runner over the existing `HostBuilder` and `Host::show`, with an interface such as:

```rust
run_native("Allocation", Host::configured(engine, Config::default), |gw| {
    let model = gw.model();
    gw.param(model.budget_per_employee);
});
```

This is an optional convenience, not a mandatory migration of the workforce executable. Prefer a feature-gated eframe adapter only if the dependency and public API cost is small. If the runner accepts application state, initialization/style hooks and native options, use ordinary Rust callbacks rather than creating a parallel application abstraction. Existing `Host::configured(...).open_with(...).build(ctx)` remains valid and sufficient for the workforce demo's custom migration and simulator.

**Defer the runner if it does not make the minimal example substantially clearer.** Do not alter native event-loop ownership or the host's end-pass behavior. The previous report records a 36-line minimal example; use this as a baseline for this optional work.

## 8. Target workforce presentation

The following sketch demonstrates the desired division of responsibilities. It deliberately omits the full native style setup and startup rather than claiming to be the entire executable. It assumes Milestones A–C; it uses the existing explicit configuration accessor, so Milestone D is not a dependency.

```rust
graphwright_egui::text_editors!(Headcount, Budget, CompanyId);

fn plan(gw: &mut ModelUi<Plan>) {
    let model = gw.model();
    gw.central_panel(
        egui::CentralPanel::default().frame(page_frame()),
        |gw| {
            gw.scroll_area(egui::ScrollArea::vertical().auto_shrink([false, false]), |gw| {
                gw.ui.heading(RichText::new("Workforce plan").size(30.0));
                gw.ui.add_space(13.0);
                gw.param(model.budget_per_employee);
                gw.ui.add_space(16.0);
                gw.each(&model.companies, company_card);
            });
        },
    );
}

fn company_card<'view>(
    gw: &mut ModelUi<'_, '_, 'view, Plan>,
    entry: ModuleEntry<'view, Company>,
) {
    let company = entry.module();
    gw.frame(company_frame(), |gw| {
        let groups = gw.collection(&company.groups, company_groups(entry.key()));
        let groups = groups.editable("Group", GroupConfig::for_added_group)
            .empty_text("No groups");

        gw.ui.set_min_width(gw.ui.available_width());
        gw.horizontal(|gw| {
            gw.ui.heading(entry.name());
            gw.with_layout(egui::Layout::right_to_left(egui::Align::Center), |gw| {
                groups.add_button(gw);
            });
        });

        gw.param(company.code);
        gw.ui.add_space(6.0);
        groups.show_rows(gw, |gw, entry, row| {
            let group = entry.module();
            let input = gw.param(group.headcount);
            row.reorder_on_focus(gw, input.as_ref());
            gw.bind(group.department).select_from(company.departments);
            gw.observe(group.allocation)
                .historical()
                .format(|v| format!("${v}"));
        });
    });
    gw.ui.add_space(8.0);
}
```

`page_frame()` and `company_frame()` are ordinary application styling helpers, not new Graphwright abstractions. Moving their code into helpers improves readability but is not counted as eliminating infrastructure. The collection builder's default entry naming must preserve the current demo convention, or the demo must supply the name factory explicitly. The exact signatures and lifetimes must be validated by compilation.

The sidebar should similarly retain `gw.file_controls(path)`, `gw.notice_line(ACCENT)`, `directory_controls`, projected refresh/retry and the budget binding, replacing only the verbose layout callbacks. Do not remove the directory simulator or file actions to achieve the line target.

## 9. Implementation order and boundaries

| Order | Work | Required result |
|---|---|---|
| 0 | Capture baseline and run current tests | Reproducible counts, baseline screenshots and interaction checklist |
| 1 | Native layout adapters | Migrate all common `with_ui` call sites; test nested layout and multi-pass behavior |
| 2 | Export text editor opt-in macro | Delete three repeated implementations; downstream compile and draft behavior tests |
| 3 | Standard collection presentation and keyboard helper | Migrate company card; preserve exact structural and focus behavior |
| 4 | Evaluate typed accessor helper | Implement only if a second example demonstrates meaningful simplification |
| 5 | Evaluate optional native runner | Implement only if the minimal example benefits without unnecessary dependency growth |
| 6 | Final cleanup and verification | Compare line counts, visual behavior, public API and test results against baseline |

Each milestone should migrate real application code immediately. Avoid introducing speculative APIs and only later discovering that they make the demo harder to write. A–C are required; D and E are conditional. No core changes are expected; if a genuine core defect is found, document it separately before broadening the assignment.

## 10. Verification and regression criteria

Use the existing test suites in `crates/graphwright-egui/src/tests.rs`, `tests_model_ui.rs`, session lifecycle tests and `apps/graphwright-demo/src/tests.rs`. Extend the existing harness rather than duplicating it.

| Behavior | Required result |
|---|---|
| Shared budget editors | Both reflect the same committed value; placement identities and draft conflicts remain independent |
| Checked types | Invalid input remains an editable draft and never commits invalid domain state |
| Add/remove/reorder | Correct order, initial headcount, stable IDs, retained parameters and unaffected computations |
| Focused keyboard reorder | Alt+Up/Down works from the headcount editor, retains draft/focus and does not fire outside its intended scope |
| Empty and nested collections | Add remains available for empty valid sources; invalid sources reject edits; distinct nested rows do not collide |
| Acquisition | Slow or failed directory requests preserve the saved selection; unrelated allocations remain current |
| Refresh and retry | Existing distinct invalidation and retry semantics remain unchanged |
| Persistence | New, Save, Open, failed Open and legacy migration behave as before |
| Coherent presentation | Multiple observed values come from the same captured view; historical data remains visibly marked |
| Native containers | Panel sizing, scroll behavior, responsive widths and widget feedback remain usable |
| Multiple render passes | One user action produces at most one staged transaction, including collection shortcuts |
| Native customization | A custom egui editor and arbitrary `with_ui` container still work |
| Headless isolation | No egui or eframe dependency added to the computational core |

Run the existing repository gates:

```sh
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked -p graphwright
cargo run --locked -p graphwright-demo
```

If a runner feature is introduced, also check the default build and the explicit feature-enabled build. Compile and run the existing minimal example using its actual manifest configuration.

For visual verification, capture the same 1080 × 850 native window used by the earlier report. Compare ready, pending acquisition, failed acquisition, empty collection, invalid draft and focused draft after reorder. Verify the intermediate frames during Apply and Refresh, not merely the final screenshot. Pixel-identical ready-state output is desirable if the environment is comparable; document intentional or environment-dependent differences. Do not claim visual stability from compilation or static inspection alone.

## 11. Deliverables and completion criteria

Deliver working code, tests, updated examples/API documentation and a concise implementation report. The report must include:

- Baseline and final commit identifiers and physical line counts across all production demo sources, including moved helpers, with tests reported separately.
- Exact APIs added and the application boilerplate each eliminates; identify any proposed API intentionally not implemented.
- Before/after excerpts for the sidebar, company card and domain editor opt-ins.
- Test commands and actual outcomes, native screenshots and interaction findings; disclose any tests or visual checks not performed.
- Explanation of remaining boilerplate that is intentional domain behavior or native layout.

The phase is complete when a typical parameter remains a one-line binding, a normal native container needs one closure, a dynamic editable collection can be presented without repeating its standard structural controls, and developers can still freely customize everything. The target is simplicity at the call site backed by the existing correct computational machinery, not a larger abstraction stack.

## 12. Source references

All paths refer to the baseline commit listed above:

- [Demo main.rs](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/apps/graphwright-demo/src/main.rs) — layout, collection rendering, editor opt-ins, host initialization.
- [Demo model.rs](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/apps/graphwright-demo/src/model.rs) — checked model types, keyed configuration and initialization defaults to preserve.
- [ModelUi](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/crates/graphwright-egui/src/model_ui.rs) — existing native layout escape hatch, scoped traversal and lifecycle controls.
- [Editors](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/crates/graphwright-egui/src/editors.rs) — default editor trait, existing internal macro and binding customization.
- [Collection bindings](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/crates/graphwright-egui/src/collection.rs) — explicit configuration access, source checks and row actions.
- [Host](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/crates/graphwright-egui/src/host.rs) — host builder, captured view and multi-pass integration.
- [Input observation](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/crates/graphwright-egui/src/inputs.rs) — coherent presentation; not targeted for redesign.
- [Previous implementation report](https://github.com/stojl/graphwright/blob/cc4b5a02e15d96c15a09448c226fb289d213b172/docs/boilerplate-implementation.md) — reported counts, native verification and regression gates.

