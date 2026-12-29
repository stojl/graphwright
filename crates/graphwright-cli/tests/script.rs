//! The program as a script or an agent runs it.
use serde_json::Value as Json;
use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

/// Run the portfolio example, which Cargo builds with the tests.
fn run(arguments: &[&str], script: &str) -> Output {
    let mut program = std::env::current_exe().unwrap();
    while !program.join("examples").is_dir() {
        assert!(program.pop(), "no examples directory");
    }
    let program = program.join("examples").join("portfolio");
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A program that refuses its arguments has closed the pipe already.
    let _ = child.stdin.take().unwrap().write_all(script.as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn the_written_session_of_an_agent() {
    let output = run(
        &["--json"],
        "# Two proposals\n\
         set @base market.discount=0.04 as low-rate\n\
         set @base market.basis=Stress market.shock=0.015 as stress\n\
         compare @base @low-rate liability\n\
         compare @base @stress liability\n",
    );
    assert!(output.status.success());
    let lines = String::from_utf8(output.stdout).unwrap();
    let replies: Vec<Json> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 4);
    assert!(replies.iter().all(|reply| reply["ok"] == true));
    let after = |reply: &Json| reply["results"][0]["value"].as_f64().unwrap();
    assert!((after(&replies[2]) - 4_944_332.48).abs() < 0.01);
    assert!((after(&replies[3]) - 5_085_893.86).abs() < 0.01);
}

#[test]
fn a_script_stops_at_the_first_error() {
    let script = "set discount 0.4\nshow liability\n";
    let output = run(&[], script);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        error,
        "error: market.discount: rate must be between 0% and 25%\n"
    );

    let output = run(&["--json"], script);
    assert!(!output.status.success());
    let reply: Json = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["ok"], false);

    assert!(!run(&["--jsn"], "").status.success());
}
