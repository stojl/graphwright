use graphwright::Value;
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

/// A whole number from 1 to a maximum. Parsing, decoding and construction
/// all enforce the bounds.
macro_rules! bounded {
    ($name:ident, $schema:literal, $max:literal, $message:literal) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Value)]
        #[serde(try_from = "u32")]
        #[graph(schema = $schema)]
        pub struct $name(u32);

        impl $name {
            pub fn new(value: u32) -> Result<Self, ValueError> {
                (1..=$max)
                    .contains(&value)
                    .then_some(Self(value))
                    .ok_or(ValueError($message))
            }

            pub fn get(self) -> u32 {
                self.0
            }
        }

        impl TryFrom<u32> for $name {
            type Error = ValueError;

            fn try_from(value: u32) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl Display for $name {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(out)
            }
        }

        impl FromStr for $name {
            type Err = ValueError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                let value = value.parse();
                Self::new(value.map_err(|_| ValueError("Enter a whole number."))?)
            }
        }
    };
}

bounded!(
    Headcount,
    "workforce-headcount@1",
    10_000,
    "Headcount must be between 1 and 10,000."
);
bounded!(
    Budget,
    "workforce-budget@1",
    1_000_000,
    "Budget per employee must be between 1 and 1,000,000."
);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Value)]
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
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Value)]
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

#[derive(Clone, Debug, Serialize, Deserialize, Value)]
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
