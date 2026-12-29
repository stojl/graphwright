//! Reading commands and printing replies.

use crate::{Reply, Shell};
use graphwright::ModelDefinition;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    io::{self, BufRead, IsTerminal, Write},
    process::ExitCode,
};

const PROGRAM_USAGE: &str = "Reads commands from a terminal or a pipe. Enter help for a list.

Options
  --json   Print each reply as one line of JSON
  --help   Show this text";

fn print(
    out: &mut impl Write,
    errors: &mut impl Write,
    reply: &graphwright::Result<Reply>,
    json: bool,
) -> io::Result<()> {
    match (reply, json) {
        (Ok(reply), true) => {
            let mut line = serde_json::to_value(reply)?;
            line["ok"] = true.into();
            writeln!(out, "{line}")
        }
        (Err(error), true) => {
            writeln!(
                out,
                "{}",
                json!({ "ok": false, "error": error.to_string() })
            )
        }
        (Ok(reply), false) => writeln!(out, "{reply}"),
        (Err(error), false) => {
            out.flush()?;
            writeln!(errors, "error: {error}")
        }
    }
}

impl<M: ModelDefinition> Shell<M>
where
    M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    /// Read commands from standard input until it ends. At a terminal, an
    /// error is printed and the next command is read. A piped script stops, so
    /// that later commands never run against the wrong scenario.
    pub fn run(self) -> ExitCode {
        let mut json = false;
        for argument in std::env::args().skip(1) {
            match argument.as_str() {
                "--json" => json = true,
                "--help" | "-h" => {
                    println!("{PROGRAM_USAGE}");
                    return ExitCode::SUCCESS;
                }
                other => {
                    eprintln!("error: unknown argument {other:?}\n\n{PROGRAM_USAGE}");
                    return ExitCode::FAILURE;
                }
            }
        }
        let stdin = io::stdin();
        let interactive = stdin.is_terminal();
        let (mut out, mut errors) = (io::stdout().lock(), io::stderr());
        match self.read(stdin.lock(), &mut out, &mut errors, json, interactive) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(error) => {
                // The reader of a closed pipe has seen what it wanted.
                if error.kind() != io::ErrorKind::BrokenPipe {
                    let _ = writeln!(io::stderr(), "error: {error}");
                }
                ExitCode::FAILURE
            }
        }
    }

    /// Whether every command succeeded, or a person was there to see the error.
    fn read(
        mut self,
        mut input: impl BufRead,
        out: &mut impl Write,
        errors: &mut impl Write,
        json: bool,
        interactive: bool,
    ) -> io::Result<bool> {
        let mut line = String::new();
        loop {
            if interactive && !json {
                write!(out, "@{}> ", self.current())?;
                out.flush()?;
            }
            line.clear();
            if input.read_line(&mut line)? == 0 {
                return Ok(true);
            }
            if matches!(line.trim(), "quit" | "exit") {
                return Ok(true);
            }
            let Some(reply) = self.execute(&line).transpose() else {
                continue;
            };
            print(out, errors, &reply, json)?;
            out.flush()?;
            if reply.is_err() && !interactive {
                return Ok(false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portfolio as model;
    use graphwright::Engine;
    use serde_json::Value as Json;

    /// Whether the script succeeded, its output and its errors.
    fn run(script: &str, json: bool, interactive: bool) -> (bool, String, String) {
        let engine = Engine::new();
        let base = engine.create::<model::Portfolio>(model::groups(2, 3));
        let shell = Shell::new(engine, base.unwrap());
        let (mut out, mut errors) = (Vec::new(), Vec::new());
        let done = shell.read(script.as_bytes(), &mut out, &mut errors, json, interactive);
        let [out, errors] = [out, errors].map(|text| String::from_utf8(text).unwrap());
        (done.unwrap(), out, errors)
    }

    #[test]
    fn the_written_session_of_an_agent() {
        let script = "# Two proposals\n\
             set @base market.discount=0.04 as low-rate\n\
             set @base market.basis=Stress market.shock=0.015 as stress\n\
             compare @base @low-rate liability\n\
             compare @base @stress liability\n";
        let (done, out, _) = run(script, true, false);
        assert!(done);
        let replies = out.lines().map(serde_json::from_str);
        let replies: Vec<Json> = replies.collect::<Result<_, _>>().unwrap();
        assert_eq!(replies.len(), 4);
        assert!(replies.iter().all(|reply| reply["ok"] == true));
        let after = |reply: &Json| reply["results"][0]["value"].as_f64().unwrap();
        assert!((after(&replies[2]) - 4_944_332.48).abs() < 0.01);
        assert!((after(&replies[3]) - 5_085_893.86).abs() < 0.01);
    }

    #[test]
    fn a_script_stops_at_the_first_error_and_a_person_goes_on() {
        let script = "set discount 0.4\nshow liability\n";
        let error = "error: market.discount: rate must be between 0% and 25%\n";
        let (done, out, errors) = run(script, false, false);
        assert_eq!((done, out.as_str(), errors.as_str()), (false, "", error));

        let (done, out, errors) = run(script, true, false);
        assert_eq!((done, errors.as_str()), (false, ""));
        let reply: Json = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["ok"], false);

        let (done, out, errors) = run(script, false, true);
        assert!(done && out.contains("liability   4,678,121.77"));
        assert_eq!(errors, error);
    }
}
