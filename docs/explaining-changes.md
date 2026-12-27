# Explaining why a number changed

Studio can show that two runs differ and where the difference starts. This note looks at how to go further and say how much each change contributed. It is a proposal. Statements about current behavior were checked against the code on 2026-12-27, and the numbers come from throwaway experiments.

The main idea is an ordered list of steps from the baseline to the candidate, evaluated one at a time. Structural edits then become steps alongside parameter changes. Git history adds hints about code changes when it is available.

## What happens today when the structure differs

Values are matched by stable identity, so a comparison still works when the two models have different shapes.

| Change between the runs | What the comparison reports |
|---|---|
| A group is added through configuration | Its nodes are `Added`. The sum that now includes it is `Changed`, with `structure_changed` set. |
| A node is renamed | One `Removed` node and one unrelated `Added` node. Declaring `@ "stable-key"` avoids this. |
| A value type gets a new schema | `Incompatible`. The values are not compared. |
| The root model has another definition | The comparison is refused. |
| A function body is edited and nothing else changes | The changed values are found, but Studio gives no reason for them. |

There are three gaps.

- **Edited code goes unmentioned.** The report sets `implementation_unverified`, and Studio never shows it. Without a build identity, two builds of the same crate version cannot be told apart.
- **Renames cannot be mapped in Studio.** `compare_run` accepts explicit node mappings. Studio uses `compare_with`, which does not.
- **A structural change has no size.** Studio shows that a group was added. It does not show how much of the total change came from it.

## Decompose a change into ordered steps

Start from the baseline, apply one change at a time, and evaluate the target after each. The differences between neighbours always add up to the total change. The experiment changed four things in the portfolio, which moved the liability from 4,678,122 to 5,807,567, a rise of 1,129,445.

| Step | Shock, basis, discount, group | Group, discount, shock, basis |
|---|---:|---:|
| Set the shock to 1.5% | 0 | 0 |
| Switch to the stress basis | +407,772 | +525,511 |
| Raise the discount rate to 6% | −277,392 | −341,194 |
| Add a group | +999,064 | +945,128 |
| **Total** | **+1,129,445** | **+1,129,445** |

This already works with `edit`, `reconfigure` and `evaluate`. Reuse keeps it cheap: adding the group last evaluated 4 nodes and reused 15.

The experiment also showed what the design has to handle.

- **Order changes the answer.** The basis is worth 408 thousand or 526 thousand depending on when it is applied. The order is part of the result and has to be saved and shown with it.
- **Some changes only make sense together.** The shock alone contributes nothing, because the base basis ignores it. The step list needs named groups, such as "stress" for the shock and the basis.
- **Some orders pass through an invalid state.** Switching the basis before setting the shock leaves the liability blocked, since the shock has no default. The step should be reported as having no value and suggest grouping it with the next one. Its effect must not silently move to the next step.

The right order depends on who is reading the numbers and what they want to see, so the reader should choose it. The application can evaluate every combination of the named changes and save the results. Studio can then show any order at once, without the model's code. This takes 2ⁿ evaluations for *n* changes: 16 for four and 64 for six. Beyond about eight, group changes or fix part of the order.

### Where it belongs

Studio reads saved files and has no access to the model's code, so it cannot evaluate the steps itself. The application would compute the decomposition and save it, and Studio would display it.

- **Engine.** Take a base scenario, named changes and a target. Evaluate the combinations and save them as one file. Unlike `sweep`, changes are combined and may alter the structure.
- **Studio.** Show a waterfall for the selected value and let the reader rearrange the steps. Selecting a bar compares the runs on either side of it, using the map that exists today.

If every combination keeps all its values, any numeric node can be decomposed, not only the target. That also allows a table of steps against modules, such as how much of the basis change came from each company.

## Use git history for hints

Git history gives the reader places to look. It does not establish why a value changed, and nothing else in Studio depends on it. When history is missing, the section is absent and the comparison works as before.

The model usually lives in the user's own repository, with Graphwright as a dependency. Studio reads a local clone of that repository. It needs no build and no change to the user's project.

| Available | Shown |
|---|---|
| Both runs recorded a commit | Changes between those commits |
| A repository, but no recorded commits | Commits dated between the runs, labelled as a guess based on time |
| No repository, or the function is not found | Nothing |

The starting point is a calculation whose result differs although its inputs are equal. Its record names the function, such as `pricing::model::discount`. The function itself is often unchanged while something it uses was edited, so its own history is not enough.

1. `git log` over the period gives the edited lines and the function around each edit.
2. `git grep` finds where each edited name is used, and in which function.
3. Repeating step 2 until it reaches the calculation's function links the edit to the calculation.

Linked commits come first. All others stay visible under **Other changes**. In an experiment with three commits, this linked an edited helper and an edited constant to `discount`, which was not edited itself, and left an unrelated commit unlinked.

The links are approximate. Git labels an edit outside a function with the function above it, so the name has to come from the edited line. Functions that share a name are confused, and uses through traits or macros can be missed. A run may also come from an older build or from uncommitted code.

The wording should match that uncertainty.

- Say "`discount` uses `discount_factor`, which was edited in this period". Do not say that the edit caused the change.
- Say "no related edits found". Do not say that the code did not change.

## Show large collections as tables

A portfolio of 10,000 policies is usually one value holding many records. Studio shows it as a single box labelled "list of 10000" and compares it by position. The experiment compared the same policies stored in a vector and in a map keyed by policy ID.

| Change between the runs | `Vec` | `BTreeMap` by ID |
|---|---:|---:|
| The same policies in another order | 19,889 parts differ | Equal |
| The first policy is removed | 19,999 parts differ | 1 part differs |

One module per policy would let Studio trace each one, but it is too heavy. With a separate 10,000-policy model, it took 40,002 nodes and a 107 MB file. The list version took 4 nodes and 3.7 MB.

### Advice for model authors

- **Let the type say whether order matters.** Use `BTreeMap<PolicyId, Policy>` when it does not, and `Vec` when it does, as in yearly cash flows.
- **Avoid `HashMap` for values that are summed.** Its order can vary, and adding floats in another order rounds differently. Shuffling the vector changed the last digits of the total.
- **Reject duplicate IDs** when building the map. Otherwise the last record silently replaces the others.
- **Return keyed results per policy** before adding them up. A function that returns only a total leaves nothing to look into.
- **Use modules for the large groups**, such as products. A list is recalculated as a whole, so this also limits the work after an edit.

### What Studio should add

- Show a keyed map as a table, with a summary of the rows added, removed and changed, the totals and the largest movers.
- Follow one key through every map that contains it. This shows that a policy's input and result both changed. It does not prove that one led to the other, because Graphwright sees the calculation as a single step.
- Group rows by a column, such as product.
- Never ignore the order of a `Vec` by itself. Matching its rows by an ID field can come later.

## Separate rounding from real changes

Studio and `graphwright diff` always compare exactly. A saved run holds values and no comparison rules, so whoever runs the comparison decides what counts as equal.

| Comparison made by | Rules |
|---|---|
| The user's code, passing `Comparators` | The user's for those types, exact for the rest |
| Studio or `graphwright diff` | Exact |

Comparators are Rust functions in the user's project. They suit automated checks, where the author decides which differences matter. They never affect evaluation or reuse. The built-in `FloatTolerance` applies only to plain floats, not to floats inside a map or another type.

- **Add a tolerance setting to Studio** that also covers numbers inside lists and maps. One part in a billion is a reasonable start.
- **Let Studio open a saved comparison** later, so that it can show the result of the user's own rules. A `Report` can already be saved, but it does not name the two runs it compared. Studio should state whose rules are in use and never combine them with its own.

Tolerance can mislead in three ways.

- **Noise can cause a real change.** In the experiment, rounding pushed a value over a limit and a result went from 0 to 1,000. With a tolerance, the change appeared to start at the limit. Studio should say that the inputs differ slightly.
- **A total can hide a small real change.** The policy's own row still shows it.
- **Small drifts add up** when each run is compared only with the previous one. Compare with a fixed baseline.

## Keep private data out of saved runs

Saved runs are readable JSON. Retained values are written to them, and `Retention` controls which. A parameter's default is always written as part of the model description. In the experiment, the original portfolio was still in the file after the parameter had been set to another one.

Declare parameters that hold real data without a default and set them afterwards. The user documentation should say this whatever happens to the rest of this proposal.

## Suggested order

1. **Document the advice** on keyed maps and private data. It applies today and needs no code.
2. **Try Studio on a large run.** While writing this note, it was only opened on a small sample.
3. **Say when the code may have changed.** Studio already has this information and does not show it.
4. **Add the git hints** next to that message.
5. **Add the tolerance setting** and tables for keyed maps.
6. **Build the decomposition** for parameters and structure, with a waterfall the reader can rearrange.
7. **Accept rename mappings and saved comparisons** in Studio.

## Open questions

- Who names and groups the changes? They could be written by the author or derived from the two saved models.
- Should related parameters be grouped by module by default?
- What should a step show when the target is not a number, or when it fails?
- Should external data that was refreshed between the runs be a step of its own?
- Should a parameter be able to keep its default out of saved runs?
