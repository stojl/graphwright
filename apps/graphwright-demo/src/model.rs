use crate::{
    directory::Directory,
    domain::{Budget, CompanyId, DepartmentId, Headcount},
};
use graphwright::{KeyedList, module};
use serde::{Deserialize, Serialize};

module! {
    #[graph(definition = "workforce-group@1", module_schema_version = 2)]
    pub Group(budget: Budget, config spec: GroupConfig) {
        pub param headcount: Headcount = spec.initial_headcount;
        pub param department: DepartmentId = DepartmentId::from("operations");
        #[graph(label = "Group allocation")]
        pub node allocation: u64 = allocate(headcount, budget);
    }
}

module! {
    #[graph(definition = "workforce-company@1")]
    pub Company(budget: Budget, config spec: CompanyConfig) {
        #[graph(label = "Company code")]
        pub param code: CompanyId = spec.initial_code;
        #[graph(resource = Directory)]
        pub try node departments: Vec<DepartmentId> = Directory::departments(code);
        pub module groups = for entry in spec.groups {
            entry.collection_key() => Group(budget, entry.into_value())
        };
    }
}

module! {
    #[graph(definition = "workforce-plan@1", config_schema = "workforce-plan-configuration@2",
            model_schema_version = 2, module_schema_version = 2)]
    pub Plan @ "plan"(config spec: Config) {
        register Headcount;
        register Budget;
        register CompanyId;
        register DepartmentId;
        #[graph(label = "Budget / employee")]
        pub param budget_per_employee @ "budget": Budget =
            Budget::new(1200).expect("valid workforce budget");
        pub module companies = for entry in spec.companies {
            entry.collection_key() => Company(budget_per_employee, entry.into_value())
        };
    }
}

fn allocate(headcount: &Headcount, budget: &Budget) -> u64 {
    u64::from(headcount.get()) * u64::from(budget.get())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub companies: KeyedList<CompanyConfig>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanyConfig {
    pub initial_code: CompanyId,
    pub groups: KeyedList<GroupConfig>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupConfig {
    pub initial_headcount: Headcount,
}

impl GroupConfig {
    pub fn for_added_group() -> Self {
        Self {
            initial_headcount: Headcount::new(1).expect("valid added group headcount"),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let initial = GroupConfig {
            initial_headcount: Headcount::new(8).expect("valid starting group headcount"),
        };
        let companies = [
            (
                "northwind",
                "Northwind",
                [("field", "Field team"), ("office", "Office team")].as_slice(),
            ),
            ("atlas", "Atlas", [("service", "Service team")].as_slice()),
        ];
        Self {
            companies: KeyedList::try_from_entries(companies.map(|(key, name, groups)| {
                let initial_code = key.parse().expect("valid company code");
                let groups = KeyedList::try_from_entries(
                    groups
                        .iter()
                        .map(|&(key, name)| (key, name, initial.clone())),
                )
                .expect("unique starting group keys");
                (
                    key,
                    name,
                    CompanyConfig {
                        initial_code,
                        groups,
                    },
                )
            }))
            .expect("unique starting company keys"),
        }
    }
}
