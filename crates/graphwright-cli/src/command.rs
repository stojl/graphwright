//! The text of a command. Values are JSON, or a plain word for text.

use graphwright::{Error, Result};
use serde_json::Value as Json;

pub(crate) const USAGE: &str = "\
params [PATH]                      List parameters
results [PATH]                     List published results
show [@SCENARIO] PATH...           Calculate results
set [@SCENARIO] PATH=VALUE... [as NAME]
                                   Change parameters in a new scenario
add [@SCENARIO] PATH[KEY]=VALUE... [as NAME]
                                   Add entries to a map
remove [@SCENARIO] PATH[KEY]... [as NAME]
                                   Remove entries from a map
clear [@SCENARIO] PATH... [as NAME]
                                   Remove the values of parameters
reset [@SCENARIO] PATH... [as NAME]
                                   Return parameters to their defaults
compare @A @B [PATH...]            Compare parameters and results
scenarios                          List scenarios
use @NAME                          Make a scenario the current one
undo                               Go back to the scenario this one was made from
open FILE [as NAME]                Open a saved model
save [@SCENARIO] FILE              Save a scenario as a model
help, quit

Options, given right after the command
  --private   Change parameters that are private to their module
  --full      Show large values
  --force     Replace an existing file when saving

A short path such as `discount` works if only one parameter or result matches.
VALUE is JSON. A plain word is text. `set PATH VALUE` changes one parameter, and
`set PATH[KEY] VALUE` one entry of a map.";

#[derive(Debug, PartialEq)]
pub(crate) enum Edit {
    Set(Vec<(String, Json)>),
    Add(Vec<(String, Json)>),
    Remove(Vec<String>),
    Clear(Vec<String>),
    Reset(Vec<String>),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    Params {
        scenario: Option<String>,
        path: Option<String>,
        full: bool,
    },
    Results {
        path: Option<String>,
    },
    Show {
        scenario: Option<String>,
        paths: Vec<String>,
        full: bool,
    },
    Edit {
        base: Option<String>,
        edit: Edit,
        name: Option<String>,
        private: bool,
    },
    Compare {
        baseline: String,
        candidate: String,
        paths: Vec<String>,
        full: bool,
    },
    Scenarios,
    Use(String),
    Undo,
    Open {
        file: String,
        name: Option<String>,
    },
    Save {
        scenario: Option<String>,
        file: String,
        force: bool,
    },
    Help,
}

pub(crate) fn error(message: impl Into<String>) -> Error {
    Error::Query(message.into())
}

/// Each option and the commands that have it.
pub(crate) const OPTIONS: [(&str, &[&str]); 3] = [
    ("--private", &["set", "add", "remove", "clear", "reset"]),
    ("--full", &["params", "show", "compare"]),
    ("--force", &["save"]),
];

/// The names of the commands, as listed in the help.
pub(crate) fn commands() -> impl Iterator<Item = &'static str> {
    let lines = USAGE.lines().take_while(|line| !line.is_empty());
    let lines = lines.filter(|line| !line.starts_with(' '));
    lines.flat_map(|line| {
        let names = if line.contains(',') {
            line
        } else {
            line.split(' ').next().unwrap_or(line)
        };
        names.split(", ")
    })
}

fn words(line: &str) -> Result<Vec<&str>> {
    let (words, open) = split(line)?;
    if open {
        return Err(error("a quote, bracket or brace is not closed"));
    }
    Ok(words)
}

/// The commands in text that was pasted. A line ends a command, unless a quote,
/// bracket or brace is still open.
pub(crate) fn pasted(text: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut command = String::new();
    for line in text.lines() {
        command.push_str(line);
        let comment = command.trim_start().starts_with('#');
        if !comment && split(&command).is_ok_and(|(_, open)| open) {
            command.push('\n');
        } else {
            commands.push(std::mem::take(&mut command));
        }
    }
    if !command.is_empty() {
        commands.push(command);
    }
    commands
}

/// The words of a line that is still being typed. The last one is empty after
/// a space.
pub(crate) fn partial_words(line: &str) -> Option<Vec<&str>> {
    let (mut words, open) = split(line).ok()?;
    if !open && !words.last().is_some_and(|word| line.ends_with(word)) {
        words.push(&line[line.len()..]);
    }
    Some(words)
}

/// Split at spaces outside quotes, brackets and braces, and tell whether one of
/// those is still open.
fn split(line: &str) -> Result<(Vec<&str>, bool)> {
    let mut words = Vec::new();
    let (mut start, mut depth, mut quoted, mut escaped) = (None, 0_usize, false, false);
    for (at, c) in line.char_indices() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        if c.is_whitespace() && depth == 0 {
            words.extend(start.take().map(|start| &line[start..at]));
            continue;
        }
        start.get_or_insert(at);
        match c {
            '"' => quoted = true,
            '[' | '{' => depth += 1,
            ']' | '}' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| error(format!("unexpected {c}")))?;
            }
            _ => {}
        }
    }
    words.extend(start.map(|start| &line[start..]));
    Ok((words, quoted || depth > 0))
}

/// Split `PATH=VALUE` at the first `=` outside quotes and brackets.
pub(crate) fn assignment(word: &str) -> Option<(&str, &str)> {
    let (mut depth, mut quoted, mut escaped) = (0_usize, false, false);
    for (at, c) in word.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ if quoted => {}
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            '=' if depth == 0 => return Some((&word[..at], &word[at + 1..])),
            _ => {}
        }
    }
    None
}

fn value(text: &str) -> Result<Json> {
    match serde_json::from_str(text) {
        Ok(value) => Ok(value),
        // Something that starts like JSON was meant as JSON.
        Err(cause) if text.is_empty() || text.starts_with(['{', '[', '"']) => {
            Err(error(format!("{text:?} is not a valid value: {cause}")))
        }
        Err(_) => Ok(Json::String(text.into())),
    }
}

/// A file name, quoted if it contains spaces.
fn file(word: &str) -> Result<String> {
    if word.starts_with('"') {
        return serde_json::from_str(word).map_err(|_| error(format!("invalid file name {word}")));
    }
    Ok(word.into())
}

struct Words<'a> {
    command: &'a str,
    rest: Vec<&'a str>,
}

impl<'a> Words<'a> {
    fn misuse(&self) -> Error {
        let usage: Vec<_> = USAGE
            .lines()
            .skip_while(|line| line.split_whitespace().next() != Some(self.command))
            .take(1)
            .map(|line| line.split("  ").next().unwrap_or(line))
            .collect();
        error(format!("expected {}", usage.concat()))
    }

    /// Take the options and a scenario from the front, in any order.
    fn leading<const N: usize>(
        &mut self,
        options: [&str; N],
    ) -> Result<([bool; N], Option<String>)> {
        let (mut given, mut scenario) = ([false; N], None);
        while let Some(&word) = self.rest.first() {
            if let Some(name) = word.strip_prefix('@') {
                if scenario.is_some() {
                    return Err(self.misuse());
                }
                scenario = Some(name.into());
            } else if word.starts_with("--") {
                let known = options.iter().position(|option| *option == word);
                let known =
                    known.ok_or_else(|| error(format!("{} has no option {word}", self.command)))?;
                given[known] = true;
            } else {
                break;
            }
            self.rest.remove(0);
        }
        if let Some(late) = self.rest.iter().find(|word| options.contains(word)) {
            let command = self.command;
            return Err(error(format!("give {late} right after {command}")));
        }
        Ok((given, scenario))
    }

    fn name(&mut self) -> Option<String> {
        match self.rest[..] {
            [_, .., "as", name] => {
                self.rest.truncate(self.rest.len() - 2);
                Some(name.strip_prefix('@').unwrap_or(name).into())
            }
            _ => None,
        }
    }

    fn paths(&self) -> Vec<String> {
        self.rest.iter().map(|&word| word.into()).collect()
    }

    fn at_most_one(&self) -> Result<Option<String>> {
        match self.rest[..] {
            [] => Ok(None),
            [path] => Ok(Some(path.into())),
            _ => Err(self.misuse()),
        }
    }

    fn assignments(&self) -> Result<Vec<(String, Json)>> {
        if let [path, text] = self.rest[..]
            && assignment(path).is_none()
        {
            return Ok(vec![(path.into(), value(text)?)]);
        }
        let pairs = self.rest.iter().map(|word| {
            let (path, text) = assignment(word).ok_or_else(|| self.misuse())?;
            Ok((path.into(), value(text)?))
        });
        pairs.collect()
    }
}

/// Parse one line. A blank line or a comment is `None`.
pub(crate) fn parse(line: &str) -> Result<Option<Command>> {
    if line.trim_start().starts_with('#') {
        return Ok(None);
    }
    let words = words(line)?;
    let Some((&command, rest)) = words.split_first() else {
        return Ok(None);
    };
    let mut words = Words {
        command,
        rest: rest.to_vec(),
    };
    let parsed = match command {
        "params" => {
            let ([full], scenario) = words.leading(["--full"])?;
            let path = words.at_most_one()?;
            Command::Params {
                scenario,
                path,
                full,
            }
        }
        "results" => Command::Results {
            path: words.at_most_one()?,
        },
        "show" => {
            let ([full], scenario) = words.leading(["--full"])?;
            if words.rest.is_empty() {
                return Err(words.misuse());
            }
            Command::Show {
                scenario,
                paths: words.paths(),
                full,
            }
        }
        "set" | "add" | "remove" | "clear" | "reset" => {
            let ([private], base) = words.leading(["--private"])?;
            let name = words.name();
            if words.rest.is_empty() {
                return Err(words.misuse());
            }
            let edit = match command {
                "set" => Edit::Set(words.assignments()?),
                "add" => Edit::Add(words.assignments()?),
                "remove" => Edit::Remove(words.paths()),
                "clear" => Edit::Clear(words.paths()),
                _ => Edit::Reset(words.paths()),
            };
            Command::Edit {
                base,
                edit,
                name,
                private,
            }
        }
        "compare" => {
            let full = words.rest.first() == Some(&"--full");
            if full {
                words.rest.remove(0);
            }
            let scenario = |word: &&str| word.strip_prefix('@').map(String::from);
            let mut names = words.rest.iter().take(2).filter_map(scenario);
            let (Some(baseline), Some(candidate)) = (names.next(), names.next()) else {
                return Err(words.misuse());
            };
            Command::Compare {
                baseline,
                candidate,
                paths: words.rest[2..].iter().map(|&path| path.into()).collect(),
                full,
            }
        }
        "scenarios" if rest.is_empty() => Command::Scenarios,
        "undo" if rest.is_empty() => Command::Undo,
        "help" => Command::Help,
        "use" => match rest {
            [name] => Command::Use(name.strip_prefix('@').unwrap_or(name).into()),
            _ => return Err(words.misuse()),
        },
        "open" => {
            let name = words.name();
            let [path] = words.rest[..] else {
                return Err(words.misuse());
            };
            Command::Open {
                file: file(path)?,
                name,
            }
        }
        "save" => {
            let ([force], scenario) = words.leading(["--force"])?;
            let [path] = words.rest[..] else {
                return Err(words.misuse());
            };
            Command::Save {
                scenario,
                file: file(path)?,
                force,
            }
        }
        "scenarios" | "undo" => return Err(error(format!("{command} takes no arguments"))),
        _ => {
            return Err(error(format!(
                "unknown command {command:?}. Enter help for a list."
            )));
        }
    };
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(line: &str) -> Vec<(String, Json)> {
        match parse(line).unwrap().unwrap() {
            Command::Edit {
                edit: Edit::Set(pairs),
                ..
            } => pairs,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn values_can_contain_spaces_and_signs() {
        let pairs = set(r#"set a={"x": "p = q"} b[k="1"].c=Stress d="two words" e=2026-01-01"#);
        let expected = [
            ("a", json!({ "x": "p = q" })),
            (r#"b[k="1"].c"#, json!("Stress")),
            ("d", json!("two words")),
            ("e", json!("2026-01-01")),
        ];
        assert_eq!(pairs, expected.map(|(path, value)| (path.into(), value)));
        assert_eq!(set("set feed a=b"), [("feed".into(), json!("a=b"))]);
    }

    #[test]
    fn a_scenario_an_option_and_a_name_are_recognised() {
        let line = "set @base --private x=1 as low-rate";
        let Some(Command::Edit {
            base,
            name,
            private,
            ..
        }) = parse(line).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (base.as_deref(), name.as_deref()),
            (Some("base"), Some("low-rate"))
        );
        assert!(private);
    }

    #[test]
    fn malformed_commands_are_errors() {
        for line in [
            "set",
            "set x",
            "set x=",
            "set x={",
            "set x=[1,]",
            "set x 1 2",
            "set --force x=1",
            "set x=1 --private",
            "show",
            "compare @a",
            "compare a b",
            "undo now",
            "save",
            "nothing",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
        for line in ["", "   ", "# a comment"] {
            assert_eq!(parse(line).unwrap(), None);
        }
    }

    #[test]
    fn pasted_text_has_a_command_per_line() {
        let text = "# it's \"open\nset a 1\r\nset b {\n  \"c\": 2\n}\nshow d";
        let commands = [
            "# it's \"open",
            "set a 1",
            "set b {\n  \"c\": 2\n}",
            "show d",
        ];
        assert_eq!(pasted(text), commands);
        assert_eq!(pasted("set a [1\nshow d"), ["set a [1\nshow d\n"]);
    }
}
