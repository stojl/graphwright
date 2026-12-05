use graphwright::{
    Engine, Error, ExecutionContext, GraphBuilder, ModelDefinition, Result, Scenario, Value, module,
};
use graphwright_egui::session::Commands;
use serde::{Deserialize, Serialize};
use std::{
    convert::Infallible,
    fmt::{self, Display},
    ops::Deref,
    str::FromStr,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use uuid::Uuid;

module! {
    #[graph(definition = "workforce-group@1")]
    pub Group(budget_per_employee: u32) {
        pub param headcount: u32;
        pub param department: DepartmentId = DepartmentId("operations".into());

        validate headcount_range = valid_headcount(headcount);
        pub node allocation: u64 = allocate(headcount, budget_per_employee);
    }
}

module! {
    #[graph(definition = "workforce-company@1")]
    pub Company(budget_per_employee: u32, config spec: CompanyConfig) {
        pub param code: CompanyId = CompanyId(spec.key);
        validate company_code = valid_company_code(code);

        #[graph(resource = Directory)]
        pub try node departments: Vec<DepartmentId> = Directory::departments(code);

        pub module groups = for group in spec.groups {
            group.key => Group(budget_per_employee)
        };
    }
}

module! {
    #[graph(definition = "workforce-plan@1")]
    pub Workforce @ "plan"(config spec: Config) {
        pub param budget_per_employee @ "budget": u32 = 1200;
        validate budget_range = valid_budget(budget_per_employee);

        pub module companies = for company in spec.companies {
            company.key.clone() => Company(budget_per_employee, company)
        };
    }
}

pub struct Plan(Workforce);

impl Deref for Plan {
    type Target = Workforce;

    fn deref(&self) -> &Workforce {
        &self.0
    }
}

impl ModelDefinition for Plan {
    type Config = Config;
    const CONFIG_SCHEMA: &'static str = "workforce-plan-configuration@1";

    fn build(builder: &mut GraphBuilder, config: Config) -> Result<Self> {
        builder.register::<CompanyId>("workforce-company-id@1")?;
        builder.register::<DepartmentId>("workforce-department-id@1")?;
        Ok(Self(Workforce::build(builder, config)?))
    }
}

fn allocate(headcount: &u32, budget_per_employee: &u32) -> u64 {
    u64::from(*headcount) * u64::from(*budget_per_employee)
}

fn valid_budget(budget: &u32) -> std::result::Result<(), &'static str> {
    (1..=1_000_000)
        .contains(budget)
        .then_some(())
        .ok_or("Budget per employee must be between 1 and 1,000,000.")
}

fn valid_headcount(headcount: &u32) -> std::result::Result<(), &'static str> {
    (1..=10_000)
        .contains(headcount)
        .then_some(())
        .ok_or("Headcount must be between 1 and 10,000.")
}

fn valid_company_code(code: &CompanyId) -> std::result::Result<(), &'static str> {
    let code = &code.0;
    (!code.is_empty()
        && code
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'))
    .then_some(())
    .ok_or("Company codes use lowercase letters, digits and hyphens.")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CompanyId(String);

impl Value for CompanyId {}

impl Display for CompanyId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

impl FromStr for CompanyId {
    type Err = Infallible;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Ok(Self(value.to_owned()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DepartmentId(String);

impl Value for DepartmentId {}

impl Display for DepartmentId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DirectoryMode {
    Standard,
    Updated,
    Offline,
}

#[derive(Clone)]
pub struct Directory {
    mode: Arc<Mutex<DirectoryMode>>,
    delay: Duration,
}

impl Directory {
    pub fn new(delay: Duration) -> Self {
        Self {
            mode: Arc::new(Mutex::new(DirectoryMode::Standard)),
            delay,
        }
    }

    pub fn mode(&self) -> DirectoryMode {
        *self.mode.lock().expect("directory mode lock poisoned")
    }

    pub fn set_mode(&self, mode: DirectoryMode) {
        *self.mode.lock().expect("directory mode lock poisoned") = mode;
    }

    fn departments(&self, company: &CompanyId) -> std::result::Result<Vec<DepartmentId>, String> {
        let mode = self.mode();
        thread::sleep(self.delay);
        let ids = match (mode, company.0.as_str()) {
            (DirectoryMode::Offline, _) => return Err("The directory is offline.".into()),
            (DirectoryMode::Standard, "northwind") => ["operations", "finance", "people"],
            (DirectoryMode::Standard, "atlas") => ["operations", "research", "support"],
            (DirectoryMode::Updated, "northwind") => ["engineering", "finance", "people"],
            (DirectoryMode::Updated, "atlas") => ["engineering", "research", "support"],
            (_, company) => return Err(format!("Company {company:?} was not found.")),
        };
        Ok(ids.into_iter().map(|id| DepartmentId(id.into())).collect())
    }

    pub fn engine(&self) -> Result<Engine> {
        let context = ExecutionContext::new().with_resource(self.clone(), "demo-directory@1")?;
        Ok(Engine::with_context(context))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    companies: Vec<CompanyConfig>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanyConfig {
    key: String,
    pub name: String,
    groups: Vec<GroupConfig>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupConfig {
    key: String,
    name: String,
}

impl Default for Config {
    fn default() -> Self {
        let group = |key: &str, name: &str| GroupConfig {
            key: key.into(),
            name: name.into(),
        };
        Self {
            companies: vec![
                CompanyConfig {
                    key: "northwind".into(),
                    name: "Northwind".into(),
                    groups: vec![group("field", "Field team"), group("office", "Office team")],
                },
                CompanyConfig {
                    key: "atlas".into(),
                    name: "Atlas".into(),
                    groups: vec![group("service", "Service team")],
                },
            ],
        }
    }
}

impl Config {
    pub fn company(&self, key: &str) -> &CompanyConfig {
        self.companies
            .iter()
            .find(|company| company.key == key)
            .expect("company was compiled from this configuration")
    }

    fn company_mut(&mut self, key: &str) -> Result<&mut CompanyConfig> {
        self.companies
            .iter_mut()
            .find(|company| company.key == key)
            .ok_or_else(|| Error::Query("Company is no longer present.".into()))
    }
}

impl CompanyConfig {
    pub fn group_name(&self, key: &str) -> &str {
        &self
            .groups
            .iter()
            .find(|group| group.key == key)
            .expect("group was compiled from this configuration")
            .name
    }

    fn group_position(&self, key: &str) -> Result<usize> {
        self.groups
            .iter()
            .position(|group| group.key == key)
            .ok_or_else(|| Error::Query("Group is no longer present.".into()))
    }
}

pub fn new_plan(engine: &Engine) -> Result<Scenario<Plan>> {
    let initial = engine.create::<Plan>(Config::default())?;
    engine.edit(&initial, |tx| {
        for (_, company) in initial.model().companies.iter() {
            for (_, group) in company.groups.iter() {
                tx.set(group.headcount, 8)?;
            }
        }
        Ok(())
    })
}

pub fn add_group(company: &str) -> impl FnOnce(&mut Commands<Plan>) + use<> {
    let company = company.to_owned();
    move |commands| {
        let key = Uuid::new_v4().simple().to_string();
        let group = GroupConfig {
            name: format!("Group {}", &key[..6]),
            key: key.clone(),
        };
        let owner = company.clone();
        commands.configure(
            move |config| {
                config.company_mut(&company)?.groups.push(group);
                Ok(())
            },
            move |tx| {
                let headcount = tx
                    .model()
                    .companies
                    .get(&owner)?
                    .groups
                    .get(&key)?
                    .headcount;
                tx.set(headcount, 1)
            },
        );
    }
}

pub fn remove_group(company: &str, group: &str) -> impl FnOnce(&mut Commands<Plan>) + use<> {
    let company = company.to_owned();
    let group = group.to_owned();
    move |commands| {
        commands.configure(
            move |config| {
                let company = config.company_mut(&company)?;
                let position = company.group_position(&group)?;
                company.groups.remove(position);
                Ok(())
            },
            |_| Ok(()),
        );
    }
}

pub fn move_group(
    company: &str,
    group: &str,
    offset: isize,
) -> impl FnOnce(&mut Commands<Plan>) + use<> {
    let company = company.to_owned();
    let group = group.to_owned();
    move |commands| {
        commands.configure(
            move |config| {
                let company = config.company_mut(&company)?;
                let position = company.group_position(&group)?;
                let destination = position
                    .checked_add_signed(offset)
                    .filter(|&index| index < company.groups.len())
                    .ok_or_else(|| {
                        Error::Query(
                            "Group is already at the end of the list in that direction.".into(),
                        )
                    })?;
                company.groups.swap(position, destination);
                Ok(())
            },
            |_| Ok(()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphwright_egui::session::{
        Session,
        core::persistence::{ScenarioArtifact, read_json},
    };

    #[test]
    fn workforce_artifact_round_trips_keyed_groups_and_owned_params() -> Result<()> {
        let directory = Directory::new(Duration::ZERO);
        let engine = directory.engine()?;
        let initial = new_plan(&engine)?;
        let session = Session::new(engine.clone(), initial, || {})?;
        let view = session.view();
        session.edit(view.token(), |tx| {
            let model = tx.model();
            let budget = model.budget_per_employee;
            let northwind = model.companies.get("northwind")?;
            let field = northwind.groups.get("field")?;
            let office = northwind.groups.get("office")?;
            let atlas = model.companies.get("atlas")?;
            let service = atlas.groups.get("service")?;
            let (field_size, office_size, service_size) =
                (field.headcount, office.headcount, service.headcount);
            let (field_department, office_department, service_department) =
                (field.department, office.department, service.department);
            let code = northwind.code;
            tx.set(budget, 1625)?;
            tx.set(code, CompanyId("atlas".into()))?;
            tx.set(field_size, 21)?;
            tx.set(office_size, 34)?;
            tx.set(service_size, 13)?;
            tx.set(field_department, DepartmentId("research".into()))?;
            tx.set(office_department, DepartmentId("support".into()))?;
            tx.set(service_department, DepartmentId("operations".into()))
        })?;
        let initial = session.view();
        let initial_company = initial.model().companies.get("northwind")?;
        let field_id = initial_company.groups.get("field")?.module_id().clone();
        let office_id = initial_company.groups.get("office")?.module_id().clone();
        let field_version = initial
            .scenario()
            .param_version(initial_company.groups.get("field")?.headcount)?;

        let mut commands = initial.commands();
        add_group("northwind")(&mut commands);
        session.commit(commands)?;
        let added = session.view();
        let company = added.model().companies.get("northwind")?;
        let (key, group) = company.groups.iter().next_back().unwrap();
        assert_eq!(added.get(group.headcount)?, &1);
        let mut commands = added.commands();
        remove_group("northwind", key)(&mut commands);
        session.commit(commands)?;
        let mut commands = session.view().commands();
        move_group("northwind", "office", -1)(&mut commands);
        session.commit(commands)?;

        let edited = session.view();
        let company = edited.model().companies.get("northwind")?;
        assert_eq!(company.groups.get("field")?.module_id(), &field_id);
        assert_eq!(company.groups.get("office")?.module_id(), &office_id);
        assert_eq!(
            edited
                .scenario()
                .param_version(company.groups.get("field")?.headcount)?,
            field_version
        );
        let path =
            std::env::temp_dir().join(format!("graphwright-workforce-{}.json", Uuid::new_v4()));
        session.save(&edited, &path)?;
        let from_disk = std::fs::read(&path);
        std::fs::remove_file(path)?;
        let artifact: ScenarioArtifact = read_json(from_disk?.as_slice())?;
        let restored = directory.engine()?.restore::<Plan>(&artifact)?;
        let model = restored.model();
        let company = model.companies.get("northwind")?;
        assert_eq!(
            model
                .companies
                .iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>(),
            ["northwind", "atlas"]
        );
        assert_eq!(
            company
                .groups
                .iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>(),
            ["office", "field"]
        );
        assert_eq!(restored.get(model.budget_per_employee)?, &1625);
        assert_eq!(restored.get(company.code)?.0, "atlas");
        let atlas = model.companies.get("atlas")?;
        assert_eq!(restored.get(atlas.code)?.0, "atlas");
        let service = atlas.groups.get("service")?;
        let office = company.groups.get("office")?;
        let field = company.groups.get("field")?;
        for (group, count, department) in [
            (field, 21, "research"),
            (office, 34, "support"),
            (service, 13, "operations"),
        ] {
            assert_eq!(restored.get(group.headcount)?, &count);
            assert_eq!(restored.get(group.department)?.0, department);
        }

        // The acquired list is fresh and a missing choice never changes the
        // persisted selection. The local computation reads the same snapshot.
        directory.set_mode(DirectoryMode::Updated);
        let execution = engine.evaluate_targets(
            &restored,
            graphwright_egui::session::core::Targets::new()
                .with(atlas.departments)
                .with(field.allocation),
        )?;
        assert!(
            !execution
                .get(atlas.departments)?
                .contains(restored.get(service.department)?)
        );
        assert_eq!(restored.get(service.department)?.0, "operations");
        assert_eq!(execution.get(field.allocation)?, &(21 * 1625));
        Ok(())
    }
}
