use graphwright::PersistedValue;
use serde::{Deserialize, Serialize};
use std::{
    fmt::{self, Display},
    str::FromStr,
};

#[derive(Debug)]
pub struct ValueError(&'static str);

impl Display for ValueError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.0)
    }
}

impl std::error::Error for ValueError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, PersistedValue)]
#[serde(try_from = "u32")]
#[graph(schema = "workforce-headcount@1")]
pub struct Headcount(u32);

impl Headcount {
    pub fn new(value: u32) -> Result<Self, ValueError> {
        (1..=10_000)
            .contains(&value)
            .then_some(Self(value))
            .ok_or(ValueError("Headcount must be between 1 and 10,000."))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for Headcount {
    type Error = ValueError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Display for Headcount {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

impl FromStr for Headcount {
    type Err = ValueError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(
            value
                .parse()
                .map_err(|_| ValueError("Enter a whole number."))?,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, PersistedValue)]
#[serde(try_from = "u32")]
#[graph(schema = "workforce-budget@1")]
pub struct Budget(u32);

impl Budget {
    pub fn new(value: u32) -> Result<Self, ValueError> {
        (1..=1_000_000)
            .contains(&value)
            .then_some(Self(value))
            .ok_or(ValueError(
                "Budget per employee must be between 1 and 1,000,000.",
            ))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for Budget {
    type Error = ValueError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Display for Budget {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

impl FromStr for Budget {
    type Err = ValueError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(
            value
                .parse()
                .map_err(|_| ValueError("Enter a whole number."))?,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, PersistedValue)]
#[serde(try_from = "String")]
#[graph(schema = "workforce-company-id@1")]
pub struct CompanyId(String);

impl CompanyId {
    pub fn new(value: String) -> Result<Self, ValueError> {
        if value.is_empty()
            || !value
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            Err(ValueError(
                "Company codes use lowercase letters, digits and hyphens.",
            ))
        } else {
            Ok(Self(value))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CompanyId {
    type Error = ValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl Display for CompanyId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

impl FromStr for CompanyId {
    type Err = ValueError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value.to_owned())
    }
}

/// A saved choice can remain valid even if the directory no longer lists it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, PersistedValue)]
#[serde(transparent)]
#[graph(schema = "workforce-department-id@1")]
pub struct DepartmentId(String);

impl From<&str> for DepartmentId {
    fn from(value: &str) -> Self {
        Self(value.into())
    }
}

impl Display for DepartmentId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PersistedValue)]
#[graph(schema = "workforce-department@1")]
pub struct Department {
    pub id: DepartmentId,
    pub name: String,
}

impl Display for Department {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.name)
    }
}
