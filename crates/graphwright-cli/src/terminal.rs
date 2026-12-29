//! Reading commands and printing replies.

use crate::{Reply, Shell};
use graphwright::{ModelDefinition, Result};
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

fn print(out: &mut impl Write, reply: &Result<Reply>, json: bool) -> io::Result<()> {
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
            writeln!(io::stderr(), "error: {error}")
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
        match self.read(stdin.lock(), &mut io::stdout().lock(), json, interactive) {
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
            print(out, &reply, json)?;
            out.flush()?;
            if reply.is_err() && !interactive {
                return Ok(false);
            }
        }
    }
}
