//! What a command returns. The terminal prints it as text or JSON.

use graphwright::{NodeId, PublishedValue};
use serde::Serialize;
use serde_json::{Map, Value as Json};
use std::fmt::{self, Display, Write};

/// A value, unless it is too large to print without being asked for.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Shown {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Json>,
    /// The size of a value that was left out, in characters of JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted: Option<usize>,
    /// Why there is no result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Shown {
    const LIMIT: usize = 2_000;

    pub(crate) fn new(value: Json, full: bool) -> Self {
        let size = if full { 0 } else { value.to_string().len() };
        if size > Self::LIMIT {
            return Self {
                omitted: Some(size),
                ..Self::default()
            };
        }
        Self {
            value: Some(value),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Param {
    pub path: String,
    pub id: NodeId,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Whether it has a value. An empty option is set, with the value null.
    pub set: bool,
    pub private: bool,
    /// The value is a list of pairs, and `set` can change one entry.
    pub map: bool,
    #[serde(flatten)]
    pub shown: Shown,
}

/// A published result and, in a comparison, its earlier value.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    pub path: String,
    pub id: NodeId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Shown>,
    #[serde(flatten)]
    pub shown: Shown,
}

/// A parameter whose value differs. `None` is a parameter that is not set.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    pub path: String,
    pub id: NodeId,
    pub private: bool,
    pub before: Option<Json>,
    pub after: Option<Json>,
    /// The fields or entries that differ, if the value has any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Part {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Json>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Scenario {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Reply {
    Params {
        scenario: String,
        params: Vec<Param>,
    },
    Results {
        available: Vec<Row>,
    },
    Shown {
        scenario: String,
        results: Vec<Row>,
    },
    Edited {
        scenario: String,
        from: String,
        changed: Vec<Change>,
    },
    Compared {
        baseline: String,
        candidate: String,
        changed: Vec<Change>,
        results: Vec<Row>,
        /// Results left out because they are equal.
        unchanged: usize,
    },
    Scenarios {
        current: String,
        scenarios: Vec<Scenario>,
    },
    Current {
        current: String,
    },
    Opened {
        scenario: String,
        opened: String,
    },
    Saved {
        scenario: String,
        saved: String,
    },
    Help {
        help: String,
    },
}

/// Plain JSON for a published value. Its own encoding names each kind.
pub(crate) fn plain(value: &PublishedValue) -> Json {
    let object = |fields: &[(String, PublishedValue)]| {
        let fields = fields
            .iter()
            .map(|(key, value)| (key.clone(), plain(value)));
        Json::Object(fields.collect())
    };
    match value {
        PublishedValue::Bool(value) => (*value).into(),
        PublishedValue::Signed(value) => (*value).into(),
        PublishedValue::Unsigned(value) => (*value).into(),
        PublishedValue::Float(value) if value.is_finite() => (*value).into(),
        PublishedValue::Float(value) => value.to_string().into(),
        PublishedValue::Text(value) => value.as_str().into(),
        PublishedValue::Record(fields) | PublishedValue::Collection(fields) => object(fields),
        PublishedValue::Variant(name, value) => {
            Json::Object(Map::from_iter([(name.clone(), plain(value))]))
        }
        PublishedValue::Series(values) => values.iter().map(plain).collect(),
        PublishedValue::Empty | PublishedValue::NotApplicable => Json::Null,
    }
}

/// The entries of an encoded map, which is a list of pairs with distinct keys.
fn entries(value: &Json) -> Option<Vec<(String, &Json)>> {
    let pairs = value
        .as_array()?
        .iter()
        .map(|pair| match pair.as_array()?.as_slice() {
            [key, value] => Some((format!("[{key}]"), value)),
            _ => None,
        });
    pairs.collect()
}

/// The parts that differ between two values of one parameter. Fields are
/// compared one by one only if both values have the same ones.
pub(crate) fn parts(before: &Json, after: &Json, is_map: bool) -> Vec<Part> {
    let mut found = Vec::new();
    if is_map && let (Some(old), Some(new)) = (entries(before), entries(after)) {
        let get = |all: &[(String, &Json)], key: &str| {
            let entry = all.iter().find(|(other, _)| other == key);
            entry.map(|(_, value)| (*value).clone())
        };
        for (key, value) in &old {
            match get(&new, key) {
                Some(after) => fields(key, value, &after, &mut found),
                None => found.push(Part {
                    path: key.clone(),
                    before: Some((*value).clone()),
                    after: None,
                }),
            }
        }
        let added = new.iter().filter(|(key, _)| get(&old, key).is_none());
        found.extend(added.map(|(key, value)| Part {
            path: key.clone(),
            before: None,
            after: Some((*value).clone()),
        }));
    } else if before.is_object() && after.is_object() {
        fields("", before, after, &mut found);
    }
    // A single part without a path is the whole value.
    found.retain(|part| !part.path.is_empty());
    found
}

fn fields(path: &str, before: &Json, after: &Json, found: &mut Vec<Part>) {
    if before == after {
        return;
    }
    if let (Json::Object(old), Json::Object(new)) = (before, after)
        && old.keys().eq(new.keys())
    {
        for (key, value) in old {
            fields(&format!("{path}.{key}"), value, &new[key], found);
        }
        return;
    }
    found.push(Part {
        path: path.into(),
        before: Some(before.clone()),
        after: Some(after.clone()),
    });
}

/// Large numbers with separators and two decimals, small ones with six digits.
/// JSON output has the exact number.
fn number(value: f64) -> String {
    if value == 0.0 || !value.is_finite() || value.abs() >= 1e15 {
        return if value == 0.0 {
            "0".into()
        } else {
            value.to_string()
        };
    }
    if value.abs() < 1_000.0 {
        let rounded: f64 = format!("{value:.5e}").parse().expect("a formatted number");
        return rounded.to_string();
    }
    let text = format!("{:.2}", value.abs());
    let (whole, decimals) = text.split_once('.').expect("two decimals");
    let mut out = String::from(if value < 0.0 { "-" } else { "" });
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if decimals != "00" {
        out.push('.');
        out.push_str(decimals);
    }
    out
}

fn result(value: &Json) -> String {
    match value {
        Json::Number(value) => match value.as_f64() {
            Some(float) if value.is_f64() => number(float),
            _ => value.to_string(),
        },
        Json::Array(items) => {
            let items: Vec<_> = items.iter().map(result).collect();
            format!("[{}]", items.join(", "))
        }
        Json::Object(fields) => {
            let fields: Vec<_> = fields
                .iter()
                .map(|(key, value)| format!("{key}: {}", result(value)))
                .collect();
            format!("{{ {} }}", fields.join(", "))
        }
        Json::String(text) => text.clone(),
        Json::Null => "none".into(),
        Json::Bool(value) => value.to_string(),
    }
}

impl Shown {
    fn text(&self, format: impl Fn(&Json) -> String) -> String {
        match self {
            Self {
                error: Some(error), ..
            } => format!("({error})"),
            Self {
                value: Some(value), ..
            } => format(value),
            Self {
                omitted: Some(size),
                ..
            } => format!("({size} characters, use --full to see it)"),
            _ => "(not set)".into(),
        }
    }
}

fn setting(value: Option<&Json>) -> String {
    value.map_or_else(|| "(not set)".into(), Json::to_string)
}

/// Lines of text columns, each as wide as its widest cell.
struct Table<'a, const N: usize>(&'a [[String; N]]);

impl<const N: usize> Display for Table<'_, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let width = |column: usize| {
            let cells = self.0.iter().map(|row| row[column].chars().count());
            cells.max().unwrap_or(0)
        };
        let widths: [usize; N] = std::array::from_fn(width);
        for (index, row) in self.0.iter().enumerate() {
            let mut line = String::new();
            for (cell, width) in row.iter().zip(widths) {
                write!(line, "{cell:width$}   ")?;
            }
            let start = if index > 0 { "\n" } else { "" };
            write!(f, "{start}{}", line.trim_end())?;
        }
        Ok(())
    }
}

fn compared(row: &Row) -> [String; 3] {
    let before = row.before.clone().unwrap_or_default();
    let change = format!("{} → {}", before.text(result), row.shown.text(result));
    [
        format!("  {}", row.path),
        change,
        difference(&before, &row.shown),
    ]
}

fn changes(changed: &[Change]) -> Vec<[String; 2]> {
    let mut rows = Vec::new();
    for change in changed {
        let private = if change.private { " (private)" } else { "" };
        let path = format!("  {}{private}", change.path);
        if change.parts.is_empty() {
            let (before, after) = (change.before.as_ref(), change.after.as_ref());
            rows.push([path, format!("{} → {}", setting(before), setting(after))]);
            continue;
        }
        rows.push([path, String::new()]);
        rows.extend(change.parts.iter().map(|part| {
            let side = |value: &Option<Json>| match value {
                Some(value) => value.to_string(),
                None => "(none)".into(),
            };
            let change = format!("{} → {}", side(&part.before), side(&part.after));
            [format!("    {}", part.path), change]
        }));
    }
    rows
}

fn difference(before: &Shown, after: &Shown) -> String {
    let number = |shown: &Shown| shown.value.as_ref()?.as_f64();
    let (Some(old), Some(new)) = (number(before), number(after)) else {
        return String::new();
    };
    let change = new - old;
    if change == 0.0 {
        return "unchanged".into();
    }
    let sign = if change > 0.0 { "+" } else { "" };
    let absolute = format!("{sign}{}", self::number(change));
    if old == 0.0 {
        return absolute;
    }
    format!("{absolute} ({sign}{:.2}%)", 100.0 * change / old.abs())
}

impl Display for Reply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Params { params, .. } => {
                let mut rows = Vec::new();
                for param in params {
                    let private = if param.private { "private" } else { "" };
                    let value = param.shown.value.as_ref().filter(|_| param.map);
                    if let Some(entries) = value.and_then(entries).filter(|all| !all.is_empty()) {
                        rows.push([param.path.clone(), String::new(), private.into()]);
                        let entries = entries.into_iter();
                        rows.extend(entries.map(|(key, value)| {
                            [format!("  {key}"), value.to_string(), String::new()]
                        }));
                    } else {
                        let value = param.shown.text(Json::to_string);
                        rows.push([param.path.clone(), value, private.into()]);
                    }
                }
                Table(&rows).fmt(f)
            }
            Self::Results { available } => {
                let rows: Vec<_> = available.iter().map(|row| [row.path.clone()]).collect();
                Table(&rows).fmt(f)
            }
            Self::Shown { results, .. } => {
                let rows: Vec<_> = results
                    .iter()
                    .map(|row| [row.path.clone(), row.shown.text(result)])
                    .collect();
                Table(&rows).fmt(f)
            }
            Self::Edited {
                scenario,
                from,
                changed,
            } => {
                if changed.is_empty() {
                    return write!(f, "@{scenario} = @{from}, with no value changed");
                }
                writeln!(f, "@{scenario} = @{from} with")?;
                Table(&changes(changed)).fmt(f)
            }
            Self::Compared {
                changed,
                results,
                unchanged,
                ..
            } => {
                let mut sections = Vec::new();
                if !changed.is_empty() {
                    sections.push(format!("Parameters\n{}", Table(&changes(changed))));
                }
                if !results.is_empty() {
                    let rows: Vec<_> = results.iter().map(compared).collect();
                    sections.push(format!("Results\n{}", Table(&rows)));
                }
                match unchanged {
                    0 if sections.is_empty() => sections.push("No differences".into()),
                    0 => {}
                    1 => sections.push("1 result is unchanged".into()),
                    count => sections.push(format!("{count} results are unchanged")),
                }
                f.write_str(&sections.join("\n\n"))
            }
            Self::Scenarios { current, scenarios } => {
                let rows: Vec<_> = scenarios
                    .iter()
                    .map(|scenario| {
                        let from = scenario.from.as_ref();
                        let mark = if scenario.name == *current {
                            "current"
                        } else {
                            ""
                        };
                        [
                            format!("@{}", scenario.name),
                            from.map_or_else(String::new, |from| format!("from @{from}")),
                            mark.into(),
                        ]
                    })
                    .collect();
                Table(&rows).fmt(f)
            }
            Self::Current { current } => write!(f, "now at @{current}"),
            Self::Opened { scenario, opened } => write!(f, "@{scenario} = {opened}"),
            Self::Saved { scenario, saved } => write!(f, "saved @{scenario} to {saved}"),
            Self::Help { help } => f.write_str(help),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_readable() {
        let cases = [
            (4_678_121.766, "4,678,121.77"),
            (-407_772.09, "-407,772.09"),
            (999.123_456, "999.123"),
            (1_000.0, "1,000"),
            (0.04, "0.04"),
            (-0.0, "0"),
            (1.0e-9, "0.000000001"),
        ];
        for (value, text) in cases {
            assert_eq!(number(value), text);
        }
    }
}
