# Editing a model from a CLI, an agent or the GUI

A model can be changed interactively through egui, but there is no way to do it from a terminal. This note collects what a CLI would need, how agents could use it, and whether the GUI should edit a model in the same way. It is a proposal that needs more thought. Nothing here is built, the code is only a sketch, and statements about current behavior were checked against the code on 2026-12-28.

There are two parts, and the first does not depend on the second.

1. **A basic CLI** that changes whole parameter values. This covers nearly every parameter in the examples and makes sense on its own.
2. **Edits defined by a type**, for structs where changing one field affects another. The CLI, agents and the GUI would collect edits in their own ways, and the core would apply them. This design is still open.

## What exists today

| Step | Without typed handles |
|---|---|
| List parameters with labels and paths | `graph.description()` |
| Find one by its path | `Description::find` |
| Request and read a published result | `published_target(id)` and `published_value(id)` |
| Read or change a parameter | Missing. `get` and `set` need a `Param<T>`. |

The `graphwright` command only reads saved files. In egui, results have the generic `show_published`, but each input is connected by hand. A generic CLI has no such code to rely on, so it needs a way to edit any parameter.

## A CLI for every model

The CLI would be a library, `graphwright-cli`, that works for any model. It has to be compiled with the model, because a saved file does not contain its functions. The simplest program is one line.

```rust
fn main() -> ExitCode {
    graphwright_cli::run::<Portfolio>()
}
```

```text
> params market
> set market.discount 0.04
> show liability
> undo
> save
```

`set` replaces the whole value. If a type defines its own edit, `set terms product=Premium` could later give only some of its fields.

| Who | Provides |
|---|---|
| The library | The commands above, and `clear`, `reset`, `compare` and `open` |
| The model's types | Valid values, and later their own edits |
| The application, if needed | The starting configuration, resources, migrations and its own commands |

- **Keep commands apart from the terminal.** A command returns a structured result, which is then printed as text or JSON. This makes it testable, and lets an application use it in its own tool.
- **Start with a loop that also reads piped commands.** Running one command per process would start with an empty cache each time.
- **Name scenarios.** Each edit makes a new scenario that can be referred to and compared. `undo` is a shortcut for going back to the earlier one.
- **Use `Engine` directly.** `Session` handles background work and outdated views, which a CLI that waits for each answer does not need. Scenarios are immutable, so keeping the earlier ones is cheap.

The one-line version should be useful for the portfolio and covers examples. If it is not, the missing part probably belongs in the core or in the types.

## Agents

An agent can try many assumptions quickly, but it should not do the arithmetic itself. Here the numbers come from the model, and each run can be saved and checked in Studio.

| Way in | Suits |
|---|---|
| The CLI with JSON output | Agents that can run shell commands |
| An MCP server | Agents that call tools. It keeps running, so the cache and the open scenarios remain between calls. |

Both would use the same commands. The CLI comes first, and the MCP server is a thin layer on top. Like the CLI, it has to be compiled with the model.

```text
> set base market.discount=0.04 as low-rate
> compare base low-rate liability
```

Agents add some requirements. Most of them help people too.

- **Refer to scenarios by name.** An agent compares alternatives, and a hidden "current" scenario is easy to lose track of.
- **Do not depend on the loop.** Agents often run each shell command as a separate process. Several commands can be piped into one call, but a slow model starts with an empty cache each time. This is the main reason for an MCP server.
- **Make the model discoverable.** A person may know that `basis` is `Base` or `Stress`, but an agent has to find out. Labels, descriptions, current values and clear errors help. A description of the allowed values and fields would help more, and does not exist for parameters today.
- **Report everything an edit changed.** If a new product also changes the fee, the reply must say so. Otherwise the whole effect may be credited to the product.
- **Do not overwrite files by default.** An agent saves its proposal to a new file and a person reviews the difference.

The commands should therefore be designed to work for an agent first, with readable output and shortcuts for people on top.

## Three kinds of rules

| Rule | Where it belongs |
|---|---|
| Only some values are valid | The type's constructor. Decoding must enforce it too. |
| Changing one field affects another | The type's edit, described below |
| Several parameters must agree | A check inside `Engine::edit`, as today |

A parameter's codec is enough for scalars, enums and simple wrappers. It turns JSON into a value and enforces what is valid. Every parameter that can be saved has one.

It is not enough for a struct `{a, b}` where changing `a` also changes `b`, but changing `b` leaves `a` alone. The codec can check the resulting pair, but it cannot know that `a` was the field that changed. This case has come up in practice.

## When a struct needs its own edit

Take a product `a` with a fee `b`. The user picks a product, sets the fee by hand and then picks another product. What should the fee be?

| Answer | Model |
|---|---|
| Always the product's fee | A parameter for the product. The fee is a node. |
| The manual fee | A parameter for the product, an optional parameter for the manual fee, and a node that chooses |
| The new product's fee | One struct with its own edit |

The first two need nothing new. They also reuse more, since a change to a struct parameter affects everything that reads any part of it.

## Edits as partial values

An edit holds the fields that were given. What was left out matters.

| Given | Result |
|---|---|
| `a` | Set `a` and derive `b` |
| `b` | Set `b` and keep `a` |
| `a` and `b` | Set both and derive nothing |
| `a`, and `b` as `null` | Set `a` and leave `b` empty |
| `b` as `null` | Leave `b` empty and keep `a` |

```rust
enum Field<T> { NotGiven, Given(T) }

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TermsEdit {
    product: Field<Product>,
    fee: Field<Option<f64>>,
}

impl Terms {
    fn apply(&self, edit: TermsEdit) -> Result<Self, TermsError> { /* the rule for a and b */ }
}
```

- **`Field` separates "not given" from `null`.** With an ordinary `Option`, Serde reads both as `None`. If `b` cannot be empty, its type is `Field<f64>` and `null` is an error.
- **An empty field is not a missing parameter.** Clearing a parameter removes its whole value, and whatever needs it cannot be computed. An empty field is a value that the model's functions receive.
- **Only the resulting value is stored.** Restoring, resetting and migrating never replay an edit.
- **`set` still replaces the whole value.** An edit is a convenient way to change part of it, not a guard.
- **The edit type is free.** A partial struct is the suggested form. An enum suits edits such as "add a cover" or "raise everything by 5%".

A type could name its edit beside its schema, as in `#[graph(schema = "terms@1", edit = TermsEdit)]`. The core would then offer `tx.apply(param, edit)`, and a version that takes a node ID and JSON. The basic CLI only needs `get` and `set` in that form.

## Should the GUI edit in the same way?

They should probably share the edit but not how it is entered. A dropdown already has a typed value and does not need to go through text. A scalar editor already does the same as `set`.

Structs would gain the most. An egui editor writes a whole value today, so the application has to apply the rule for `a` and `b` itself. Two editors that write the same parameter in one frame are rejected as a conflict. With a shared edit, an editor could send only its own field, and a form could show the new fee before it is applied.

Three problems need an answer.

- **A form must send only what was touched.** If it sends every field, the old fee counts as given and is never derived.
- **The same value cannot be given on purpose.** A text editor drops a draft that equals the committed value. A user who wants to keep the current fee while changing the product has no way to say so.
- **Conflicts are tracked per parameter.** Applying one field would mark drafts of all the other fields as conflicted. That is right for the fee, but wrong for an unrelated field.

Drafts, conflicts, layout and the choice of widget would stay in the GUI. A default editor for each type was removed earlier and should not return through this.

## Open questions

**Edits**

- What did changing `a` do to `b` in the real case? It may have replaced it, adjusted it, or replaced it only if it had not been set by hand.
- Does an empty `b` mean that there is none, or that it should follow `a`? The second fits the model with an optional manual value.
- Should the saved model remember whether `b` was derived or given? A stored fee does not follow if the product's standard fee changes in later code.
- For a type with its own edit, is a JSON object an edit or a whole value? The two can look the same.
- What should an edit with no fields do?
- Is it a problem that an edit covers only one parameter? If `a` and `b` are separate parameters, the rule has to live in the application.

**CLI and agents**

- Which parameters may it change? The graph records whether a parameter is `pub`, but not whether the modules around it are.
- Should it show results that are not published?
- Should it change the structure, such as adding a company? That edits the configuration rather than a parameter.
- Where should the description of allowed values come from? It could be derived from the type or written by the author.
- How much should a reply contain? A large result could fill an agent's context, so it may need limits or a summary.
- Should a saved proposal record that an agent made it, and why?
- How should maps be entered? A map parameter is encoded as a list of pairs, which is awkward to type.

**GUI**

- Should the GUI adopt shared edits at once, or after the CLI has tried them?
- Would a generic form for any parameter be useful? It would need the same description of fields as an agent.

## Possible order

1. **Write out sessions by hand** for the portfolio and covers examples, one as a person and one as an agent.
2. **Add `get` and `set` by node ID and JSON** to the core.
3. **Build the basic CLI** with named scenarios, and text and JSON output.
4. **Add the MCP server** if starting with an empty cache turns out to matter.
5. **Settle type-defined edits** with the real `{a, b}` case. Sketch it as CLI commands and as an egui form. If one edit type suits both, the shared design holds.
