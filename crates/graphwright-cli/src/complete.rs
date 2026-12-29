//! What Tab offers at the end of a line.

use crate::{
    command::{OPTIONS, assignment, commands, partial_words},
    path::{boundaries, short_path},
};
use graphwright::{NodeId, graph::Description};

/// A completion. A short path is listed as the full path it means.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub shown: String,
    pub inserted: String,
}

impl Candidate {
    fn new(text: impl Into<String>) -> Self {
        let shown = text.into();
        Self {
            inserted: shown.clone(),
            shown,
        }
    }
}

/// What the current scenario offers.
pub(crate) trait Names {
    fn graph(&self) -> &Description;
    fn scenarios(&self) -> Vec<String>;
    fn params(&self) -> Vec<&NodeId>;
    fn results(&self) -> Vec<&NodeId>;
    /// The keys of a map, or nothing for another parameter.
    fn keys(&self, param: &NodeId) -> Vec<String>;
}

/// A path in full and without the names of collections.
struct Forms([String; 2]);

impl Forms {
    fn node(graph: &Description, id: &NodeId) -> Self {
        Self([graph.nodes[id].path.clone(), short_path(graph, id)])
    }

    fn entry(&self, key: &str) -> Self {
        Self(self.0.each_ref().map(|path| format!("{path}{key}")))
    }

    /// The end of a form that starts with the text, from a whole name onwards.
    fn ending(&self, typed: &str) -> Option<&str> {
        self.0.iter().find_map(|form| {
            let mut ends = boundaries(form).into_iter().map(|start| &form[start..]);
            ends.find(|end| end.starts_with(typed))
        })
    }
}

/// Full paths that start with the text or, without any, short paths that do.
fn paths(forms: &[Forms], typed: &str) -> Vec<Candidate> {
    let full = forms.iter().map(|Forms([full, _])| full);
    let full: Vec<_> = full.filter(|path| path.starts_with(typed)).collect();
    if !full.is_empty() {
        return full.into_iter().map(Candidate::new).collect();
    }
    let short = forms.iter().filter_map(|form| {
        form.ending(typed).map(|end| Candidate {
            shown: form.0[0].clone(),
            inserted: end.into(),
        })
    });
    let mut short: Vec<_> = short.collect();
    if let [only] = &mut short[..] {
        only.inserted.clone_from(&only.shown);
    }
    short
}

fn starting(words: impl IntoIterator<Item = String>, typed: &str) -> Vec<Candidate> {
    let words = words.into_iter().filter(|word| word.starts_with(typed));
    words.map(Candidate::new).collect()
}

/// The start of the last word of the line, and what can take its place.
pub(crate) fn complete(names: &impl Names, line: &str) -> (usize, Vec<Candidate>) {
    let nothing = (line.len(), Vec::new());
    let Some(words) = partial_words(line) else {
        return nothing;
    };
    let Some((&typed, before)) = words.split_last() else {
        return nothing;
    };
    let start = line.len() - typed.len();
    let Some((&command, given)) = before.split_first() else {
        let commands = commands().map(|command| format!("{command} "));
        return (start, starting(commands, typed));
    };
    if typed.starts_with("--") {
        let options = OPTIONS.iter().filter(|(_, of)| of.contains(&command));
        let options = options.map(|(option, _)| format!("{option} "));
        return (start, starting(options, typed));
    }
    let scenarios = || names.scenarios().into_iter().map(|name| format!("@{name}"));
    let named = given.iter().filter(|word| word.starts_with('@')).count();
    if typed.starts_with('@') || command == "use" || command == "compare" && named < 2 {
        return (start, starting(scenarios(), typed));
    }

    let graph = names.graph();
    let last = given.iter().rfind(|word| !word.starts_with(['@', '-']));
    let forms: Vec<_> = match command {
        "show" | "results" | "compare" => {
            let results = names.results().into_iter();
            results.map(|id| Forms::node(graph, id)).collect()
        }
        "params" | "set" | "add" | "remove" | "clear" | "reset" => {
            // A value or a new name follows, and neither is known.
            let value = matches!(command, "set" | "add")
                && last.is_some_and(|word| assignment(word).is_none());
            if value || last == Some(&"as") || assignment(typed).is_some() {
                return nothing;
            }
            let private = command == "params" || given.contains(&"--private");
            let mut forms = Vec::new();
            for id in names.params() {
                if !private && !graph.nodes[id].public {
                    continue;
                }
                let param = Forms::node(graph, id);
                if matches!(command, "set" | "remove") && typed.contains('[') {
                    let keys = names.keys(id).into_iter();
                    forms.extend(keys.map(|key| param.entry(&bracketed(&key, typed))));
                }
                forms.push(param);
            }
            forms
        }
        _ => return nothing,
    };
    let mut found = paths(&forms, typed);
    found.sort_by(|a, b| a.shown.cmp(&b.shown));
    (start, found)
}

/// A key as it is typed, given as JSON. Quotes are left out if they can be.
fn bracketed(key: &str, typed: &str) -> String {
    let plain = key.trim_matches('"');
    let simple = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let ambiguous =
        key.starts_with('"') && serde_json::from_str::<serde_json::Value>(plain).is_ok();
    if typed.contains("[\"") || ambiguous || plain.is_empty() || !plain.chars().all(simple) {
        format!("[{key}]")
    } else {
        format!("[{plain}]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Shell, covers, portfolio};
    use graphwright::{Engine, ModelDefinition};

    fn portfolio() -> Shell<portfolio::Portfolio> {
        let engine = Engine::new();
        let base = engine.create(portfolio::groups(2, 3)).unwrap();
        Shell::new(engine, base)
    }

    fn covers() -> Shell<covers::Policies> {
        let engine = Engine::new();
        let base = engine.create(covers::policies()).unwrap();
        Shell::new(engine, base)
    }

    /// The line after a completion for each candidate.
    fn lines<M: ModelDefinition>(shell: &Shell<M>, line: &str) -> Vec<String> {
        let (start, found) = complete(shell, line);
        let lines = found
            .iter()
            .map(|one| format!("{}{}", &line[..start], one.inserted));
        lines.collect()
    }

    #[test]
    fn commands_options_and_scenarios() {
        let mut shell = portfolio();
        assert_eq!(lines(&shell, "sh"), ["show "]);
        assert_eq!(lines(&shell, "re"), ["results ", "remove ", "reset "]);
        assert_eq!(lines(&shell, "qu"), ["quit "]);
        assert_eq!(lines(&shell, "").len(), commands().count());
        for command in commands() {
            // Each is a command, though it may need more words.
            let error = crate::command::parse(command).err();
            let error = error.map_or_else(String::new, |error| error.to_string());
            assert!(command == "quit" || !error.contains("unknown"), "{error}");
        }
        assert_eq!(lines(&shell, "set --p"), ["set --private "]);
        assert!(lines(&shell, "set --fu").is_empty());
        shell.execute("set discount=0.04 as low-rate").unwrap();
        assert_eq!(
            lines(&shell, "compare @base "),
            ["compare @base @base", "compare @base @low-rate"]
        );
        assert_eq!(lines(&shell, "show @l"), ["show @low-rate"]);
        assert_eq!(
            lines(&shell, "compare @base @low-rate liab"),
            ["compare @base @low-rate liability"]
        );
    }

    #[test]
    fn a_short_path_completes_to_the_full_one() {
        let shell = portfolio();
        assert_eq!(lines(&shell, "set disc"), ["set market.discount"]);
        assert_eq!(
            lines(&shell, "set shock=0.01 bas"),
            ["set shock=0.01 market.basis"]
        );
        assert_eq!(
            lines(&shell, "set company_1.group_2.pay"),
            ["set companies.company_1.groups.group_2.payment"]
        );
        // Several matches keep what was typed and list what it can mean.
        let (_, found) = complete(&shell, "set pay");
        assert_eq!(found.len(), 6);
        assert!(found.iter().all(|one| one.inserted == "payment"));
        assert_eq!(found[0].shown, "companies.company_0.groups.group_0.payment");
        assert!(lines(&shell, "set liab").is_empty());
        assert_eq!(lines(&shell, "show shar"), ["show shares"]);
    }

    #[test]
    fn values_and_new_names_are_not_completed() {
        let shell = portfolio();
        for line in [
            "set discount ",
            "set discount=",
            "set discount=0.1 as ",
            "nothing ",
            "undo ",
            "set x]",
        ] {
            assert!(lines(&shell, line).is_empty(), "{line}");
        }
    }

    #[test]
    fn entries_of_a_map() {
        let mut shell = covers();
        assert_eq!(lines(&shell, "set anna.ch"), ["set policies.anna.choices"]);
        assert_eq!(
            lines(&shell, "set anna.choices[in"),
            ["set policies.anna.choices[income]"]
        );
        assert_eq!(lines(&shell, "remove policies.anna.choices[").len(), 3);
        let quoted = lines(&shell, r#"set policies.anna.choices["in"#);
        assert_eq!(quoted, [r#"set policies.anna.choices["income"]"#]);
        shell
            .execute(r#"add anna.choices["a b"] {"Life":{"insured":1}}"#)
            .unwrap();
        let spaced = lines(&shell, r#"set anna.choices["a "#);
        assert_eq!(spaced, [r#"set policies.anna.choices["a b"]"#]);
        // What Tab offers has to be accepted.
        let reply = shell.execute(&format!(r#"{} {{"Life":{{"insured":2}}}}"#, spaced[0]));
        assert!(reply.is_ok());
    }
}
