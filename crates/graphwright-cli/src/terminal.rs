//! Reading commands and printing replies.

use crate::{Reply, Shell, command::pasted, complete::complete};
use graphwright::ModelDefinition;
use rustyline::{
    CompletionType, Config, Context, Editor, Helper,
    completion::{Completer, Pair},
    error::ReadlineError,
    history::MemHistory,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    cell::RefCell,
    io::{self, BufRead, IsTerminal, Write},
    process::ExitCode,
    rc::Rc,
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
        let done = if interactive && !json && io::stdout().is_terminal() {
            self.converse()
        } else {
            let (mut out, mut errors) = (io::stdout().lock(), io::stderr());
            self.read(stdin.lock(), &mut out, &mut errors, json, interactive)
        };
        match done {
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

    /// Read from a person, who can edit the line, recall earlier ones and
    /// complete paths. History is not written to a file, since commands contain
    /// values of the model.
    fn converse(self) -> io::Result<bool> {
        let config = Config::builder().completion_type(CompletionType::List);
        let config = config.auto_add_history(true).build();
        let mut editor = Editor::with_history(config, MemHistory::new()).map_err(terminal_error)?;
        let shell = Rc::new(RefCell::new(self));
        editor.set_helper(Some(Assistant(Rc::clone(&shell))));
        loop {
            let prompt = format!("@{}> ", shell.borrow().current());
            let line = match editor.readline(&prompt) {
                Ok(line) => line,
                // Ctrl-C drops the line, and Ctrl-D leaves.
                Err(ReadlineError::Interrupted) => continue,
                Err(ReadlineError::Eof) => return Ok(true),
                Err(error) => return Err(terminal_error(error)),
            };
            for command in pasted(&line) {
                if matches!(command.trim(), "quit" | "exit") {
                    return Ok(true);
                }
                let reply = shell.borrow_mut().execute(&command).transpose();
                let Some(reply) = reply else {
                    continue;
                };
                print(&mut io::stdout(), &mut io::stderr(), &reply, false)?;
                if reply.is_err() {
                    break;
                }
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

fn terminal_error(error: ReadlineError) -> io::Error {
    match error {
        ReadlineError::Io(error) => error,
        other => io::Error::other(other),
    }
}

/// Completes from the scenarios as they are when Tab is pressed.
struct Assistant<M: ModelDefinition>(Rc<RefCell<Shell<M>>>);

impl<M: ModelDefinition> Completer for Assistant<M> {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        position: usize,
        _: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let (start, found) = complete(&*self.0.borrow(), &line[..position]);
        let pairs = found.into_iter().map(|candidate| Pair {
            display: candidate.shown,
            replacement: candidate.inserted,
        });
        Ok((start, pairs.collect()))
    }
}

impl<M: ModelDefinition> rustyline::hint::Hinter for Assistant<M> {
    type Hint = String;
}
impl<M: ModelDefinition> rustyline::highlight::Highlighter for Assistant<M> {}
impl<M: ModelDefinition> rustyline::validate::Validator for Assistant<M> {}
impl<M: ModelDefinition> Helper for Assistant<M> {}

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
