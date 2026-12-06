use crate::domain::{CompanyId, DepartmentId};
use graphwright::{Engine, ExecutionContext, Result};
use std::{
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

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

    pub fn departments(
        &self,
        company: &CompanyId,
    ) -> std::result::Result<Vec<DepartmentId>, String> {
        let mode = self.mode();
        thread::sleep(self.delay);
        let ids = match (mode, company.as_str()) {
            (DirectoryMode::Offline, _) => return Err("The directory is offline.".into()),
            (DirectoryMode::Standard, "northwind") => ["operations", "finance", "people"],
            (DirectoryMode::Standard, "atlas") => ["operations", "research", "support"],
            (DirectoryMode::Updated, "northwind") => ["engineering", "finance", "people"],
            (DirectoryMode::Updated, "atlas") => ["engineering", "research", "support"],
            (_, company) => return Err(format!("Company {company:?} was not found.")),
        };
        Ok(ids.into_iter().map(DepartmentId::from).collect())
    }

    pub fn engine(&self) -> Result<Engine> {
        let context = ExecutionContext::new().with_resource(self.clone(), "demo-directory@1")?;
        Ok(Engine::with_context(context))
    }
}
