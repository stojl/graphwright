use graphwright::{Engine, Value, module};
use graphwright_cli::{Reply, Shell};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Serialize, Deserialize, Value)]
#[graph(schema = "cli-basis@1")]
enum Basis {
    Base,
    Stress,
}

#[derive(Clone, Default, Serialize, Deserialize, Value)]
#[graph(schema = "cli-entered@1")]
struct Entered {
    a: Option<f64>,
    b: Option<f64>,
}

module! {
    Group(rate: f64, config payment: f64) {
        pub param payment: f64 = payment;
        pub node liability: f64 = divide(payment, rate);
        publish { liability }
    }
}

module! {
    Company(rate: f64, config groups: BTreeMap<String, f64>) {
        pub module groups = for (key, payment) in groups {
            key => Group(rate, payment)
        };
        pub node liability: f64 = sum(groups[*].liability);
        publish { liability }
    }
}

module! {
    #[graph(config_schema = "cli-model@1")]
    Model(config companies: BTreeMap<String, BTreeMap<String, f64>>) {
        pub module market {
            pub param discount: f64 = 0.05;
            pub param shock: f64;
            pub param basis: Basis = Basis::Base;
            node stressed: f64 = stressed(discount, shock);
            pub node rate: f64 = match basis {
                Basis::Base => discount,
                Basis::Stress => stressed,
            };
        }
        pub module companies = for (key, groups) in companies {
            key => Company(market.rate, groups)
        };
        pub param entered: Entered = Entered::default();
        pub param limits: BTreeMap<String, f64> = [("x".to_owned(), 1.0), ("y".to_owned(), 2.0)].into();
        pub param years: BTreeMap<u32, f64> = BTreeMap::new();
        pub param text: String = "short".to_owned();
        param scale: f64 = 1.0;
        node total: f64 = sum(companies[*].liability);
        pub node liability: f64 = multiply(total, scale);
        try node checked: f64 = check(liability);
        node echo: String = echo(text);
        publish { liability, checked, echo }
    }
}

fn divide(payment: &f64, rate: &f64) -> f64 {
    payment / rate
}
fn multiply(a: &f64, b: &f64) -> f64 {
    a * b
}
fn stressed(discount: &f64, shock: &f64) -> f64 {
    discount - shock
}
fn sum(values: &[&f64]) -> f64 {
    values.iter().copied().sum()
}
fn check(value: &f64) -> Result<f64, String> {
    (*value < 1e6)
        .then_some(*value)
        .ok_or("the total is too large".into())
}
fn echo(text: &str) -> String {
    text.to_owned()
}

fn shell() -> Shell<Model> {
    let groups = |payments: &[(&str, f64)]| {
        let groups = payments
            .iter()
            .map(|(key, payment)| (key.to_string(), *payment));
        groups.collect::<BTreeMap<_, _>>()
    };
    let companies = [
        ("north", groups(&[("office", 100.0), ("Field team", 50.0)])),
        ("south", groups(&[("office", 200.0)])),
    ];
    let companies = companies.map(|(key, groups)| (key.to_owned(), groups));
    let engine = Engine::new();
    let base = engine.create(companies.into()).unwrap();
    Shell::new(engine, base)
}

fn ok(shell: &mut Shell<Model>, line: &str) -> Reply {
    match shell.execute(line) {
        Ok(reply) => reply.expect("a reply"),
        Err(error) => panic!("{line}: {error}"),
    }
}

fn text(shell: &mut Shell<Model>, line: &str) -> String {
    ok(shell, line).to_string()
}

fn json(shell: &mut Shell<Model>, line: &str) -> Json {
    serde_json::to_value(ok(shell, line)).unwrap()
}

fn refused(shell: &mut Shell<Model>, line: &str) -> String {
    let before = shell.current().to_owned();
    let error = shell.execute(line).expect_err(line).to_string();
    assert_eq!(shell.current(), before);
    error
}

#[test]
fn a_person_edits_and_compares() {
    let mut shell = shell();
    assert_eq!(text(&mut shell, "show liability"), "liability   7,000");
    assert_eq!(
        text(&mut shell, "set discount 0.04"),
        "@s1 = @base with\n  market.discount   0.05 → 0.04"
    );
    assert_eq!(text(&mut shell, "show liability"), "liability   8,750");
    assert_eq!(text(&mut shell, "undo"), "now at @base");
    assert_eq!(text(&mut shell, "show liability"), "liability   7,000");
    let compared = text(&mut shell, "compare @base @s1 liability");
    assert_eq!(
        compared,
        "Parameters\n  market.discount   0.05 → 0.04\n\n\
         Results\n  liability   7,000 → 8,750   +1,750 (+25.00%)"
    );
    assert!(refused(&mut shell, "undo").contains("where it started"));
}

#[test]
fn an_agent_names_its_scenarios() {
    let mut shell = shell();
    let reply = json(
        &mut shell,
        "set @base market.basis=Stress market.shock=0.01 as stress",
    );
    assert_eq!(reply["scenario"], "stress");
    assert_eq!(reply["from"], "base");
    let changed = reply["changed"].as_array().unwrap();
    assert_eq!(changed[0]["path"], "market.basis");
    assert_eq!(
        (&changed[0]["before"], &changed[0]["after"]),
        (&json!("Base"), &json!("Stress"))
    );
    assert_eq!(
        (&changed[1]["before"], &changed[1]["after"]),
        (&Json::Null, &json!(0.01))
    );

    let reply = json(&mut shell, "compare @base @stress");
    let results = reply["results"].as_array().unwrap();
    assert_eq!(results.len(), 7);
    assert_eq!(reply["unchanged"], 1);
    let id = results
        .iter()
        .find(|row| row["path"] == "liability")
        .unwrap()["id"]
        .clone();
    let shown = json(
        &mut shell,
        &format!("show @stress {}", id.as_str().unwrap()),
    );
    assert_eq!(shown["results"][0]["path"], "liability");
}

#[test]
fn names_are_never_reused() {
    let mut shell = shell();
    text(&mut shell, "set discount=0.04 as s1");
    assert!(text(&mut shell, "set discount=0.03").starts_with("@s2 = @s1"));
    assert!(refused(&mut shell, "set discount=0.02 as s1").contains("already is a scenario @s1"));
    assert!(refused(&mut shell, "set discount=0.02 as a/b").contains("letters, digits"));
    assert!(refused(&mut shell, "show @missing liability").contains("no scenario @missing"));
    // A failed edit does not use up a name.
    refused(&mut shell, "set discount=true as low");
    text(&mut shell, "set discount=0.02 as low");
    let listed = text(&mut shell, "scenarios");
    assert_eq!(
        listed,
        "@base\n@s1     from @base\n@s2     from @s1\n@low    from @s2     current"
    );
}

#[test]
fn short_paths_are_never_guessed() {
    let mut shell = shell();
    assert!(
        text(&mut shell, "set north.office.payment 1").contains("companies.north.groups.office")
    );
    text(&mut shell, "set south.office.payment 1");
    text(&mut shell, r#"set ["Field team"].payment=1"#);
    text(&mut shell, "set companies.north.office.payment 2");

    let error = refused(&mut shell, "set payment 1");
    assert!(
        error.starts_with("payment matches 3 parameters\n"),
        "{error}"
    );
    assert!(
        error.contains(r#"companies.north.groups["Field team"].payment"#),
        "{error}"
    );
    assert!(refused(&mut shell, "set office.payment 1").contains("matches 2 parameters"));
    // The full path of the total wins over the companies' own.
    assert!(text(&mut shell, "show liability").starts_with("liability "));
    // A company is not confused with the groups inside it.
    assert!(text(&mut shell, "show north.liability").starts_with("companies.north.liability"));

    assert!(refused(&mut shell, "set discont 1").contains("no parameter discont"));
    assert!(refused(&mut shell, "set liability 1").contains("calculated and cannot be changed"));
    assert!(refused(&mut shell, "show discount").contains("is a parameter, not a result"));
    assert!(refused(&mut shell, "show total").contains("total is not published"));
    for path in ["a..b", "a[", "[\"a\"b", ".a"] {
        assert!(shell.execute(&format!("show {path}")).is_err(), "{path}");
    }
}

#[test]
fn a_missing_parameter_is_named() {
    let mut shell = shell();
    text(&mut shell, "set basis Stress");
    let error = refused(&mut shell, "show liability");
    assert_eq!(error, "no liability: market.shock is not set");
    let reply = json(&mut shell, "compare @base @s1 liability");
    assert_eq!(reply["results"][0]["error"], "market.shock is not set");
    assert_eq!(reply["results"][0]["before"]["value"], json!(7000.0));
}

#[test]
fn a_failed_calculation_gives_its_reason() {
    let mut shell = shell();
    text(&mut shell, "set discount 0.0001");
    let error = refused(&mut shell, "show checked");
    assert_eq!(error, "no checked: checked failed: the total is too large");
}

#[test]
fn private_parameters_need_permission() {
    let mut shell = shell();
    let error = refused(&mut shell, "set scale 2");
    assert_eq!(
        error,
        "scale is private to its module. Use --private to change it anyway"
    );
    for line in ["clear scale", "reset scale", "set discount=0.01 scale=2"] {
        assert!(refused(&mut shell, line).contains("private"), "{line}");
    }
    assert!(text(&mut shell, "set --private scale 2").contains("scale (private)   1.0 → 2"));
    // A later comparison still says so.
    text(&mut shell, "set discount 0.04");
    assert!(text(&mut shell, "compare @base @s2 liability").contains("scale (private)"));
    assert!(text(&mut shell, "params scale").ends_with("private"));

    let mut shell = self::shell().forbid_private();
    assert!(refused(&mut shell, "set scale 2").ends_with("private to its module"));
    assert!(refused(&mut shell, "set --private scale 2").contains("does not allow"));
}

#[test]
fn a_reply_lists_what_was_lost() {
    let mut shell = shell();
    text(&mut shell, r#"set entered {"b": 90}"#);
    let reply = text(&mut shell, r#"set entered {"a": 7}"#);
    assert_eq!(
        reply,
        "@s2 = @s1 with\n  entered\n    .a      null → 7.0\n    .b      90.0 → null"
    );

    let reply = text(&mut shell, r#"set limits [["x", 1], ["z", 3]]"#);
    assert!(reply.contains("[\"y\"]   2.0 → (none)"), "{reply}");
    assert!(reply.contains("[\"z\"]   (none) → 3.0"), "{reply}");
    assert!(!reply.contains("[\"x\"]"), "{reply}");
}

#[test]
fn clear_and_reset() {
    let mut shell = shell();
    text(&mut shell, "set discount=0.01 shock=0.001");
    assert!(text(&mut shell, "reset discount").contains("0.01 → 0.05"));
    assert!(text(&mut shell, "clear shock").contains("0.001 → (not set)"));
    assert!(text(&mut shell, "params shock").ends_with("(not set)"));
    assert!(refused(&mut shell, "reset shock").contains("no default for market.shock"));
    assert!(refused(&mut shell, "set discount=1 market.discount=2").contains("given twice"));
    let same = text(&mut shell, "set discount 0.05");
    assert!(same.ends_with("with no value changed"), "{same}");
}

#[test]
fn listings_can_be_limited_to_a_module() {
    let mut shell = shell();
    let paths = |reply: Json, list: &str| -> Vec<String> {
        let rows = reply[list].as_array().unwrap().iter();
        rows.map(|row| row["path"].as_str().unwrap().into())
            .collect()
    };
    let market = paths(json(&mut shell, "params market"), "params");
    assert_eq!(market, ["market.basis", "market.discount", "market.shock"]);
    assert_eq!(paths(json(&mut shell, "params north"), "params").len(), 2);
    assert_eq!(
        paths(json(&mut shell, "results south"), "available").len(),
        2
    );
    assert!(refused(&mut shell, "params nowhere").contains("nothing to list"));
}

#[test]
fn large_values_are_left_out_unless_asked_for() {
    let mut shell = shell();
    let long = "x".repeat(5_000);
    text(&mut shell, &format!("set text {long}"));
    let shown = json(&mut shell, "show echo");
    assert_eq!(shown["results"][0]["omitted"], 5_002);
    assert!(shown["results"][0].get("value").is_none());
    assert!(text(&mut shell, "show echo").contains("use --full"));
    assert!(text(&mut shell, "show --full echo").contains(&long));
}

#[test]
fn models_are_saved_and_opened() {
    let directory = std::env::temp_dir().join(format!("graphwright-cli-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let file = |name: &str| serde_json::to_string(directory.join(name).to_str().unwrap()).unwrap();
    let (model, run) = (file("a model.json"), file("run.json"));

    let mut shell = shell();
    text(&mut shell, "set discount=0.04 as low");
    text(&mut shell, &format!("save @low {model}"));
    assert!(refused(&mut shell, &format!("save {model}")).contains("Use --force"));
    text(&mut shell, &format!("save --force @low {model}"));

    let mut other = self::shell();
    text(&mut other, &format!("open {model} as proposal"));
    assert_eq!(other.current(), "proposal");
    assert_eq!(text(&mut other, "show liability"), "liability   8,750");
    assert!(text(&mut other, "compare @base @proposal").contains("0.05 → 0.04"));
    assert!(refused(&mut other, "undo").contains("where it started"));

    std::fs::write(directory.join("run.json"), r#"{ "records": {} }"#).unwrap();
    assert!(refused(&mut other, &format!("open {run}")).contains("a run with results"));
    assert!(refused(&mut other, "open /missing/file.json").contains("cannot open"));
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn entries_of_a_map_change_one_at_a_time() {
    let mut shell = shell();
    let reply = text(&mut shell, "set limits[x] 5");
    assert_eq!(reply, "@s1 = @base with\n  limits\n    [\"x\"]   1.0 → 5.0");
    text(&mut shell, r#"add limits[z]=3 limits["a b"]=4"#);
    assert!(text(&mut shell, "remove limits[y]").contains(r#"["y"]   2.0 → (none)"#));
    let listed = text(&mut shell, "params limits");
    assert_eq!(
        listed,
        "limits\n  [\"a b\"]   4.0\n  [\"x\"]     5.0\n  [\"z\"]     3.0"
    );

    assert!(refused(&mut shell, "set limits[w] 1").contains("Use add for a new one"));
    assert!(refused(&mut shell, "add limits[x] 1").contains("Use set to change it"));
    assert!(refused(&mut shell, "remove limits[w]").contains("no entry \"w\""));
    assert!(refused(&mut shell, "set limits[x] true").starts_with("limits: "));
    assert!(refused(&mut shell, "add limits 1").contains("as in limits[KEY]"));
    assert!(refused(&mut shell, "clear limits[x]").contains("Use remove"));
    assert!(refused(&mut shell, "set text[x] 1").contains("text is not a map"));
    assert!(refused(&mut shell, "set limits[x].low 1").contains("cannot be changed on its own"));
    assert!(refused(&mut shell, "set entered.a 1").contains(".a in entered cannot be changed"));
    assert!(refused(&mut shell, "set limits[x]=1 limits[x]=2").contains("given twice"));
    assert!(refused(&mut shell, "set limits=[] limits[x]=2").contains("given twice"));
    assert!(refused(&mut shell, "set limits[x]=2 limits=[]").contains("given twice"));
}

#[test]
fn keys_can_be_numbers() {
    let mut shell = shell();
    // The error is about the value, also while the map is empty.
    assert!(refused(&mut shell, "add years[2026] true").contains("boolean"));
    text(&mut shell, "add years[2026]=1 years[2027]=2");
    text(&mut shell, "set years[2026] 3");
    let params = json(&mut shell, "params years");
    assert_eq!(
        params["params"][0]["value"],
        json!([[2026, 3.0], [2027, 2.0]])
    );
    let id = params["params"][0]["id"].as_str().unwrap().to_owned();
    assert!(text(&mut shell, &format!("remove {id}[2027]")).contains("[2027]   2.0 → (none)"));
    // The same key is text in a map with text keys.
    assert!(text(&mut shell, "add limits[2026] 1").contains(r#"["2026"]"#));
    assert!(refused(&mut shell, "add years[soon] 1").starts_with("years: "));
}
