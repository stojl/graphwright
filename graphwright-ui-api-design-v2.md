# Graphwright — UI Design v2

**The UI is a projection of the model.**

Status: design proposal · Concise replacement for the UI v1 proposal · Companion to the headless v4 specification

## 1. Central principle

The interactive architecture is defined by two conceptual functions:

```text
UI = f(ModelSnapshot)
NextModel = g(CurrentModel, Command)
```

The first observes; the second changes.

The model is authoritative for computational structure, committed parameters and resolved values. The UI describes their presentation and translates user interactions into explicit commands. It is not a second model that needs to be synchronized.

A model snapshot exposes its current structure, typed parameter references, available computational results and their execution status. Rendering uses one coherent snapshot rather than independently reading changing parts of the model.

Temporary presentation state, such as an unfinished text edit, is permitted. It is not authoritative model state and does not need to be persisted.

## 2. Restoration and initialization

**Save the model, not the interface.**

An ordinary model save contains structural configuration, owned user-specified parameters and the identity/version information required by the core persistence format. It does not contain computed values, acquired datasets or widget state.

Application startup follows a single path:

1. Initialize the engine and supply any required application resources.
2. Restore a saved model, or create a new model from configuration and defaults.
3. Publish the active model through an interactive session.
4. Render the UI from that model.
5. Evaluate demanded computational values without blocking the interface.

The same UI definition must work for new, restored and structurally modified models. There is no separate widget initialization or restoration procedure. In particular, rendering must never replace a restored parameter with a widget default.

Restoration errors must be reported rather than silently replaced by a default model. A failed model replacement must not leave the session partially initialized.

## 3. Dynamic structure

The model's module collections determine which corresponding UI sections exist. The application defines the presentation of a module type once, regardless of how many instances exist.

Illustrative egui-style code:

```rust
let view = session.view();
let model = view.model();

for (id, company) in model.companies.iter() {
    ui.push_id(id, |ui| {
        gw.param(ui, company.discount_rate);

        for (id, group) in company.groups.iter() {
            ui.push_id(id, |ui| {
                gw.param(ui, group.department);
                gw.value(ui, group.liability);
            });
        }
    });
}
```

Adding or removing a group submits a structural transaction. The core compiles and reconciles the model; the next render reflects the resulting structure. Loading a saved model follows the same rendering path.

Use stable model identities, scoped to the current model and presentation location, to associate transient widget state with the correct instances. Never use collection positions as authoritative identities. Resolve current handles from the active snapshot, not from stale widget state.

Computed values may affect which UI elements are displayed, but rendering must not implicitly change computational topology. Structural changes are explicit commands.

## 4. Computed values and external data

The UI is a projection of the **current resolved model**, not just of its persisted parameters. Ordinary nodes may acquire external data that affects presentation.

For example:

```rust
pub param company: CompanyId;
pub param department: DepartmentId;

pub try node departments: Departments = load_departments(company);
```

A department selector reads the committed `department` parameter and obtains its available choices from the `departments` node.

On restoration, the saved department can be displayed immediately, even while available departments are loading. If the selection is no longer available, display that condition and allow the user or an explicit domain command to resolve it. Do not silently select a replacement or reset the parameter.

Computed values can determine available choices, visibility, enabled states and displayed content. The UI must tolerate missing, running, failed, outdated and available results. Historical values may remain visible if clearly identified as such.

The same saved model may yield a different UI after external data is acquired again. This is acceptable: saving a model preserves user-specified state, not the external world.

No new source abstraction or external-data-specific UI mechanism is required.

## 5. Interactive session and bindings

A toolkit-independent session should connect the headless core to the UI. Its minimal responsibilities are:

- Publish coherent views of the active model and its available results.
- Accept parameter edits, structural transactions, model replacement and explicit invalidation.
- Coordinate demand-driven execution off the UI thread and notify the interface when results become available.
- Prevent results or commands belonging to an obsolete model revision or replaced session state from being applied to the wrong model.

Rendering declares demand for computational values; it does not directly execute operations or mutate committed parameters. A widget submits a command only in response to an explicit interaction. Invalid drafts remain local to the widget; committed edits pass through the core's normal validation and transaction mechanisms.

Typed bindings should be small and composable with ordinary egui code. Domain-specific editors and viewers belong in the application or UI adapter, not in the computational core. Multiple widgets may reference the same parameter without duplicating its committed state.

## 6. Codebase organization

Keep the headless core intact and introduce UI capabilities through a Cargo workspace:

```text
graphwright/
  Cargo.toml
  src/                         # Existing headless core
  crates/
    graphwright-session/       # Toolkit-independent interaction
    graphwright-egui/          # Typed bindings and presentation
  examples/                    # Core examples
  apps/
    graphwright-demo/          # First interactive proof of concept
    graphwright-studio/        # Optional later consumer
  docs/
```

Retain the existing macro arrangement unless a change is independently justified. Dependencies flow from applications to the UI adapter to the session to the core, never in reverse. Use modules for internal organization; introduce crates where they enforce real architectural boundaries.

This layout and the example APIs are proposals, not verified descriptions of the current repository. Reuse existing core capabilities rather than duplicating them.

## 7. First implementation milestone

Build a small custom egui application with nested keyed module collections, shared and individually owned parameters, dependent selectors and simulated slow external acquisition.

Demonstrate that:

- A saved model restores all module instances and parameter editors without custom widget initialization.
- Adding, removing and reordering groups changes the UI through the model, preserving unaffected committed state.
- Two widgets referencing one parameter reflect the same committed value.
- Restored selections remain intact while computed options are unavailable, and invalid selections are reported rather than silently replaced.
- Background computation does not block editing; obsolete results cannot overwrite current ones.
- Saving and reopening the model requires no UI serialization and works equally well with the headless engine.

Defer Studio, generic inspector infrastructure, comprehensive widget registries, charts, persistent UI layouts and complex presentation reconciliation until this lifecycle works well. Do not introduce early-cutoff or other new computational semantics as part of this UI milestone.

**Success means the application author defines the interface once. The current model determines what appears, and explicit commands determine what changes.**
