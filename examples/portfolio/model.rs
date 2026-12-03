use graphwright::{Value, module};

#[derive(Clone)]
pub struct GroupSpec {
    pub id: String,
    pub annual_payment: f64,
    pub years: u32,
}

#[derive(Clone)]
pub struct CompanySpec {
    pub id: String,
    pub groups: Vec<GroupSpec>,
}

#[derive(Clone, Copy)]
pub enum Basis {
    Base,
    Stress,
}

impl Value for Basis {}

struct Cashflows(Vec<f64>);
impl Value for Cashflows {}

fn project(payment: &f64, inflation: &f64, years: &u32) -> Cashflows {
    Cashflows(
        (1..=*years)
            .scan(*payment, |amount, _| {
                let payment = *amount;
                *amount *= 1.0 + inflation;
                Some(payment)
            })
            .collect(),
    )
}

fn discount(cashflows: &Cashflows, rate: &f64) -> f64 {
    cashflows
        .0
        .iter()
        .enumerate()
        .map(|(index, payment)| payment / (1.0 + rate).powf((index + 1) as f64))
        .sum()
}

fn stressed_rate(rate: &f64, shock: &f64) -> f64 {
    (rate - shock).max(0.0)
}

fn sum(values: &[&f64]) -> f64 {
    values.iter().map(|value| **value).sum()
}

module! {
    pub Group(inflation: f64, discount_rate: f64, config spec: GroupSpec) {
        #[unit(AnnualCurrency)]
        #[range(0.0..=1.0e12)]
        pub input payment: f64 = spec.annual_payment;
        #[range(1..=100)]
        pub input years: u32 = spec.years;
        node cashflows: Cashflows = project(payment, inflation, years);
        pub node liability: f64 = discount(cashflows, discount_rate);
    }
}

module! {
    pub Company(inflation: f64, discount_rate: f64, config spec: CompanySpec) {
        pub module groups = for group in spec.groups {
            group.id.clone() => Group(inflation, discount_rate, group)
        };
        pub node liability: f64 = sum(groups[*].liability);
    }
}

module! {
    pub Portfolio(config companies: Vec<CompanySpec>) {
        pub module market {
            #[unit(Fraction)]
            #[range(0.0..=0.25)]
            pub input inflation: f64 = 0.02;
            #[unit(Fraction)]
            #[range(0.0..=0.25)]
            pub input discount: f64 = 0.05;
            #[unit(Fraction)]
            #[range(0.0..=0.25)]
            pub input shock: f64;
            pub input basis: Basis = Basis::Base;
            node stress_discount: f64 = stressed_rate(discount, shock);
            pub node rate: f64 = match basis {
                Basis::Base => discount,
                Basis::Stress => stress_discount,
            };
        }
        pub module companies = for company in companies {
            company.id.clone() => Company(market.inflation, market.rate, company)
        };
        pub node liability: f64 = sum(companies[*].liability);
    }
}

pub fn groups(company_count: usize, group_count: usize) -> Vec<CompanySpec> {
    (0..company_count)
        .map(|company| CompanySpec {
            id: format!("company_{company}"),
            groups: (0..group_count)
                .map(|group| GroupSpec {
                    id: format!("group_{group}"),
                    annual_payment: 85_000.0 + group as f64 * 700.0,
                    years: 10 + (group % 30) as u32,
                })
                .collect(),
        })
        .collect()
}
