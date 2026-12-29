# Editing a model from a CLI, an agent or the GUI

A model can be changed interactively through egui, and with `graphwright-cli` from a terminal. This note collects what a CLI needs, how agents could use it, and whether the GUI should edit a model in the same way. The access to parameters by ID and the basic CLI are built. The rest is a sketch, and statements about current behavior were checked against the code on 2026-12-28.

The proposal is a basic CLI that changes parameters, first as whole values and then by entry in a map. It also gives a principle for front ends, [inputs hold what the user entered](#inputs-hold-what-the-user-entered).
## What exists today

| Step | Without typed handles |
|---|---|
| List parameters with labels and paths | `graph.description()` |
| Find one by its path | `Description::find` |
| Request and read a published result | `published_target(id)` and `published_value(id)` |
| Read or change a parameter | `Scenario::get_json` and `Transaction::set_json`, `clear_id` and `reset_id` |

The `graphwright` command only reads saved files. In egui, results have the generic `show_published`, but each input is connected by hand. A generic CLI has no such code to rely on, so it edits parameters by their ID.

## A CLI for every model

The CLI is a library, `graphwright-cli`, that works for any model. It has to be compiled with the model, because a saved file does not contain its functions. The simplest program is one line.

```rust
fn main() -> ExitCode {
    graphwright_cli::run::<Portfolio>(groups(2, 3))
}
```

```text
> params market
> set market.discount 0.04
> show liability
> undo
> save
```

`set` replaces the whole value of a parameter, or one entry of a map. [CLI sessions](cli-sessions.md) has the details.

| Who | Provides |
|---|---|
| The library | The commands above, and `clear`, `reset`, `compare` and `open` |
| The model and its types | Valid values |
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
> set @base market.discount=0.04 as low-rate
> compare @base @low-rate liability
```

Agents add some requirements. Most of them help people too.

- **Refer to scenarios by name.** An agent compares alternatives, and a hidden "current" scenario is easy to lose track of.
- **Do not depend on the loop.** Agents often run each shell command as a separate process. Several commands can be piped into one call, but a slow model starts with an empty cache each time. This is the main reason for an MCP server.
- **Make the model discoverable.** A person may know that `basis` is `Base` or `Stress`, but an agent has to find out. Labels, descriptions, current values and clear errors help. A description of the allowed values and fields would help more, and does not exist for parameters today.
- **Report everything an edit changed.** If a new product also changes the fee, the reply must say so. Otherwise the whole effect may be credited to the product.
- **Do not overwrite files by default.** An agent saves its proposal to a new file and a person reviews the difference.

The commands should therefore be designed to work for an agent first, with readable output and shortcuts for people on top.

## Inputs hold what the user entered

An input control shows and changes what the user entered, and nothing else. If the model uses another value, such as a default, a front end can display it, but apart from the input and never merged with it. How it is displayed is up to the application.

A field that holds a calculated value until someone types in it breaks this. The user cannot tell an entry from a default, and a default can be saved as if it had been entered.

### Example

Data is loaded with a default for `a` and sometimes for `b`. A missing `b` is `f(a)`. The user can enter both, and a new `a` sets `b` to `f(a)`, also if `b` was entered before.

| | What it is | In the model |
|---|---|---|
| Loaded | Defaults from the data | A node |
| Entered | What the user entered, empty at first | A parameter, and the only input |
| Used | The values the rest of the model uses | A node |

```rust
pub struct Loaded { a: f64, b: Option<f64> }
pub struct Entered { a: Option<f64>, b: Option<f64> }

fn terms(loaded: &Loaded, entered: &Entered) -> Terms {
    let (a, b) = match entered.a {
        Some(a) => (a, f(a)),
        None => (loaded.a, loaded.b.unwrap_or(f(loaded.a))),
    };
    Terms { a, b: entered.b.unwrap_or(b) }
}

impl Entered {
    /// A new `a` forgets the `b` that was entered.
    pub fn with_a(self, a: Option<f64>) -> Self { Self { a, b: None } }
}
```

This was run on 2026-12-29 with `f(a) = 10a`, a loaded `a` of 5 and a loaded `b` of 40.

| The user | Entered | Used |
|---|---|---|
| Does nothing | –, – | 5, 40 |
| Enters 90 for `b` | –, 90 | 5, 90 |
| Enters 7 for `a` | 7, – | 7, 70 |
| Clears `a` | –, – | 5, 40 |

It needs nothing new from Graphwright. The GUI calls `with_a`. In the CLI, `set entered {"a": 7}` leaves `b` out and so clears it.

What clearing an input does to another is specific to each case. A fee entered for a product should go when the product is cleared, while a comment should stay. The rule therefore belongs to the type and not to Graphwright. The CLI does not know it, since a field that is left out is simply not entered. Its reply must always list what was lost as well as what was set.

### Considered and left out

These were designed for the example and turned out not to be needed.

- **Setters that the CLI can find**, so that `set entered.a 7` runs `with_a`. Reconsider if giving the whole value becomes a burden.
- **A link from a result to its input**, so that `set terms.a 7` changes `entered.a`. It would merge the two again.
- **Named functions that set several parameters.** A function on a `Transaction` does this in Rust today. Reconsider if the CLI needs one.

## Open questions

**CLI and agents**

Which parameters it may change is settled in [CLI sessions](cli-sessions.md#parameters-that-are-not-pub).

- Should it change the structure, such as adding a company? See [below](#changing-the-structure).
- Should it show results that are not published?
- Where should the description of allowed values come from? It could be derived from the type or written by the author.
- How much should a reply contain? A large result could fill an agent's context, so it may need limits or a summary.
- Should a saved proposal record that an agent made it, and why?

**GUI**

- Would a generic form for any parameter be useful? It would need the same description of fields as an agent.

## Possible order

1. **Write out sessions by hand** for the portfolio and covers examples, one as a person and one as an agent. Done in [CLI sessions](cli-sessions.md).
2. **Add `get` and `set` by node ID and JSON** to the core. Done, see [Edit parameters without their types](advanced.md#edit-parameters-without-their-types).
3. **Build the basic CLI** with named scenarios, and text and JSON output. Done in `crates/graphwright-cli`.
4. **Add entries of maps.** Done.
5. **Add the MCP server** if starting with an empty cache turns out to matter.

## Changing the structure

Undecided, and nothing is built. The first question is who would add a group from a terminal, and why. Trying out a new company, entering a real portfolio and letting an agent suggest changes need different things. Until then, a new structure comes from the configuration the program starts with.

**Settled:** the CLI stays within the structure of the model. It could at most add or remove members of a collection that the model declares with `for`. A new kind of module, node or formula is a change to the Rust code.

`Engine::reconfigure` already rebuilds a model from a changed configuration and keeps edited parameters. In the portfolio example, the configuration only holds the starting values of a group. Tried on 2026-12-29:

| Edit | Result |
|---|---|
| Change `annual_payment` in the configuration of an existing group | The parameter keeps its value, without an error |
| Copy the configuration of a group whose payment was edited | The copy gets the starting value, not the edited one |
| Change the ID of a group | Its edited payment is lost and returns to the starting value |
| Remove a group and add the same ID again | An error, since a retired identity requires explicit restoration |

So editing the configuration as raw JSON would be misleading.

**An idea, not decided:** `add company_0.groups[pension] {…}` and `remove company_0.groups[group_1]`, as for entries of a map. Existing groups are still changed with `set`. The CLI cannot see where a group belongs in the configuration, because `for group in spec.groups` is Rust code. The author would declare that for each collection that may change, and the others stay closed.
