use graphwright::{
    Engine, GraphBuilder, ModelDefinition, ModuleCollection, Node, Param, Result,
    graph::{NodeOptions, ParamOptions},
};

#[derive(Clone)]
struct Period {
    key: String,
    previous: Option<String>,
    contribution: f64,
}

struct Rollforward {
    years: ModuleCollection<ReserveYear>,
}

struct ReserveYear {
    closing: Node<f64>,
    contribution: Param<f64>,
}

fn accrue(opening: &f64, interest: &f64, contribution: &f64) -> f64 {
    opening * (1.0 + interest) + contribution
}

impl ModelDefinition for Rollforward {
    type Config = Vec<Period>;

    fn build(builder: &mut GraphBuilder, periods: Vec<Period>) -> Result<Self> {
        let root = builder.root("reserve", "Reserve", "reserve-rollforward@1")?;
        let collection = builder.collection(&root, "years", "years")?;
        let opening = builder.constant(
            &root,
            "opening",
            "opening",
            100_000.0,
            NodeOptions::new("opening@1"),
        )?;
        let rate = builder.param(
            &root,
            "interest",
            "interest",
            Some(0.03),
            ParamOptions::default(),
        )?;
        let mut declared = Vec::new();
        for period in &periods {
            let member = builder.module(&collection, &period.key, &period.key, "reserve-year@1")?;
            let end =
                builder.reserve(&member, "closing", "closing", NodeOptions::new("accrue@1"))?;
            let contribution = builder.param(
                &member,
                "contribution",
                "contribution",
                Some(period.contribution),
                ParamOptions::default(),
            )?;
            declared.push((
                &period.key,
                ReserveYear {
                    closing: end,
                    contribution,
                },
            ));
        }
        let years = builder.collection_interfaces(&collection, declared)?;
        for period in periods {
            let prior = match period.previous {
                None => opening,
                Some(key) => {
                    years
                        .get(&key)
                        .map_err(|_| {
                            graphwright::Error::Build(format!(
                                "unknown prior year {key} for {}",
                                period.key
                            ))
                        })?
                        .closing
                }
            };
            let current = years.get(&period.key)?;
            builder.define(current.closing, (prior, rate, current.contribution), accrue)?;
        }
        Ok(Self { years })
    }
}

fn main() -> Result<()> {
    let engine = Engine::new();
    let scenario = engine.create::<Rollforward>(vec![
        Period {
            key: "2028".into(),
            previous: Some("2027".into()),
            contribution: 12_000.0,
        },
        Period {
            key: "2026".into(),
            previous: None,
            contribution: 10_000.0,
        },
        Period {
            key: "2027".into(),
            previous: Some("2026".into()),
            contribution: 11_000.0,
        },
    ])?;
    let target = scenario.model().years.get("2028")?.closing;
    let run = engine.evaluate(&scenario, target)?;
    let expected = accrue(
        &accrue(&accrue(&100_000.0, &0.03, &10_000.0), &0.03, &11_000.0),
        &0.03,
        &12_000.0,
    );
    assert_eq!(run.get(target)?, &expected);
    println!("Closing reserve for 2028 {:.2}", run.get(target)?);
    Ok(())
}
