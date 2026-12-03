use graphwright::{GraphBuilder, ModelDefinition, Result, Value, module, value::ValueComparison};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fmt;
use std::ops::Deref;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InvalidAssumption(&'static str);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64")]
pub struct AnnualPayment(f64);

impl AnnualPayment {
    pub fn from_usd(value: f64) -> std::result::Result<Self, InvalidAssumption> {
        Self::try_from(value)
    }
}

impl TryFrom<f64> for AnnualPayment {
    type Error = InvalidAssumption;

    fn try_from(value: f64) -> std::result::Result<Self, Self::Error> {
        (0.0..=1.0e12)
            .contains(&value)
            .then_some(Self(value))
            .ok_or(InvalidAssumption(
                "annual payment must be between 0 and 1 trillion USD",
            ))
    }
}
impl Value for AnnualPayment {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32")]
pub struct ProjectionYears(u32);

impl TryFrom<u32> for ProjectionYears {
    type Error = InvalidAssumption;

    fn try_from(value: u32) -> std::result::Result<Self, Self::Error> {
        (1..=100)
            .contains(&value)
            .then_some(Self(value))
            .ok_or(InvalidAssumption("projection must cover 1 to 100 years"))
    }
}
impl Value for ProjectionYears {}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64")]
pub struct Rate(f64);

impl Rate {
    pub fn from_fraction(value: f64) -> std::result::Result<Self, InvalidAssumption> {
        Self::try_from(value)
    }
}

impl TryFrom<f64> for Rate {
    type Error = InvalidAssumption;

    fn try_from(value: f64) -> std::result::Result<Self, Self::Error> {
        (0.0..=0.25)
            .contains(&value)
            .then_some(Self(value))
            .ok_or(InvalidAssumption("rate must be between 0% and 25%"))
    }
}
impl Value for Rate {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupSpec {
    pub id: String,
    pub annual_payment: AnnualPayment,
    pub years: ProjectionYears,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompanySpec {
    pub id: String,
    pub groups: Vec<GroupSpec>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Basis {
    Base,
    Stress,
}
impl Value for Basis {}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct UsdLiability(f64);
impl Value for UsdLiability {}
impl UsdLiability {
    pub fn as_usd(self) -> f64 {
        self.0
    }
}

impl fmt::Display for UsdLiability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.as_usd(), formatter)
    }
}

struct Cashflows(Vec<f64>);
impl Value for Cashflows {}

fn project(payment: &AnnualPayment, inflation: &Rate, years: &ProjectionYears) -> Cashflows {
    Cashflows(
        (1..=years.0)
            .scan(payment.0, |amount, _| {
                let payment = *amount;
                *amount *= 1.0 + inflation.0;
                Some(payment)
            })
            .collect(),
    )
}

fn discount(cashflows: &Cashflows, rate: &Rate) -> UsdLiability {
    UsdLiability(
        cashflows
            .0
            .iter()
            .enumerate()
            .map(|(index, payment)| payment / (1.0 + rate.0).powf((index + 1) as f64))
            .sum(),
    )
}

fn stressed_rate(rate: &Rate, shock: &Rate) -> Rate {
    Rate((rate.0 - shock.0).max(0.0))
}

fn sum(values: &[&UsdLiability]) -> UsdLiability {
    UsdLiability(values.iter().map(|value| value.0).sum())
}

module! {
    pub Group(inflation: Rate, discount_rate: Rate, config spec: GroupSpec) {
        pub input payment: AnnualPayment = spec.annual_payment;
        pub input years: ProjectionYears = spec.years;
        node cashflows: Cashflows = project(payment, inflation, years);
        pub node liability: UsdLiability = discount(cashflows, discount_rate);
    }
}

module! {
    pub Company(inflation: Rate, discount_rate: Rate, config spec: CompanySpec) {
        pub module groups = for group in spec.groups {
            group.id.clone() => Group(inflation, discount_rate, group)
        };
        pub node liability: UsdLiability = sum(groups[*].liability);
    }
}

module! {
    pub PortfolioModel @ "Portfolio"(config companies: Vec<CompanySpec>) {
        pub module market {
            pub input inflation: Rate = Rate::from_fraction(0.02).expect("valid inflation");
            pub input discount: Rate = Rate::from_fraction(0.05).expect("valid discount");
            pub input shock: Rate;
            pub input basis: Basis = Basis::Base;
            node stress_discount: Rate = stressed_rate(discount, shock);
            pub node rate: Rate = match basis {
                Basis::Base => discount,
                Basis::Stress => stress_discount,
            };
        }
        pub module companies = for company in companies {
            company.id.clone() => Company(market.inflation, market.rate, company)
        };
        pub node liability: UsdLiability = sum(companies[*].liability);
    }
}

pub struct Portfolio(PortfolioModel);

impl Deref for Portfolio {
    type Target = PortfolioModel;

    fn deref(&self) -> &PortfolioModel {
        &self.0
    }
}

impl ModelDefinition for Portfolio {
    type Config = Vec<CompanySpec>;
    const CONFIG_SCHEMA: &'static str = "portfolio-companies@1";

    fn build(builder: &mut GraphBuilder, companies: Self::Config) -> Result<Self> {
        register_value::<AnnualPayment>(builder, "annual-payment-usd@1")?;
        register_value::<ProjectionYears>(builder, "projection-years@1")?;
        register_value::<Rate>(builder, "portfolio-rate-fraction@1")?;
        register_value::<Basis>(builder, "portfolio-basis@1")?;
        register_value::<UsdLiability>(builder, "liability-usd@1")?;
        Ok(Self(PortfolioModel::build(builder, companies)?))
    }
}

fn register_value<T>(builder: &mut GraphBuilder, schema: &str) -> Result<()>
where
    T: Value + Serialize + DeserializeOwned + PartialEq,
{
    builder.register::<T>(schema)?;
    builder.register_comparator::<T>(|a, b| {
        if a == b {
            ValueComparison::Equal
        } else {
            ValueComparison::Different(serde_json::Value::Null)
        }
    });
    Ok(())
}

pub fn groups(company_count: usize, group_count: usize) -> Vec<CompanySpec> {
    (0..company_count)
        .map(|company| CompanySpec {
            id: format!("company_{company}"),
            groups: (0..group_count)
                .map(|group| GroupSpec {
                    id: format!("group_{group}"),
                    annual_payment: AnnualPayment::from_usd(85_000.0 + group as f64 * 700.0)
                        .expect("valid sample payment"),
                    years: ProjectionYears::try_from(10 + (group % 30) as u32)
                        .expect("valid sample term"),
                })
                .collect(),
        })
        .collect()
}
