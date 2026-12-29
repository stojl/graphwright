//! Edit the portfolio example from a terminal.
//!
//! ```console
//! cargo run -p graphwright-cli --example edit_portfolio
//! echo 'show liability' | cargo run -p graphwright-cli --example edit_portfolio -- --json
//! ```
#[allow(dead_code)]
#[path = "../../../examples/portfolio/model.rs"]
mod model;

fn main() -> std::process::ExitCode {
    graphwright_cli::run::<model::Portfolio>(model::groups(2, 3))
}
