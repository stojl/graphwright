//! Edit the covers example, whose main input is a map.
//!
//! ```console
//! cargo run -p graphwright-cli --example edit_covers
//! ```
#[allow(dead_code)]
#[path = "../../../examples/covers/model.rs"]
mod model;

fn main() -> std::process::ExitCode {
    graphwright_cli::run::<model::Policies>(model::policies())
}
