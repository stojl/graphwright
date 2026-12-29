//! A command line for any Graphwright model.
//!
//! The program is compiled with the model, since a saved file does not hold
//! its functions. Give it the configuration to start from.
//!
//! ```no_run
//! use graphwright::module;
//!
//! fn double(rate: &f64) -> f64 { rate * 2.0 }
//!
//! module! {
//!     Model() {
//!         pub param rate: f64 = 0.05;
//!         pub node doubled: f64 = double(rate);
//!         publish { doubled }
//!     }
//! }
//!
//! fn main() -> std::process::ExitCode {
//!     graphwright_cli::run::<Model>(())
//! }
//! ```
//!
//! It reads commands from a terminal or a pipe. A piped script stops at the
//! first error. With `--json` each reply is one line of JSON.

mod command;
mod complete;
mod entry;
mod path;
mod reply;
mod shell;
mod terminal;

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../examples/covers/model.rs"]
mod covers;
/// The model of the sessions in `docs/cli-sessions.md`.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../examples/portfolio/model.rs"]
mod portfolio;

pub use reply::{Change, Param, Part, Reply, Row, Scenario, Shown};
pub use shell::Shell;

use graphwright::{Engine, ModelDefinition};
use serde::{Serialize, de::DeserializeOwned};
use std::process::ExitCode;

/// Run the command line for a model without external resources. Build a
/// [`Shell`] for an engine with resources or a scenario of your own.
pub fn run<M: ModelDefinition>(config: M::Config) -> ExitCode
where
    M::Config: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    let engine = Engine::new();
    match engine.create::<M>(config) {
        Ok(scenario) => Shell::new(engine, scenario).run(),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
