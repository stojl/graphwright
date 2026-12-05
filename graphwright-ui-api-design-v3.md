# Graphwright — UI Design v3

**Stable, low-boilerplate interactive modeling**

Status: engineering design proposal · Follow-up to UI Design v2 · Companion to the current headless API specification

## 1. Objective

The first interactive implementation demonstrates that a saved computational model can be restored, rendered and edited without maintaining a separate UI representation of its structure. The next milestone is to make that experience genuinely pleasant to develop and use.

The current workforce demo exposes two related problems:

- Application code still coordinates too many commands, identities, transactions and render-lifecycle details.
- Computational updates can cause unnecessary loading transitions, disabled controls and unstable presentation, even when the displayed data has not changed.

The goal is not to add more widgets or build Studio. It is to make the existing demo considerably simpler and more stable, with the same model behavior and user-facing functionality.

Our original principle remains:

```text
UI = f(ModelSnapshot, TransientPresentationState)
NextModel = g(CurrentModel, ExplicitCommand)
```

The model is authoritative. The UI observes an immutable view and describes presentation. User interactions submit explicit commands. Transient state provides editing and visual continuity; it is not a second model and does not need to be persisted.

Ordinary nodes may acquire external data that changes the interface. Reopening the same saved model can therefore legitimately produce different computed content. We save the model, not the interface or the external world.

### Non-goals

No second reactive dependency system, separate source-node abstraction, automatic external freshness policy, value-equivalence/early-cutoff optimization, UI serialization, new UI language, Studio or generic inspector framework is required. Do not redesign the headless modeling API solely for widget convenience. A small, toolkit-independent extension to the core is justified if it exposes existing computational facts or supports sound interactive execution.

## 2. Baseline: what the existing implementation tells us

The following observations come from a static review of the repository's `main` branch, including the workforce demo and the session, egui and relevant core execution code. The source links at the end identify the reviewed locations. No application was built, run or profiled for this document. The observed implementation behaviors are evidence; their contribution to visible flicker remains a hypothesis to verify.

| Observation | Consequence | Proposed direction |
|---|---|---|
| `View::history` carries compatible previous results forward as `Phase::Missing`, without checking computational validity. | Every committed edit can cause otherwise unaffected controls to show loading or become disabled. | Preserve proven-current results at publication time. |
| The session marks every requested target in a batch `Running`, evaluates all of them, then publishes them together. | A cheap independent allocation waits for a slow department lookup to finish. Running does not necessarily mean its operation is executing. | Publish completed results incrementally and distinguish waiting from actual execution. |
| Superseded batches cause the evaluator to be replaced with a fresh engine. | Useful cache entries, including unrelated acquisitions, may be lost after rapid edits. | Separate rejection of obsolete publications from sound reuse of computational work. |
| Widget edits are committed by `Frame::finish`; app actions are dispatched afterward using the old view token. | Two interactions from one frame can conflict; action plumbing spreads through render functions. | One frame-level command lifecycle with explicit ordering and conflict rules. |
| Controls manually manage widths, feedback and status text. | Different states can occupy different geometry; the layout contract is inconsistent across widgets. | Shared stable field and content presentation policies. |
| The demo explicitly scopes module IDs and passes placement strings to editors. | Repetitive code, despite the core already exposing stable identities. | Safe automatic identities with optional explicit placement. |

There is already useful infrastructure worth retaining: immutable captured views, optimistic view tokens, demand coalescing, a background worker, last-known compatible values, stable keyed module identities, explicit invalidation, parameter-only persistence, and controls that do not replace saved selections when their options are missing. The existing egui layout test checks cursor positions across several execution states and invalid drafts; extend it rather than discard it.

The demo's model declarations are not the problem. The main work is in the interaction layers.

## 3. Preserve valid results across model changes

### 3.1 The problem

The demo has a shared budget parameter, company codes, one department lookup per company, and group allocations computed from headcount and budget. Editing the budget affects allocations but not department choices. Nevertheless, `View::history` marks all carried results missing. The next frame sees department choices as unavailable and disables selectors; a later cache hit restores them.

This produces a semantically misleading state transition even if the core does not actually execute the lookup again. A spinner delay alone cannot solve it.

Desired behavior:

| Change | Allocations | Department choices |
|---|---|---|
| Edit budget | Affected allocations require resolution | Remain current |
| Edit one group headcount | Only that group's allocation requires resolution | Remain current |
| Edit company code | Unaffected allocations remain current | That company's choices require resolution |
| Explicitly refresh a company's lookup | Unaffected allocations remain current | Targeted lookup must execute again |
| Reorder groups without changing computational meaning | Surviving compatible allocations remain current when proven valid | Remain current when proven valid |
| Open another model | New model lifetime; resolve its outputs | New model lifetime; resolve its choices |

These are requirements for the demo's actual dependencies, not domain rules built into Graphwright.

### 3.2 Make validity a core-owned fact

The core already has the essential ingredients. `CacheKey` in `src/engine/execution.rs` includes the node identity, operation signature, ordered dependency versions, execution context, resource context, invalidation generation and selected branch. Execution records retain provenance and actual dependencies. `Scenario::param_version` exposes parameter version identity; the core also tracks constant versions.

The session must not invent a separate cache-key format or assume that a compatible `NodeId` implies a valid value. Compatibility answers whether an old value belongs to a comparable node. Validity answers whether it may be used for the current scenario under the existing execution contract. They are different questions.

Investigate extracting the executor's existing key construction and validation into reusable internal functions, then expose a narrowly scoped, read-only validation/reuse interface. Possible conceptual shape (not an existing API):

```rust
engine.check_retained(&candidate, &retained_results, targets)
    -> Result<ReuseAssessment>
```

The returned assessment distinguishes proven-current, unresolved and incompatible values. It includes a typed, scenario-bound way to access each verified result, or an opaque certificate usable only against the scenario for which it was produced. It should not expose mutable cache internals or make presentation code reason about operation signatures.

`Scenario::readiness` currently addresses missing parameters and conditional readiness; do not confuse it with proof that an existing computed value remains valid.

### 3.3 Validation algorithm and safeguards

Use existing core semantics, not comparison of arbitrary Rust values:

1. Verify model lifetime/lineage policy, node identity, type and operation compatibility against the candidate graph.
2. Establish the current versions of parameter and constant leaves.
3. Walk the retained dependency evidence in dependency order. A computed dependency is current only if its own retained result is proven valid. Memoize assessments across requested outputs.
4. Check the complete operation reuse key, including argument order and multiplicity, operation and resource context, explicit invalidation generation, and actual selected branch. Reuse an existing value version only when the full proof succeeds.
5. For a conditional, the previously selected branch is reusable only when selector validity and conditional semantics establish that the recorded selection still applies. An unresolved selector is not permission to run it on the UI thread, assume the old branch, or execute inactive branches. Fall back conservatively if the proof cannot be established.
6. If evidence is missing, incompatible, invalidated or ambiguous, mark the target unresolved and let the normal executor resolve it on demand.

Do not call computational operations, perform I/O, invoke domain equality or run arbitrary branch-selection callbacks as part of this check. Do not add a requirement for `Eq`, `Hash`, serialization or cloning of arbitrary computational values. This is reuse of existing immutable version identities, not early cutoff.

The first implementation can be conservative. Prove the common case of direct and transitive unchanged dependencies; extend support for structural revisions and conditional evidence only where sound. Unknown is never ready. If a surviving node has a different operation or dependency wiring, stable identity by itself is insufficient.

### 3.4 Publish validity atomically

When a transaction produces a new scenario, construct its result view before publishing it. Preserve `Ready` for results proven current, keep compatible historical values for unresolved targets, and remove entries for retired or incompatible nodes. A new model lifetime clears old presentation results.

An existing `Execution` belongs to its original scenario. Do not rewrite its IDs or provenance, pretend `Execution::is_for(candidate)` is true, or fabricate an execution that did not occur. Introduce a verified reuse reference or current-view result record that points to the immutable original value and provenance. Expose both validity for the current scenario and origin of the value. The ordinary execution API and historical archives remain unchanged.

`View::result` must resolve typed handles against the current graph and retained values against the correct origin graph, including after structural reconciliation. Keep enough dependency evidence to make the proof possible even where `Retention::Targets` does not retain every intermediate payload; if evidence is insufficient, fall back rather than guessing.

Assess outside the session lock where practical. Recheck the expected scenario token and relevant result-publication state before atomically installing the candidate view; do not lose results that completed concurrently. Bound the work on the interaction thread, measure it on large collections and avoid replacing a fast UI with expensive synchronous graph traversals. Reuse a sound proof across results within the same candidate; if an asynchronous assessment is needed, represent uncertainty explicitly rather than declaring unverified data current.

A valid retained value need not be discarded because the engine cache entry was evicted. If retained values or dependency evidence are unavailable, follow the headless retention contract. Never silently reconstruct a historical external value by calling its operation again.

## 4. Improve execution responsiveness

### 4.1 Distinguish readiness from scheduling

The current `Status::{Missing, Waiting, Running, Ready, Failed}` is useful but too coarse for some UI decisions. In particular, `Running` currently means the target belongs to an active batch; it may actually be waiting for an upstream operation or an unrelated target.

Prefer separate dimensions, without necessarily introducing a large public enum hierarchy:

- Result validity and availability: current, compatible historical, or no available value.
- Activity: not requested, queued/waiting, executing, or settled.
- Diagnostics: failure, blocked by dependency, missing parameter, cancellation/supersession, as applicable.

A historical value can coexist with queued, executing or failed activity. A target waiting for an upstream result should be observable as pending even when its own operation is not executing. The UI should not need to know which upstream node caused the wait in order to display a loading indicator. Do not claim precise per-operation progress until the executor actually exposes it.

### 4.2 Separate fast and slow work

Today the background worker calls `evaluate_targets` for one complete batch and publishes only after it returns. A 1.5-second directory lookup can delay an independent arithmetic result. Fixing validity reduces unnecessary work but does not solve initial execution or explicit refresh.

Implement in stages:

1. Instrument target enqueue, evaluation start, completion and publication. Reproduce cheap/slow interference with a controlled blocking function.
2. Add a toolkit-independent incremental evaluation/publication capability, preferably at the existing executor boundary. Let completed demanded targets become visible without waiting for unrelated targets. Preserve the existing synchronous execution API by collecting the final outcome when requested.
3. Schedule independent ready work fairly. A worker that blocks inside a slow operation cannot publish a cheap operation that has not run yet; progressive publication alone is insufficient. Use bounded concurrency or a bounded ready-work scheduler where justified, and retain a sequential fallback. Do not create a thread per widget or target. Keep the existing DAG and conditional semantics authoritative.
4. Coalesce shared dependencies within a scenario and request. Running separate target evaluations in parallel against separately captured caches can duplicate a common acquisition and produce inconsistent external values. Ensure single-flight for shared work within the execution scope; shared dependencies and explicit refreshes must have one coherent resolved value. Prefer one evaluation plan with progressive results over independent per-widget runs.

A smaller interim solution may prioritize cheap independent work or evaluate subsets sequentially with cache reuse, if justified by measurements. Do not label it full independent scheduling: it cannot guarantee progress once a blocking operation owns the only worker. Do not rely on arbitrary duration guesses or add an external-node category to implement scheduling.

Retain demanded-target semantics. Never execute an undemanded or inactive conditional branch merely to update a spinner. Support failures in one branch without suppressing independent successful results. Publish immutable partial views, not mutable partial `Execution` objects posing as final historical executions.

### 4.3 Supersession, caching and demand

A background result must be checked against the session generation, scenario and graph identity, plus request/attempt identity when a retry or refresh could race. A stale completion cannot update the current view merely because its node ID still exists.

However, stale publication and stale cache data are not the same. The current worker resets its evaluator on a token mismatch, losing potentially reusable entries. Investigate keeping the evaluator cache across ordinary scenario revisions. Allow reuse of obsolete work only through the core's complete key and lineage/generation checks. Do not promote old results to current just because they finished recently.

A changed invalidation generation must bypass old entries. A model replacement must isolate the new lifetime, even if it restores identical parameters or reuses a scenario. Do not allow discarded work to replace an already-authoritative realization of a nondeterministic operation for the same key. Establish and test cache merge/first-realization semantics before enabling concurrent reuse. If safety cannot be established, retain conservative isolation for that case rather than risk wrong results.

Pending work should be bounded and coalesced by demand and active view. On edits, cancel or drop obsolete queued work. Arbitrary synchronous Rust functions may not be interruptible: allow them to finish safely, support cooperative cancellation later if useful, and avoid blocking the UI waiting for them. The scheduler should still permit independent current work to make progress when capacity permits.

Distinguish observed demand from an explicit retry. Repeated renders should not retry failed nodes, increment refresh generations, or cause repaint loops. An explicit refresh uses normal invalidation and a new scenario; a retry follows the core's failure/retry contract. Hidden sections should not automatically request expensive values unless the author explicitly declares that demand. Removing demand need not cancel already-running shared work in the first version.

## 5. One coherent frame and command lifecycle

### 5.1 Remove action plumbing from the demo

Today the demo passes `RowAction` to `GroupAction` to app `Action` and finally to `perform`, while widget edits are committed separately. Domain actions are legitimate, but translating them through every rendering function and manually carrying view tokens is not.

A frame should represent one captured view plus a buffer of typed intents and computational demands. Rendering reads the view, records intents only on actual interactions, and declares demand. At the end of the interaction pass the adapter submits the collected work to the session. Model changes and notifications are processed outside rendering.

Conceptual API:

```rust
bindings.render(&session, ui, |ui, view, gw| {
    let model = view.model();
    gw.text(ui, "Budget", model.budget_per_employee);

    for (key, company) in model.companies.iter() {
        gw.scope(ui, company.module_id(), |ui, gw| {
            if ui.button("Add group").clicked() {
                gw.command(add_group(key.to_owned()));
            }
        });
    }
});
```

This separates the immutable view borrow from the mutable command collector, avoiding the common Rust borrow conflict of holding `gw.model()` while mutating `gw`. The exact lifetime and return types must be proven in the actual demo. Closures queued for later execution must own the required keys/values or otherwise have a safe lifetime; do not capture stale revision handles for arbitrary later use.

Provide a lower-level explicit frame API for hosts that need it. Keep the standard integration responsible for acquiring the view, finalizing intents and demand, and wiring repaint callbacks once. Do not require a separate `eframe::App` framework or custom event loop.

### 5.2 Command semantics

Prefer one command pipeline for parameter edits, configuration changes, candidate initialization, explicit invalidation, new/open and save. These have different semantics; they need not all be one transaction type.

For compatible model edits in one frame, stage a single atomic candidate where possible. The core already has `Engine::reconfigure` / `reconfigure_with` with a candidate transaction. Use it for structural changes combined with new required values and surviving parameter edits. Resolve old typed references through stable identities and compatibility checks to candidate handles. Do not use graph-revision-specific handles blindly on the candidate.

Define deterministic conflict behavior: conflicting edits of one parameter, editing a removed group, duplicate structural actions or ambiguous command combinations must not silently overwrite or disappear. A useful first policy is to reject a conflicting edit batch with an explicit diagnostic and preserve drafts. No failed batch may publish a partial model. Support more sophisticated merging only if needed.

Treat model replacement and file actions as lifecycle barriers. For example, Open/New is exclusive when combined with dirty model commits; Save can explicitly mean save the successfully committed post-edit snapshot. If combined requests are unsupported, return a clear outcome rather than silently choosing one or issuing a stale-token command. Failed restoration leaves the current model intact. File I/O or expensive graph compilation may later need background preparation; preserve optimistic checks before publication and never hold the session lock across user code or I/O.

After a successful edit, resolve demand for the new scenario, not the old frame. A simple initial implementation requests another render and registers demand from that fresh view. If no model change occurs, submit the current frame's demand normally. Avoid losing demand when an edit fails. Do not automatically replay a stale command against a new model lifetime.

Validation errors should be associated with the relevant control or command, with a frame-level error surface for cross-field and lifecycle errors. Distinguish parse errors, domain validation, conflicts and execution failures. Do not force the application to implement a dispatcher just to show them.

Egui may perform more than one layout/render pass for an input event. Ensure command submission is at-most-once per accepted interaction, including discarded passes; do not rely on one UI callback being exactly one logical user action. Verify the approach against the egui version in the workspace.

### 5.3 Structural editing remains domain-owned

The library should not assume the shape of the application's configuration. Creating a group key, naming a group, finding the insertion location and selecting initial headcount are legitimate application decisions. The demo currently assigns headcount 1 to new groups in the candidate initializer and 8 to initial groups; preserve these semantics unless the domain author changes them.

Provide a convenient way to enqueue a typed configuration edit plus candidate initialization. A helper may encapsulate common keyed collection operations, but avoid forcing a new generic configuration container or changing the macro grammar. Removing or reordering groups should still be normal configuration transactions, reconciled by the core. Loading a saved model uses exactly the same rendering definition as creating one.

## 6. Build a small set of composable UI primitives

The existing `text`, `selector` and `value` controls are a promising start. The next abstraction should be their shared lifecycle, not a catalog of widget types. Ordinary egui widgets must remain usable with Graphwright without reimplementing its coordination machinery.

| Primitive | Responsibility |
|---|---|
| `bind(param)` | Read the committed typed value, manage an optional draft, submit an explicit validated edit. |
| `observe(node)` | Declare demand and observe a coherent typed result, validity, activity and diagnostics. |
| `command(...)` | Queue model changes and lifecycle intents against the current frame. |
| `scope(module)` | Establish stable presentation identity for a module instance. |
| `show(...)` | Apply a reusable status-aware presentation policy to observed values. |

Names and signatures are proposals; retain existing names when equally ergonomic. These primitives should be ordinary Rust APIs rather than a second UI macro system.

### 6.1 Parameter bindings

Provide a typed editing interface for custom controls. A binding gives access to the committed value, local editing state and an explicit submission mechanism. It must not expose a mutable reference to committed model state.

A text editor can maintain an unparsed local string until Enter, focus loss or Apply, according to its chosen policy. A checkbox or selector can submit a complete value immediately. A custom widget can use the same binding and transaction mechanism.

Use a sensible default commit policy, with explicit confirmation for text/numeric edits where premature commits are undesirable. Support configurable commit behavior without requiring every application to implement parsing, validation, apply/discard buttons or debounce timers. Defer a general commit-policy framework until the concrete controls establish what is necessary.

Track the committed parameter version on which a draft is based. If another control changes the parameter while a draft is dirty, do not overwrite the draft or silently commit against a different base. Display the conflict and support explicit discard or reapply. Clean controls always reflect the current committed value. A model replacement clears unrelated drafts; a surviving compatible parameter keeps relevant transient state during ordinary edits and reordering.

No new UI-specific trait bounds should be imposed on the headless `Value` contract. Text formatting and parsing belong to the relevant editor. Domain-specific types and validation remain domain-owned; the core does not know about currencies, units or company selectors.

### 6.2 Computed values and dependent controls

Keep basic observation available to custom renderers. Build stable value and selector controls on it. A convenient surface could be:

```rust
gw.text(ui, "Headcount", group.headcount);
gw.select(ui, "Department", group.department)
    .options(company.departments)
    .show();
gw.value(ui, "Allocation", group.allocation)
    .format(|amount| format!("${amount}"))
    .show();
```

Builder finalization is shown explicitly to clarify when a control is rendered; exact ergonomics are to be tested. A simple direct function can be preferable when a builder adds no real benefit.

The selector reads the committed parameter and the observed options node. While options are unresolved, retain the committed selection, disable choices that cannot safely be validated and show an appropriate status. If the options are already proven current after an unrelated edit, the selector stays enabled. A restored or previously selected department that is missing from the new list is displayed as unavailable; no automatic replacement is performed.

A computed result does not necessarily need an editor. The same observation mechanism must support values, tables, custom visualizations, conditional content and enabled-state decisions.

### 6.3 Generic status-aware content

For an application-specific rendering function, provide a small status-aware content helper. For example:

```rust
gw.content(ui, company.departments)
    .placeholder_height(80.0)
    .retain_previous(true)
    .show(|ui, departments| {
        render_department_summary(ui, departments);
    });
```

The helper handles observation, demand, placeholders, historical-value labeling, diagnostics and refresh indication. A custom renderer should be told whether its data is current or historical if this matters for interaction. Read-only stale content can often remain visible; controls using stale data to commit changes should default to disabled unless an explicit domain policy establishes safety.

Do not create a retained tree of every widget or cache egui rendering objects. Retain the compatible data and minimal presentation metadata, then call ordinary render code on each pass. Support observing several nodes when a section requires several values. All observations must come from the same captured view; a historical combination must not be presented as one coherent current calculation. A section requiring an atomic set of results may wait for all required current values.

## 7. Make visual stability a deliberate contract

### 7.1 Preserve geometry and meaningful interaction

By default, computational activity should affect the appearance of a control, not whether the control exists or how much space it occupies. Preserve the committed parameter value and last compatible computed result where available. Loading indicators should be supplementary rather than replacing entire sections with a spinner.

| State | Default presentation |
|---|---|
| Current result | Normal content, no loading indicator. |
| Initial demand with no value | Stable placeholder of a known or reserved size. |
| Genuine recalculation | Preserve compatible previous content; visibly mark it historical; show delayed busy indicator. |
| Unresolved options | Keep the parameter visible; disable unsafe selection changes. |
| Failed or blocked | Preserve compatible historical content if useful, show a concise error and expose details/retry. |
| Proven unchanged after an unrelated edit | No loading, disabling, clearing or status transition. |
| New model or incompatible identity | Do not reuse content from the previous entity; use a placeholder. |

A changed result may genuinely require a different layout. Adding groups, changing the viewport or receiving a differently sized dataset are legitimate reasons for geometry changes. The contract is stability across transient execution and feedback states for the same layout constraints, not a guarantee of identical pixels under every model change.

### 7.2 Standard field layout

Introduce an internal reusable field layout that reserves a label region, editor/value region, and a predictable status/feedback region. Keep these slots present in clean, dirty, pending, ready and failed states. Use a fixed-width indicator slot where appropriate. Avoid changing row height when Apply, Discard, an error or a loading icon appears. Longer errors can be available in a tooltip, expandable diagnostic panel or dedicated error area rather than pushing all subsequent controls down.

Use stable width constraints and a single layout decision for a given viewport/container, rather than recalculating the layout mode based on the content being rendered. The current text editor switches layout at 400 pixels and separately handles inline versus reserved feedback; test this behavior around the boundary and with long content. A narrow and a wide layout can both be supported, but state changes must not themselves cause mode oscillation. Use existing egui layout facilities rather than introducing a new general-purpose layout engine.

An optional form/grid helper can align labels and editors across a card. Applications must still be free to arrange controls using ordinary egui panels, layouts and containers.

### 7.3 Status timing and repaints

For genuine unresolved work, use a small configurable spinner delay (for example 150–250 ms, a starting suggestion to tune against the demo). If a result is available before the delay, avoid flashing the spinner. A placeholder and disabled state, when required for correctness, are immediate; delay only the cosmetic busy indicator. Never delay displaying a current result merely to keep a spinner visible, or disguise stale data as current during the delay.

Keep timing state in the presentation layer, scoped to the current model lifetime, control and work attempt. Do not restart the delay every frame. Request a timed repaint for the threshold, and animate only while the indicator is visible. Result publication, accepted edits, errors and changes in activity request appropriate repaints; identical repeated demand does not.

Use monotonic timing for presentation delays. Make timing injectable or otherwise deterministically testable. Avoid busy loops, polling the engine from rendering code, unconditional repaints and unnecessary logging in production.

### 7.4 Stable identity without persistent UI state

Use the model lifetime/generation, persistent module or parameter identity, and presentation location to derive widget identity. Never use a collection position, current scenario ID or graph revision as the sole widget identity. Reordering groups and editing unrelated parameters must not reset focus, draft values or open controls.

Ordinary bindings should have a safe default identity derived from their parameter and stable egui scope. Support explicit placement when rendering the same parameter twice in one scope or when an application needs multiple distinct views. Avoid relying solely on display labels, especially translated or editable labels. Document duplicate identity behavior and detect accidental collisions in debug/test builds where feasible.

A module scoping helper should replace repeated manual `push_id((generation, module_id), ...)` calls. Keep the currently restored model's lifetime part of the identity so unrelated models with matching keys cannot share drafts. Prune retired/incompatible controls without scanning or retaining unbounded history unnecessarily. Transient state need not survive application restart.

## 8. The target demo authoring experience

This is the desired direction, not a promise that the following code compiles unchanged against the present API. The actual demo should establish the smallest viable signatures and borrow/lifetime model.

```rust
fn render_plan(ui: &mut egui::Ui, view: &View<Plan>, gw: &mut UiFrame<Plan>) {
    let model = view.model();
    let config = view.scenario().config();

    gw.text(ui, "Budget / employee", model.budget_per_employee);

    for (company_key, company) in model.companies.iter() {
        gw.scope(ui, company.module_id(), |ui, gw| {
            ui.heading(&config.company(company_key).name);
            gw.text(ui, "Company code", company.code);

            if ui.button("Add group").clicked() {
                gw.command(add_group(company_key.to_owned()));
            }

            for (group_key, group) in company.groups.iter() {
                gw.scope(ui, group.module_id(), |ui, gw| {
                    ui.separator();
                    ui.strong(config.company(company_key).group_name(group_key));
                    gw.text(ui, "Headcount", group.headcount);
                    gw.selector(ui, "Department", group.department, company.departments);
                    gw.value(ui, "Allocation", group.allocation, |v| format!("${v}"));

                    if ui.button("Remove").clicked() {
                        gw.command(remove_group(company_key.to_owned(), group_key.to_owned()));
                    }
                });
            }
        });
    }
}
```

`add_group` and `remove_group` are domain-defined command constructors, not Graphwright functions. Domain configuration mutation and initial parameter values stay in application code. The example omits move buttons, file actions and styling for readability; the implemented demo should retain them.

The standard host integration should supply a coherent view and frame to this render function, finalize queued work and notify egui without exposing tokens or requiring the app to shuttle actions up through the module tree. Ideally the application has a session, binding/presentation state and genuinely application-specific state such as the file path and directory simulator. It should not need a parallel collection of group UI objects or copies of committed parameters.

Compare the old and new demo using responsibilities rather than just line count. Domain code and desired styling are legitimate. Repeated dispatch, token management, demand submission, manual busy flags, stale-value selection and widget identity plumbing are candidates for removal.

## 9. Codebase organization

Keep the current Cargo workspace boundaries. Do not split the headless core into additional crates for this milestone. Internal modules can help separate the concerns that currently share large `lib.rs` files. A possible structure once justified by implementation size:

```text
graphwright/
  src/engine/
    execution.rs               # Existing executor and cache-key semantics
    reuse.rs                   # Optional shared validity/reuse logic
    snapshots.rs               # Immutable scenarios and transactions
    ...
  crates/graphwright-session/
    src/
      lib.rs                   # Public facade
      view.rs                  # Captured views and typed observations
      demand.rs                # Demand registration and coalescing
      worker.rs                # Scheduling and publication
      command.rs               # Optimistic command/batch lifecycle
    tests/
      lifecycle.rs
      validity.rs
      scheduling.rs
  crates/graphwright-egui/
    src/
      lib.rs                   # Public facade
      frame.rs                 # Host integration and intent collection
      binding.rs               # Typed bindings, drafts, conflicts, identity
      presentation.rs          # Historical content and status policy
      layout.rs                # Shared geometry/feedback slots
      widgets/                 # Text, selector and value built on primitives
    tests/                     # Or retain existing src/tests.rs initially
  apps/graphwright-demo/
    src/
      main.rs                  # Startup and host
      model.rs                 # Domain model, resource and configuration
      ui.rs                    # Domain presentation, when useful
      commands.rs              # Domain structural commands, when useful
  docs/
    graphwright-ui-api-design-v2.md
    graphwright-ui-api-design-v3.md
```

This is an illustrative destination, not a mandatory file-by-file migration. Extract modules when they clarify responsibilities. Avoid mechanical moves that obscure the behavioral changes under review. Existing public facades can re-export types as appropriate.

The dependency direction remains demo/application → egui adapter → toolkit-independent session → headless core. The core already contains session/history-related infrastructure (`src/engine/session.rs` and typed snapshot session APIs); inspect and reuse existing facilities where appropriate rather than establishing another independent source of computational truth. UI timing, layout, drafts and widget IDs must stay outside the core and preferably outside the toolkit-independent session. No egui dependency may enter the headless crate.

## 10. Implementation sequence

Make each phase independently reviewable. Preserve the working demo and headless tests throughout. Do not combine a large code reorganization, scheduler redesign and widget overhaul in one change.

| Phase | Work | Exit criterion |
|---|---|---|
| 0 — Baseline | Instrument the demo and reproduce the problematic state transitions. Record layout measurements, operation counts, repaint requests and timings. | A repeatable failing test for unrelated edits disabling selectors; a controlled fast/slow workload. |
| 1 — Validity | Reuse core validity evidence; atomically carry forward proven-current values; retain compatible historical values for unresolved nodes. | Unrelated edits and compatible reordering do not trigger loading or reexecution of unaffected lookups. |
| 2 — Execution | Preserve safe cache reuse across edits; distinguish waiting/actual execution; progressively publish results and improve independent work scheduling. | Fast outputs appear while independent slow acquisitions are blocked; obsolete completions cannot corrupt current values. |
| 3 — Commands | Introduce one frame-level intent collector and lifecycle, with structural edits and candidate initialization. | Parameter and structural actions work without stale-token plumbing or lost commands; failures are explicit and atomic. |
| 4 — Bindings | Extract typed editing, observation and stable identity primitives; build existing controls on them. | A custom widget and dynamic collection use the common machinery without bespoke lifecycle code. |
| 5 — Presentation | Standard field layout, stable historical content, delayed indicators, predictable feedback and repaint policy. | Control positions and safe editability remain stable across transient statuses; long diagnostics do not shift unrelated controls. |
| 6 — Demo | Refactor the existing application to consume the new API; exercise complete save/open/edit/refresh lifecycle. | All current demo capabilities remain; ordinary render functions contain domain presentation and domain intents, not coordination machinery. |

Some work may be reordered if an early prototype exposes an API constraint, but correctness of validity and publication should precede broad cosmetic fixes. If incremental/concurrent execution requires more headless work than anticipated, keep the current serial executor as a safe fallback and document the limitation rather than weakening snapshot or cache invariants.

## 11. Acceptance tests and measurements

Use deterministic channels, barriers, execution counters and controlled clocks where possible. Avoid tests that depend solely on arbitrary sleeps, timing luck or screenshots. Retain the existing layout test and lifecycle tests; add tests that exercise the entire integrated path.

### 11.1 Validity and external data

- Start with two companies and several groups, resolve all displayed outputs, then repeatedly change budget and individual headcounts. Department selectors must remain current and enabled in every published view; the acquisition count must not increase. Assert the actual sequence of observed statuses, not merely the final value.
- Change a company code. Only its dependent choices become unresolved; other compatible current values remain current. The selected department parameter is not overwritten.
- Refresh the directory after changing the simulator mode. Explicit invalidation forces the requested lookup despite unchanged parameter values. Old results are visibly historical until the replacement resolves. Failure remains visible and does not cause automatic retries on each frame.
- Reorder, add and remove keyed groups. Check retained result validity, correct typed rebinding, initial values for new groups, retirement of removed entries and unchanged unaffected parameter versions.
- Exercise transitive dependencies, changed constants, operation signatures, resource context, invalidation generations, conditional branches and missing evidence. The reuse proof must agree with the core's existing rules and must not run domain operations. Include cases where type and stable ID match but the computational key does not.
- Retain earlier views and executions across updates and cache eviction. Their values and provenance remain unchanged; a new view never misrepresents an old execution as having occurred in the new scenario.

### 11.2 Scheduling and supersession

- Block a slow lookup using a channel. Request an independent cheap result and verify it becomes current before releasing the slow lookup. Do not confuse a target being queued with its operation running.
- Request multiple outputs sharing the same slow dependency. Verify one resolved dependency version and one acquisition per relevant execution scope, including across progressive publication.
- Submit repeated identical demand. Assert no duplicate scheduling, unnecessary notifications or acquisition. Verify failed targets are not retried until an explicit action.
- Edit parameters and perform structural changes while an acquisition is blocked. Release obsolete work in adversarial order. No stale result or diagnostic can be published as current. Unchanged safe work may be reused only under the core reuse contract.
- Open a saved model while a prior model is evaluating. No old result, cache realization, command or draft leaks into the new lifetime. Explicit invalidation still bypasses pre-refresh entries.
- Exercise independent failures, retry, dropped demand, inactive branches, shutdown and rapid edits. Queue size and worker concurrency remain bounded.

### 11.3 Commands, restoration and bindings

- Commit a parameter edit and a compatible structural edit from the same frame; both are applied to one valid candidate. Test conflicting edits, removed targets and failed validation, proving that no partial state is published.
- Verify documented New/Open/Save ordering and error behavior; invalid restore does not replace the current model. Demand is correctly registered after both successful and rejected transactions.
- Exercise repeated egui passes for a single interaction; Add group, Remove, Apply and Refresh execute at most once per accepted action.
- Render two controls for the same parameter. Clean controls reflect the same committed value; dirty drafts remain local and conflicting changes are reported rather than silently overwritten.
- Reorder a group while its editor has focus or a draft. The control remains associated with the same persistent identity. Delete or replace the group and verify that stale transient state is not applied elsewhere.
- Save a model, reopen it in a fresh session and render with the same UI definition. Group structure and committed values restore without widget initialization or UI serialization. Computed options may arrive later or differ; the saved parameter remains visible and authoritative.

### 11.4 Layout and responsiveness

- Capture the rectangles and cursor positions of fields and subsequent controls at representative wide/narrow viewports (including the current 400-pixel layout boundary). Verify unchanged geometry within an agreed small pixel tolerance for clean, dirty, loading, ready, stale, failed and long-error states at fixed layout constraints.
- Check that previously focused controls remain usable after unrelated updates and that selector enabled state does not oscillate for proven-current options.
- Test the spinner delay with controlled time: fast completions do not flash an indicator; long operations show one; completion removes it; no indefinite animation remains after settling.
- Verify that render calls do not execute operations or wait for blocked computations. Measure interaction/render latency during slow operations and during large collection updates. Establish baseline and post-change median/tail latency rather than claiming an unmeasured frame-rate target.
- Record operation counts, result publication counts, ready-to-pending transitions for unaffected nodes, and repaint activity at idle. Idle views should settle without repeated demand-driven work or repaint storms. Inspect retained memory and queue size during rapid edits and replacement.

Run the repository's existing formatting, build, tests, Clippy, documentation and feature checks, plus targeted session/egui/demo integration tests. Manually run the actual demo through repeated budget edits, group reordering, directory refresh, offline failure/recovery and save/open. Static analysis and synthetic layout tests cannot by themselves establish that visual flicker is resolved.

## 12. Definition of done

The milestone is complete when the existing workforce demo demonstrates all of the following:

1. Loading a saved model automatically determines the group UI and committed parameter values, without saving widget state.
2. Unaffected results remain current across ordinary edits. The UI does not flash loading states for computationally valid data.
3. Genuine slow work is observable without blocking interaction or delaying independent results unnecessarily. Compatible previous content remains stable and honestly labeled.
4. Dynamic collections, typed bindings, refresh and file actions work through one coherent interaction lifecycle. Rendering functions do not need to propagate tokens, dispatch chains or manual demand logic.
5. Drafts and identities remain stable during ordinary edits and reordering, and are safely isolated on model replacement.
6. Existing headless semantics, cache correctness, external data behavior and historical immutability remain intact.
7. New tests demonstrate these properties and the refactored demo is materially simpler. Any remaining limitations are documented with concrete evidence.

The engineering priority is not maximum widget count or abstraction count. It is to make the ordinary case straightforward, while leaving custom UI authors access to the underlying observations and transactions.

**The headless library removes computational coordination boilerplate. The UI library should remove presentation coordination boilerplate.**

## Appendix: reviewed sources

Repository paths and line anchors refer to `main` as inspected during design; they may move as the implementation evolves. The demo files were identified at blobs `6161c36810372d12a51c19269c5abf8524c86bec` (`main.rs`) and `9750087f640f47e752810cdfc00706584aafc50e` (`model.rs`). The local UI v2 document was also reviewed. The locally available core v4 draft predates the latest parameter revisions; this proposal follows the current repository and agreed parameter-only persistence semantics rather than its older terminology.

- [Demo command dispatch and frame finalization](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/main.rs#L38-L96), [render lifecycle](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/main.rs#L99-L234) and [nested group rendering](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/main.rs#L237-L338).
- [Demo model declarations](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/model.rs#L17-L74), [directory simulator](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/model.rs#L143-L182) and [group command implementation](https://github.com/stojl/graphwright/blob/main/apps/graphwright-demo/src/model.rs#L249-L330).
- [Session history and target evaluation](https://github.com/stojl/graphwright/blob/main/crates/graphwright-session/src/demand.rs#L127-L218).
- [Session candidate publication and demand coalescing](https://github.com/stojl/graphwright/blob/main/crates/graphwright-session/src/lib.rs#L181-L257) and [background worker](https://github.com/stojl/graphwright/blob/main/crates/graphwright-session/src/lib.rs#L307-L363).
- [Egui text, observation and value controls](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/lib.rs#L57-L182), [selector, identity and commit](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/lib.rs#L184-L311) and [existing layout regression test](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/tests.rs#L114-L168).
- [Core execution provenance and records](https://github.com/stojl/graphwright/blob/main/src/engine/execution.rs#L83-L151), [cache key](https://github.com/stojl/graphwright/blob/main/src/engine/execution.rs#L441-L470), [dependency and conditional evaluation](https://github.com/stojl/graphwright/blob/main/src/engine/execution.rs#L850-L965), and [cache-key construction and reuse](https://github.com/stojl/graphwright/blob/main/src/engine/execution.rs#L1022-L1127).
- [Core readiness](https://github.com/stojl/graphwright/blob/main/src/engine/snapshots.rs#L233-L290), [structural transaction candidate](https://github.com/stojl/graphwright/blob/main/src/engine/snapshots.rs#L628-L726) and [evaluation/cache handling](https://github.com/stojl/graphwright/blob/main/src/engine/snapshots.rs#L728-L825).
