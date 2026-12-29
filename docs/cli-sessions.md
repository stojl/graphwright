# CLI sessions written out by hand

This is step 1 of [Editing a model from a CLI, an agent or the GUI](editing-models.md#possible-order). It plays through the portfolio and covers examples, once as a person and once as an agent, to see what the basic CLI needs.

The sessions were written before the CLI was built, and its layout differs in places. Fields of a value, `describe` and `in` do not exist yet. The totals and the quoted type errors come from running the models on 2026-12-29. Differences and percentages are calculated from those totals.

## A person with the portfolio

The model starts with `groups(2, 3)`, as in the example.

```text
> params market
market.inflation   0.02
market.discount    0.05
market.shock       (not set)
market.basis       "Base"

> show liability
liability   4,678,121.77

> set discount 0.4
error: market.discount: rate must be between 0% and 25%

> set discount 0.04
@s1 = @base with market.discount 0.05 → 0.04

> show liability
liability   4,944,332.48

> undo
now at @base

> set basis Stress
@s2 = @base with market.basis "Base" → "Stress"

> show liability
error: liability needs market.shock, which is not set

> set shock 0.015
@s3 = @s2 with market.shock (not set) → 0.015

> compare @base @s3 liability
liability   4,678,121.77 → 5,085,893.86   +407,772.08 (+8.72%)

> save stress.json
```

Changing one group shows why short paths and a scope help. The full path is `companies.company_0.groups.group_0.payment`.

```text
> use @base

> set payment 120000
error: payment matches 6 parameters
  company_0.group_0.payment
  company_0.group_1.payment
  company_0.group_2.payment
  company_1.group_0.payment
  company_1.group_1.payment
  company_1.group_2.payment

> in company_0.group_0
company_0.group_0> set payment 120000
@s4 = @base with companies.company_0.groups.group_0.payment 85000 → 120000
company_0.group_0> in /
>
```

## An agent with the portfolio

One piped call, with every scenario named, full paths and JSON replies.

```text
set @base market.discount=0.04 as low-rate
set @base market.basis=Stress market.shock=0.015 as stress
compare @base @low-rate liability
compare @base @stress liability
save @stress stress.json
```

```json
{"ok":true,"scenario":"low-rate","from":"base","changed":[{"path":"market.discount","before":0.05,"after":0.04}]}
{"ok":true,"scenario":"stress","from":"base","changed":[{"path":"market.basis","before":"Base","after":"Stress"},{"path":"market.shock","before":null,"after":0.015}]}
{"ok":true,"baseline":"base","candidate":"low-rate","results":[{"path":"liability","before":4678121.77,"after":4944332.48}]}
{"ok":true,"baseline":"base","candidate":"stress","results":[{"path":"liability","before":4678121.77,"after":5085893.86}]}
{"ok":true,"scenario":"stress","file":"stress.json"}
```

Numbers are rounded and node IDs left out here. The real reply would carry both in full.

## A person with covers

Anna's income cover becomes disability insurance. With only whole values, her other two covers have to be typed again, as a list of pairs.

```text
> set anna.choices [["family",{"Life":{"insured":500000}}],["income",{"Disability":{"benefit":2000,"waiting_months":6}}],["retirement",{"Pension":{"contribution":4000}}]]
```

If one entry could be addressed, it would be this.

```text
> set anna.choices[income] {"Disability":{"benefit":2000,"waiting_months":6}}
@s1 = @base with policies.anna.choices["income"]
     {"Life":{"insured":200000}} → {"Disability":{"benefit":2000,"waiting_months":6}}

> compare @base @s1
premium                 9,449.25 → 9,263.75   -185.50 (-1.96%)
policies.anna.premium   8,009.25 → 7,823.75   -185.50 (-2.32%)
policies.anna.covers    changed, use --full to see it
1 module unchanged
```

An agent sends the same edit as `set @base 'policies.anna.choices[income]={…}' as disability`. If it leaves out an entry when it retypes the whole map, that cover is removed without an error.

## What the sessions show

1. **The one-line program starts empty.** Both configurations are collections, so their default is a model with no companies or policies and a total of zero. `run` should take the starting configuration, as in `graphwright_cli::run::<Portfolio>(groups(2, 3))`, and `open` can replace it. The files that these examples write are runs, not saved models, so `open` has to say so.

2. **`set` must take several parameters at once.** Stress needs both `basis` and `shock`. Set separately, the scenario in between cannot be calculated.

3. **Whole values are not enough for maps.** `choices` is the main input in covers. Entries of the core's own maps can be edited without a rule from the type, because the map has no rule connecting its entries. This is separate from fields of a struct, where one can affect another, and needs nothing from the type.

4. **Decoding alone accepts mistakes.**

   | Given | Before the check was added |
   |---|---|
   | `"10"` for an `f64` | Accepted as `8e-323`, since a string holds the bits of a non-finite number |
   | An extra `"benefit": 3` on a `Life` cover | Accepted, and the field is dropped |

   The first matters because a word that is not JSON, like `Stress`, would be read as a string. `set interest abc` would then also succeed. Both are now errors. A number accepts text only for a non-finite value, and `set_json` encodes the decoded value again and refuses the edit if a given field is gone. A field given by a Serde alias is refused too.

5. **Type errors are already good.** An invalid enum value gives ``unknown variant `Stres`, expected `Base` or `Stress` ``. An agent can recover from that, so a description of allowed values can wait.

6. **A missing parameter needs its own message.** `Execution::get` only says `liability has no retained result (Blocked)`. `Scenario::readiness` knows that `market.shock` is missing.

## Paths and scope

A full path always works, but a person should rarely have to type one.

**Short paths.** The names of collections, such as `companies` and `groups`, and any leading part can be left out.

- An exact full path wins, so `liability` is the total of the portfolio and not that of a company.
- Otherwise exactly one parameter or result must match. If several do, the error lists them. The CLI never guesses.
- Replies always give the full path, so it is clear what changed. JSON replies add the node ID.

**Scope.** `in PATH` enters a module, for interactive use. Names are then looked up only inside it, `/liability` starts from the top, and `in /` leaves. A name that is not found is an error. Looking further out could change another parameter that has the same name. The prompt always shows the scope.

**Brackets.** An entry of a map uses the same form as a name in a path, `choices["income"]`. The quotes can be left out in input when the name is a plain identifier. In a short path, `["Field team"].headcount` is enough if only one parameter matches.

**Agents and scripts use full paths.** A short path can become ambiguous when a company is added, and a scope is hidden state, like a current scenario.

**Names and keys.** A path is made from display names. In the workforce demo one is `companies.Northwind.groups["Field team"].headcount`, since the core puts a name that is not a plain identifier in brackets. It stops working if the team is renamed. Each member of a collection can therefore be given by its name or its key. Names stay the default in output, since a generated key is a UUID. If one member's name is another's key, the path is ambiguous and is refused.

## Entries of a map

`set`, `add` and `remove` change one entry. They still make a whole new value, which the type checks.

```text
> params anna.choices
policies.anna.choices
  ["family"]       {"Life":{"insured":500000.0}}
  ["income"]       {"Life":{"insured":200000.0}}
  ["retirement"]   {"Pension":{"contribution":4000.0}}

> set anna.choices[income] {"Disability":{"benefit":2000,"waiting_months":6}}
> add anna.choices[travel] {"Life":{"insured":50000}}
> remove anna.choices[retirement]
```

- **`set` needs an existing entry and `add` a new one.** Otherwise the misspelled `choices[incom]` would add a fourth cover. In the model that raises the total from 9,449.25 to 10,409.25 without an error.
- **A key is text or a number**, depending on the type of the map. A quoted key is always text.
- **This works for maps in the core's encoding.** Lists, sets and maps inside a struct are set as a whole.

## Parts of an entry

These are not built.

- **Fields**, as in `set anna.choices[family].insured 600000`. The type would decide which can be changed. Fields of an enum variant and of a struct with only `pub` fields can be set directly. A struct with a private field can only be changed as a whole. `--private` does not go around this, since the rule protects the meaning of the value.
- **`describe PATH`**, which lists the variants, fields and types.
- **Values written as in Rust**, such as `Life { insured: 50000 }`, and `set PATH --from FILE` for a large value.

`#[derive(Value)]` has to record the fields for this. Today it records only the schema. Serde attributes such as `rename` can make the JSON differ from the source. The common ones can be supported, and other types are set as a whole.

## Commands

The first version, in `crates/graphwright-cli`, has the commands below. A node ID can be given in place of a path.

| Command | Does |
|---|---|
| `params [PATH]` | List parameters with their values, and whether they are set |
| `results [PATH]` | List published results |
| `show [@SCENARIO] PATH...` | Calculate and print results |
| `set [@SCENARIO] PATH=VALUE... [as NAME]` | Make a new scenario in one edit |
| `add`, `remove` | The same for an entry of a map, `PATH[KEY]` |
| `clear`, `reset` | The same for removing a value or returning to its default |
| `compare @A @B [PATH...]` | Changed parameters and results. Without paths, all published results. |
| `scenarios`, `use @NAME`, `undo` | Move between scenarios |
| `open FILE [as NAME]`, `save [@SCENARIO] FILE` | Read and write saved models. `save` refuses an existing file without `--force`. |

- `@` marks a scenario, so `show @base liability` cannot be confused with two paths. Without one, a command uses the current scenario. Agents always give one.
- Names cannot be reused, so a name always means the same scenario. The first is `@base`, and unnamed edits get `@s1`, `@s2` and so on.
- `set PATH VALUE` is a shortcut for one parameter.
- A piped script stops at the first error and exits with a failure, so later commands never run against the wrong scenario.
- Parameters and results can be given by a short path. Tab completes a short path to the full one, and lists the full paths if there are several. This may make `in` unnecessary.
- At a terminal, the arrow keys edit the line and recall earlier commands. History ends with the program and is not written to a file, since commands contain values of the model.
- Pasted commands run one at a time and stop at the first error, as in a script.
- Only parameters declared `pub` can be changed, unless the command has `--private`. See below.
- Only published results are shown. They have a defined presentation, and other nodes may not.
- Large results are summarized unless `--full` is given.

### Parameters that are not `pub`

`saved_models` has a private parameter `adjustment`. Rust code outside its module cannot change it, and by default neither can the CLI.

```text
> set adjustment 2.5
error: adjustment is private to its module. Use --private to change it anyway.

> set --private adjustment 2.5
@s1 = @base with adjustment (private) … → 2.5
```

- Like `unsafe` in Rust, `--private` allows something without making it right, and it is easy to search for in a script. It covers one command and cannot be switched on for a whole session.
- `clear` and `reset` need it too. Reading does not, and `params` marks private parameters.
- Every reply that lists the change marks it as private, including a later `compare`. An agent's use of it is then visible to whoever reviews the result.
- An application can refuse `--private` altogether, as `forbid(unsafe_code)` does.
- The graph does not record whether a module is `pub`. A `pub` parameter inside a private module therefore counts as public until it does.

Left out for now are changes to the structure and the MCP server.

## What the core needs

- **Read and change a parameter by `NodeId` and JSON**, with the checks in point 4. Done in `Scenario::get_json` and `Transaction::set_json`, `clear_id` and `reset_id`.
- **Fields of a value**, if they turn out to be needed. Entries of a map needed no change to the core.
