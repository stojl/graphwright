# Graphwright UI boilerplate reduction, Phase 2

> Historical report. The adapters and editor macro described here have since been replaced. See the [current UI guide](../advanced.md#author-a-native-application).

Baseline commit `cc4b5a02e15d96c15a09448c226fb289d213b172`. Final implementation commit `dc803fb4e8d436403c02cfb54153b2423449647c`. This report and its screenshots follow the implementation commit.

## Physical lines

| Workforce production code | Baseline | Final |
| --- | ---: | ---: |
| Domain types, model and defaults | 285 | 285 |
| Legacy migration | 120 | 120 |
| Directory simulator | 59 | 59 |
| Native layout, widgets and editor opt-ins | 217 | 147 |
| Startup and routine coordination | 64 | 55 |
| **Workforce executable** | **745** | **666** |
| Of which `main.rs` | 281 | 202 |
| Minimal example | 36 | 33 |
| **All demo production Rust sources** | **781** | **699** |
| Demo tests, counted separately | 354 | 394 |

These counts use physical lines, including blank lines, from `wc -l apps/graphwright-demo/src/*.rs apps/graphwright-demo/examples/minimal.rs` at each commit. Domain combines `domain.rs` and `model.rs`. Migration and simulator count `migration.rs` and `directory.rs`. Coordination uses the previous report's baseline slices in `main.rs` (42–67, 86–87, 91–98, 144–145, 158–164, 178, 184–191, 199 and 205–213). The corresponding final slices are 34–46, 50–66, 81–82, 86–90, 128, 130, 135–141, 151–157, 167 and 175. The rest of `main.rs` counts as presentation.

`main.rs` fell by 79 lines (28%) and landed above the 150–180 line stretch target. Application code still specifies the native styling, panel sizes, spacing, simulator and file controls, company heading, group defaults and names, and the migration hook. The eight-line group body binds headcount and department, opts the headcount editor into keyboard reorder, formats historical allocation, and sets row spacing. [Workforce source](../../apps/graphwright-demo/src/main.rs)

## API and call sites

- `ModelUi::{horizontal,horizontal_wrapped,vertical,with_layout,frame,scroll_area,panel,central_panel}` replace the repeated native layout callbacks. They use the existing `with_ui` context and keep egui's `InnerResponse<R>` or `ScrollAreaOutput<R>`. The pinned egui containers all call their content once. The general `with_ui` escape hatch remains available for conditional or custom layouts. [Layout adapters](../../crates/graphwright-egui/src/model_ui.rs)
- `text_editors!(Type, path::OtherType,)` implements `DefaultEditor` by delegating to the existing text editor. It uses the adapter's public `egui` re-export for the response type. Each application type supplies its own parsing, display and validation. [Editor macro](../../crates/graphwright-egui/src/editors.rs)
- `EditableCollection::editable(add_label, name_for_key, new_value)` returns a `CollectionEditor`. Its `empty_text` and `move_hints` customize feedback. `show` renders the whole editor, and `add_button` with `show_rows` supports a separate heading. The standard rows share name, separator, Remove, Up and Down controls. `RowActions::reorder_on_focus(gw, response.as_ref())` opts a specific editor into the shortcut and leaves boundary keystrokes available to egui. These helpers use the existing row scopes, source checks and staged operations. [Collection API](../../crates/graphwright-egui/src/collection.rs)

### Sidebar refresh and retry

Before

```rust
gw.with_ui(
    |ui, render| ui.horizontal(|ui| render(ui)),
    |gw| {
        gw.refresh_button("Refresh", &departments);
        gw.retry_button("Retry", &departments);
    },
);
```

After

```rust
gw.horizontal(|gw| {
    gw.refresh_button("Refresh", &departments);
    gw.retry_button("Retry", &departments);
});
```

### Company card

The previous card explicitly drew the structural controls and checked keyboard movement for every group.

```rust
groups.rows(gw, |gw, entry, actions| {
    gw.ui.separator();
    gw.with_ui(
        |ui, render| ui.horizontal(|ui| render(ui)),
        |gw| {
            gw.ui.strong(entry.name());
            gw.with_ui(right_controls, |gw| {
                actions.remove_button(gw, "Remove");
                // Down and Up buttons with help text.
            });
        },
    );
    // The headcount binding and focused Alt+Up/Down handling followed.
});
```

The revised card calls `groups.add_button(gw)` in the company heading and delegates the structural controls to `show_rows`.

```rust
groups.show_rows(gw, |gw, entry, row| {
    let group = entry.module();
    let input = gw.param(group.headcount);
    row.reorder_on_focus(gw, input.as_ref());
    gw.bind(group.department).select_from(company.departments);
    gw.observe(group.allocation)
        .historical()
        .format(|value| format!("${value}"));
    gw.ui.add_space(4.0);
});
```

### Domain editors

Before, the demo repeated this implementation for `Headcount`, `Budget` and `CompanyId`.

```rust
impl DefaultEditor for Headcount {
    fn edit<M: ModelDefinition>(
        editor: ParamEditor<'_, '_, '_, '_, M, Self>,
    ) -> Option<egui::Response> {
        editor.text()
    }
}
```

After

```rust
graphwright_egui::text_editors!(Headcount, Budget, domain::CompanyId,);
```

### Deferred prototypes

A restricted one-key accessor macro compiled with typed `get` and `get_mut` on a company-to-groups source. That is the only production writable path in the workspace with this shape. Supporting a deeper path would require specifying how each lookup key is passed to the generated closures. The demo keeps the seven-line `ConfigCollection::new` helper.

A temporary runner over `HostBuilder::build`, `Host::show` and `eframe::run_native` compiled with the demo manifest. It reduced the formatted minimal example from 33 to 29 lines after the layout migration (36 at baseline). Shipping it would require an optional `eframe` feature and an application wrapper in the adapter for those four lines. The workforce demo constructs the host directly in its native creation callback.

## Verification

| Command | Outcome |
| --- | --- |
| `cargo test --locked --workspace` at baseline | 138 passed |
| `cargo fmt --all -- --check` | Passed |
| `cargo check --locked --workspace --all-targets` | Passed |
| `cargo test --locked --workspace` | 139 passed |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Passed |
| `cargo check --locked -p graphwright` | Passed. The normal dependency tree contains neither egui nor eframe. |
| `cargo run --locked -p graphwright-demo` | X11 walkthrough and saved-artifact assertions passed. |
| `cargo run --locked -p graphwright-demo --example minimal` | Enter committed headcount 12 and allocation changed from 9600 to 14400. [PNG](../research/experiments/ui-boilerplate-phase-2/minimal-interacted.png) |

The tests exercise the layout response and a shared captured view, observation demand and a single structural edit across a discarded pass, and an arbitrary `with_ui` container with a native widget. Collection tests cover focused reorder across passes, movement at boundaries, an unrelated focused control, stable drafts and IDs, distinct nested editor IDs for the same local key, and rejected stale or mismatched sources. The demo itself exercises downstream macro hygiene with a qualified path and trailing comma. Its draft test verifies a rejected typed value followed by a successful correction. Existing egui and session tests cover conflict and lifecycle semantics.

### Native comparison

The baseline and final workforce executables ran in the same X11 session at 1080 × 850. The main viewport was also resized to 810 × 560 and scrolled. Ready, both Refresh states, empty, invalid draft, focused reorder, the sampled Apply states and the narrower viewport matched pixel for pixel. Independent runs generated different group-name suffixes after Add. The legacy Open loading capture differed in the spinner phase.

| State | Baseline | Phase 2 |
| --- | --- | --- |
| Ready | [PNG](../research/experiments/ui-boilerplate-phase-2/baseline-ready.png) | [PNG](../research/experiments/ui-boilerplate-phase-2/ready.png) |
| Apply held, with draft 1500 and committed budget 1200 | | [PNG](../research/experiments/ui-boilerplate-phase-2/apply-pressed.png) |
| Apply published, allocations loading | [PNG](../research/experiments/ui-boilerplate-phase-2/baseline-apply-loading.png) | [PNG](../research/experiments/ui-boilerplate-phase-2/apply-loading.png) |
| Apply settled | | [PNG](../research/experiments/ui-boilerplate-phase-2/apply-settled.png) |
| Refresh pending | [PNG](../research/experiments/ui-boilerplate-phase-2/baseline-refresh-pending.png) | [PNG](../research/experiments/ui-boilerplate-phase-2/refresh-pending.png) |
| Offline failure | [PNG](../research/experiments/ui-boilerplate-phase-2/baseline-refresh-failed.png) | [PNG](../research/experiments/ui-boilerplate-phase-2/refresh-failed.png) |
| Empty Atlas collection | [PNG](../research/experiments/ui-boilerplate-phase-2/baseline-empty.png) | [PNG](../research/experiments/ui-boilerplate-phase-2/empty.png) |
| Invalid headcount draft | [PNG](../research/experiments/ui-boilerplate-phase-2/baseline-invalid-draft.png) | [PNG](../research/experiments/ui-boilerplate-phase-2/invalid-draft.png) |
| Focused draft after Alt+Down | [PNG](../research/experiments/ui-boilerplate-phase-2/baseline-focused-reorder.png) | [PNG](../research/experiments/ui-boilerplate-phase-2/focused-reorder.png) |
| Narrow viewport, scrolled | | [PNG](../research/experiments/ui-boilerplate-phase-2/narrow-scrolled.png) |

- Apply was checked before release, while both editors showed the new budget and allocations were still marked historical, and after the new allocations settled. Refresh kept saved `operations` choices visible and allocations current during loading and failure. Retry with Standard restored the selectors. [Retry](../research/experiments/ui-boilerplate-phase-2/retry-ready.png)
- A draft in Quick edit conflicted after Enter committed the main budget editor. Reapply committed the draft to both editors, and discarding a subsequent draft preserved that value in the saved plan.
- Alt+Down moved the Field team below Office, and continued typing produced the draft `156` in the moved row. Save confirmed the order and committed value after Enter. Removing the Atlas group left its Add button available. Adding into the empty collection produced headcount 1 and a name derived from the first six characters of the generated key. Disabled boundary buttons and the movement hover hint were visible. [Hover hint](../research/experiments/ui-boilerplate-phase-2/move-hint.png)
- The Down button moved Field below Office. Alt+Up in the Field headcount editor moved it back and preserved the focused draft for continued typing and Enter.
- Save, New, Open, failed Open and legacy Open were exercised. The migrated artifact had schema 2, the original group order and the legacy budget of 1625. The unit tests independently check retained IDs, lineage, tombstones and rejection of invalid legacy values. [Legacy Open while pending](../research/experiments/ui-boilerplate-phase-2/legacy-pending.png)
- Native observation was performed on X11. Wayland, macOS and Windows were outside this visual run.
