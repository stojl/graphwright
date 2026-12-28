//! Publish a collection whose entries are different products.
//!
//! ```console
//! cargo run --example covers -- target/covers
//! cargo run --release -p graphwright-studio -- target/covers/before.json target/covers/after.json
//! ```
use graphwright::{Engine, Publish, Value, engine::Retention, module, persistence::write_json};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// What the customer chose.
#[derive(Clone, Serialize, Deserialize, Value)]
#[graph(schema = "cover-choice@1")]
enum Choice {
    Life { insured: f64 },
    Disability { benefit: f64, waiting_months: u32 },
    Pension { contribution: f64 },
}

type Choices = BTreeMap<String, Choice>;

/// What it costs and gives. Only the premium is common to all products.
#[derive(Serialize, Deserialize, Value, Publish)]
#[graph(schema = "cover@1")]
enum Cover {
    #[publish(label = "Life insurance")]
    Life {
        #[publish(label = "Yearly premium")]
        premium: f64,
        #[publish(label = "Amount insured")]
        insured: f64,
        #[publish(label = "Expected claims by year")]
        claims: Vec<f64>,
    },
    #[publish(label = "Disability insurance")]
    Disability {
        #[publish(label = "Yearly premium")]
        premium: f64,
        #[publish(label = "Monthly benefit")]
        benefit: f64,
        #[publish(label = "Waiting period (months)")]
        waiting_months: u32,
    },
    #[publish(label = "Pension savings")]
    Pension {
        #[publish(label = "Yearly premium")]
        premium: f64,
        #[publish(label = "Savings by year")]
        savings: Vec<f64>,
    },
}

impl Cover {
    fn premium(&self) -> f64 {
        match self {
            Self::Life { premium, .. }
            | Self::Disability { premium, .. }
            | Self::Pension { premium, .. } => *premium,
        }
    }
}

fn price(choices: &Choices, mortality: &f64, interest: &f64) -> BTreeMap<String, Cover> {
    let cover = |choice: &Choice| match *choice {
        Choice::Life { insured } => {
            // Mortality rises by about a tenth for each year of age.
            let claims = (0..20).map(|year| insured * mortality * 1.1_f64.powi(year));
            let claims: Vec<_> = claims.collect();
            Cover::Life {
                premium: claims.iter().sum::<f64>() / claims.len() as f64,
                insured,
                claims,
            }
        }
        Choice::Disability {
            benefit,
            waiting_months,
        } => Cover::Disability {
            premium: benefit * 12.0 * 0.06 / (1.0 + f64::from(waiting_months) / 12.0),
            benefit,
            waiting_months,
        },
        Choice::Pension { contribution } => Cover::Pension {
            premium: contribution,
            savings: (0..30)
                .scan(0.0, |saved, _| {
                    *saved = (*saved + contribution) * (1.0 + interest);
                    Some(*saved)
                })
                .collect(),
        },
    };
    let covers = choices
        .iter()
        .map(|(key, choice)| (key.clone(), cover(choice)));
    covers.collect()
}

fn total_premium(covers: &BTreeMap<String, Cover>) -> f64 {
    covers.values().map(Cover::premium).sum()
}

fn sum(values: &[&f64]) -> f64 {
    values.iter().copied().sum()
}

module! {
    Policy(mortality: f64, interest: f64, config initial: Choices) {
        pub param choices: Choices = initial;
        pub node covers: BTreeMap<String, Cover> = price(choices, mortality, interest);
        pub node premium: f64 = total_premium(covers);
        publish { premium, covers }
    }
}

module! {
    #[graph(config_schema = "cover-policies@1")]
    Policies(config policies: BTreeMap<String, Choices>) {
        pub param mortality: f64 = 0.002;
        pub param interest: f64 = 0.03;
        pub module policies = for (key, choices) in policies {
            key => Policy(mortality, interest, choices)
        };
        pub node premium: f64 = sum(policies[*].premium);
        publish { premium }
    }
}

fn choices(list: impl IntoIterator<Item = (&'static str, Choice)>) -> Choices {
    list.into_iter().map(|(key, c)| (key.into(), c)).collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let anna = choices([
        ("family", Choice::Life { insured: 500_000.0 }),
        ("income", Choice::Life { insured: 200_000.0 }),
        (
            "retirement",
            Choice::Pension {
                contribution: 4_000.0,
            },
        ),
    ]);
    let bo = choices([(
        "income",
        Choice::Disability {
            benefit: 2_500.0,
            waiting_months: 3,
        },
    )]);
    let engine = Engine::new();
    let policies = BTreeMap::from([("anna".to_owned(), anna), ("bo".to_owned(), bo)]);
    let before = engine.create::<Policies>(policies)?;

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
