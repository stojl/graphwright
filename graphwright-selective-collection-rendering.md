# Selective collection rendering in Graphwright

## Motivation

An application should be able to render any subset of an editable collection while keeping typed bindings, stable widget identity, and structural edit actions. This supports filtered lists, inspectors, and master-detail layouts with the same member editor.

Today, `EditableCollection::rows` visits every member in collection order. It establishes a stable widget scope and supplies `RowActions` for each callback. `show_rows` adds the standard headings and controls. These helpers work well for a vertical list. A detail view can already render selectively by branching inside the callback, but it still traverses and scopes every member. [Collection implementation](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/collection.rs#L122-L140)

## Proposed API

| Operation | Behavior |
| --- | --- |
| Read ordered members | Expose stable keys and display names from the captured view. Reading metadata creates no widgets and requests no computation. |
| Render a member by key | Invoke the caller’s renderer in that member’s stable widget scope, with its typed entry and the same actions available through `rows`. Return `None` if the key is absent. |
| Render all members | Keep `rows` and `show_rows` as conveniences that share the same scoping and action behavior. |

A possible call shape is `groups.show_member(gw, key, |gw, entry, actions| { … })`. The application owns the layout and selection policy. The reusable member editor takes the member and the inputs it needs, such as the company’s department choices. The company card can retain its original signature. A useful API design test is whether extracting that editor into a named function requires spelling out collection plumbing or lifetimes unrelated to the editor.

## Example with tabs

Build the tab strip from the ordered member names and store the active group’s stable key in UI state scoped to its company. Render the selected member below the strip. A rename updates the label, and a reorder moves the tab while preserving selection. If the selected group is deleted, the layout chooses a fallback or shows an empty state. A searchable sidebar can use the same member metadata and editor.

## Computation and edits

Rendering a binding with `observe` requests its result. If allocation is observed only in an open editor, that editor directly requests only its own allocation. A visible company total that depends on `groups[*].allocation` still evaluates the allocations it needs across the collection, including hidden groups. Graphwright can reuse results that are still valid. [Observation API](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/lib.rs#L97-L101) · [Collection aggregate example](https://github.com/stojl/graphwright/blob/main/README.md#L79-L123)

Structural edits should continue to target stable keys and use the existing checked configuration edit path. Member metadata, lookup, and actions should all refer to the same captured view. This keeps selective rendering consistent with the existing all-member helpers. [Checked structural edits](https://github.com/stojl/graphwright/blob/main/crates/graphwright-egui/src/collection.rs#L142-L185)
