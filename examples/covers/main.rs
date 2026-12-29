//! Publish a collection whose entries are different products.
//!
//! ```console
//! cargo run --example covers -- target/covers
//! cargo run --release -p graphwright-studio -- target/covers/before.json target/covers/after.json
//! ```
mod model;

use graphwright::{Engine, engine::Retention, persistence::write_json};
use model::{Choice, Policies, policies};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let engine = Engine::new();
    let before = engine.create::<Policies>(policies())?;

    // Anna's income cover becomes another product, and Bo starts to save.
    let after = engine.edit(&before, |tx| {
        let (anna, bo) = (
            tx.model().policies.get("anna")?.choices,
            tx.model().policies.get("bo")?.choices,
        );
        let mut chosen = tx.get(anna)?.clone();
        let income = Choice::Disability {
            benefit: 2_000.0,
            waiting_months: 6,
        };
        chosen.insert("income".into(), income);
        tx.set(anna, chosen)?;
        let mut chosen = tx.get(bo)?.clone();
        let savings = Choice::Pension {
            contribution: 3_000.0,
        };
        chosen.insert("retirement".into(), savings);
        tx.set(bo, chosen)?;
        tx.set(tx.model().mortality, 0.0022)
    })?;

    let directory = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    for (name, scenario) in [("before", &before), ("after", &after)] {
        // Ask for the results of every module, not only the outermost.
        let published = scenario.all_published();
        let run = engine.evaluate_with(scenario, published, Default::default(), Retention::All)?;
        println!("{name}: {:.2}", run.get(scenario.model().premium)?);
        if let Some(directory) = &directory {
            std::fs::create_dir_all(directory)?;
            let file = std::fs::File::create(directory.join(format!("{name}.json")))?;
            write_json(run.archive(), file)?;
        }
    }
    Ok(())
}
