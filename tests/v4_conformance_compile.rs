//! Check the intended compiler diagnostics as well as a positive control.

use std::{fs, path::PathBuf, process::Command};

#[test]
fn typed_writes_and_conditional_match_errors_are_rejected_for_the_right_reason()
-> std::io::Result<()> {
    // Keep the project between runs so that Cargo reuses its compiled dependencies.
    // The lock serializes concurrent test runs that share this target directory.
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("v4-conformance-compile");
    fs::create_dir_all(scratch.join("src"))?;
    let lock = fs::File::create(scratch.join("test.lock"))?;
    lock.lock()?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let manifest = format!(
        "[package]\nname = \"graphwright-audit-ui\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[dependencies]\ngraphwright = {{ path = {:?} }}\n[workspace]\n",
        root.to_str().expect("workspace path is UTF-8"),
    );
    fs::copy(root.join("Cargo.lock"), scratch.join("Cargo.lock"))?;
    fs::write(scratch.join("Cargo.toml"), manifest)?;
    let model = r#"
use graphwright::{Engine, Value, module};
struct DiscountRate(f64);
impl Value for DiscountRate {}
struct Probability(f64);
impl Value for Probability {}
fn factor(rate: &DiscountRate) -> f64 { 1.0 / (1.0 + rate.0) }
module! {
    Rates() {
        pub param selected: bool = true;
        pub param rate: DiscountRate = DiscountRate(0.03);
        pub node a: f64 = factor(rate);
        pub param b: f64 = 10.0;
        pub node out: f64 = match selected {
            true => a,
            /* other arm */
        };
    }
}
fn main() -> graphwright::Result<()> {
    let engine = Engine::new();
    let base = engine.create::<Rates>(())?;
    let _ = engine.edit(&base, |tx| tx.set(/* write target */, /* new value */))?;
    let _ = engine.evaluate(&base, base.model().out)?.get(base.model().out)?;
    Ok(())
}
"#;
    let check = |arm: &str, target: &str, value: &str| {
        let source = model
            .replace("/* other arm */", arm)
            .replace("/* write target */", target)
            .replace("/* new value */", value);
        fs::write(scratch.join("src/main.rs"), source)?;
        Command::new(env!("CARGO"))
            // `build` shares its dependency artifacts with the `run` commands below.
            .args(["build", "--offline", "--color", "never"])
            .arg("--target-dir")
            .arg(scratch.join("build"))
            .current_dir(&scratch)
            .output()
    };
    let passing = check("false => b,", "tx.model().rate", "DiscountRate(0.02)")?;
    assert!(
        passing.status.success(),
        "{}",
        String::from_utf8_lossy(&passing.stderr)
    );
    for (arm, target, value, code, message) in [
        (
            "",
            "tx.model().rate",
            "DiscountRate(0.02)",
            "E0004",
            "non-exhaustive patterns",
        ),
        (
            "false => b,",
            "tx.model().rate",
            "Probability(0.02)",
            "E0308",
            "found `Probability`",
        ),
        (
            "false => b,",
            "tx.model().a",
            "0.02_f64",
            "E0308",
            "expected `Param<f64>`",
        ),
    ] {
        let result = check(arm, target, value)?;
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(
            stderr.contains(code) && stderr.contains(message),
            "{stderr}"
        );
    }
    let portable = r#"
use graphwright::{Engine, module, engine::RestorePolicy, graph::BuildCompatibility};
fn helper(value: i64) -> i64 { value * MULTIPLIER }
fn operation(value: &i64) -> i64 { helper(*value) }
module! {
    Downstream() {
        param source: i64 = 7;
        pub node output: i64 = operation(source);
    }
}
fn main() -> graphwright::Result<()> {
    let engine = Engine::new();
    let path = "scenario.json";
    if std::env::args().nth(1).as_deref() == Some("save") {
        let scenario = engine.create::<Downstream>(())?;
        let run = engine.run_all(&scenario)?;
        assert_eq!(*run.get(scenario.model().output)?, 14);
        graphwright::persistence::write_json_atomic(&engine.save(&scenario)?, path)?;
        let restored = engine.restore_with_policy::<Downstream>(
            &engine.save(&scenario)?, RestorePolicy::HistoricalImplementation)?;
        assert_eq!(restored.restored_implementation(), Some(BuildCompatibility::Same));
    } else {
        let artifact = graphwright::persistence::read_json(path)?;
        let scenario = engine.restore::<Downstream>(&artifact)?;
        assert_eq!(artifact.implementation, scenario.graph().description().build);
        assert_eq!(scenario.restored_implementation(), Some(BuildCompatibility::Changed));
        assert!(engine.restore_with_policy::<Downstream>(&artifact, RestorePolicy::HistoricalImplementation).is_err());
        let run = engine.run_all(&scenario)?;
        assert_eq!(*run.get(scenario.model().output)?, 21);
    }
    Ok(())
}
"#;
    for (multiplier, command, identity) in [
        ("2", "save", "dependency-tree-with-double"),
        ("3", "restore", "dependency-tree-with-triple"),
    ] {
        fs::write(
            scratch.join("src/main.rs"),
            portable.replace("MULTIPLIER", multiplier),
        )?;
        let built = Command::new(env!("CARGO"))
            .args(["run", "--offline", "--color", "never"])
            .arg("--target-dir")
            .arg(scratch.join("build"))
            .args(["--", command])
            .env("GRAPHWRIGHT_BUILD_IDENTITY", identity)
            .current_dir(&scratch)
            .output()?;
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
    }
    Ok(())
}
