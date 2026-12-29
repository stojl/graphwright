//! The session with Anna's covers in `docs/cli-sessions.md`.
#[allow(dead_code)]
#[path = "../../../examples/covers/model.rs"]
mod model;

use graphwright::Engine;
use graphwright_cli::Shell;

#[test]
fn one_cover_changes_without_the_others() {
    let engine = Engine::new();
    let base = engine.create::<model::Policies>(model::policies()).unwrap();
    let mut shell = Shell::new(engine, base);
    let disability = r#"{"Disability": {"benefit": 2000, "waiting_months": 6}}"#;
    let line = format!("set anna.choices[income] {disability}");
    let reply = shell.execute(&line).unwrap().unwrap().to_string();
    assert!(
        reply.contains(r#"["income"]"#) && !reply.contains("family"),
        "{reply}"
    );

    let compared = shell.execute("compare @base @s1 premium anna.premium");
    let compared = compared.unwrap().unwrap().to_string();
    assert!(
        compared.contains("9,449.25 → 9,263.75   -185.5 (-1.96%)"),
        "{compared}"
    );

    let misspelled = shell.execute(&line.replace("income", "incom"));
    let error = misspelled.unwrap_err().to_string();
    assert!(
        error.contains(r#"It has "family", "income", "retirement""#),
        "{error}"
    );
}
