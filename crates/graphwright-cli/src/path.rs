//! Find nodes by a full or short path.

use crate::command::error;
use graphwright::{NodeId, Result, graph::Description};

/// One name in a node's path, from the outermost module inwards.
struct Segment<'a> {
    name: &'a str,
    key: &'a str,
    /// A collection's own name, such as `companies`, can be left out.
    collection: bool,
}

impl Segment<'_> {
    fn is(&self, text: &str) -> bool {
        self.name == text || self.key == text
    }
}

fn segments<'a>(graph: &'a Description, id: &NodeId) -> Vec<Segment<'a>> {
    let node = &graph.nodes[id];
    let mut segments = vec![Segment {
        name: &node.name,
        key: &node.local_key,
        collection: false,
    }];
    let mut module = &graph.modules[&node.module];
    // The root module is not part of a path.
    while let Some(parent) = &module.parent {
        segments.push(Segment {
            name: &module.name,
            key: &module.local_key,
            collection: module.members.is_some(),
        });
        module = &graph.modules[parent];
    }
    segments.reverse();
    segments
}

/// The path without the names of collections, written as the core writes paths.
pub(crate) fn short_path(graph: &Description, id: &NodeId) -> String {
    let mut path = String::new();
    let segments = segments(graph, id);
    for segment in segments.iter().filter(|segment| !segment.collection) {
        let name = segment.name;
        let mut chars = name.chars();
        let plain = chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
            && chars.all(|c| c == '_' || c.is_alphanumeric());
        if !plain {
            path.push_str(&format!("[{}]", serde_json::Value::from(name)));
        } else {
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(name);
        }
    }
    path
}

/// Where each name in a path starts.
pub(crate) fn boundaries(path: &str) -> Vec<usize> {
    let starts = split(path).unwrap_or_default().into_iter();
    let starts = starts.map(|(_, start)| start);
    starts
        .map(|start| start + usize::from(path[start..].starts_with('.')))
        .collect()
}

/// The key of an entry, as in `choices[income]`.
#[derive(Debug, PartialEq)]
pub(crate) struct Key {
    pub text: String,
    /// A quoted key is always text. Others can be a number, for instance.
    pub quoted: bool,
}

fn names(path: &str) -> Result<Vec<String>> {
    Ok(split(path)?.into_iter().map(|(name, _)| name).collect())
}

/// Separate the last name from a path that ends in brackets.
fn split_key(path: &str) -> Result<Option<(&str, Key)>> {
    let Some((text, start)) = split(path)?.pop() else {
        return Ok(None);
    };
    let brackets = &path[start..];
    if start == 0 || !brackets.starts_with('[') {
        return Ok(None);
    }
    let quoted = brackets.starts_with("[\"");
    Ok(Some((&path[..start], Key { text, quoted })))
}

/// Split `a.b["c d"].e` or `a.b[c].e` into names and where each starts.
fn split(path: &str) -> Result<Vec<(String, usize)>> {
    let invalid = || error(format!("invalid path {path:?}"));
    let mut names = Vec::new();
    let mut rest = path;
    while !rest.is_empty() {
        let start = path.len() - rest.len();
        if let Some(inner) = rest.strip_prefix('[') {
            if inner.starts_with('"') {
                let mut read = serde_json::Deserializer::from_str(inner).into_iter::<String>();
                let name = read.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
                names.push((name, start));
                rest = &inner[read.byte_offset()..];
                rest = rest.strip_prefix(']').ok_or_else(invalid)?;
            } else {
                let (name, after) = inner.split_once(']').ok_or_else(invalid)?;
                names.push((name.into(), start));
                rest = after;
            }
        } else {
            let rest_of = if names.is_empty() {
                rest
            } else {
                rest.strip_prefix('.').ok_or_else(invalid)?
            };
            let end = rest_of.find(['.', '[']).unwrap_or(rest_of.len());
            names.push((rest_of[..end].into(), start));
            rest = &rest_of[end..];
        }
        if names.last().is_some_and(|(name, _)| name.is_empty()) {
            return Err(invalid());
        }
    }
    if names.is_empty() {
        return Err(invalid());
    }
    Ok(names)
}

/// Whether the names end the path, with collection names left out or given.
fn ends_with(path: &[Segment<'_>], names: &[String]) -> bool {
    let Some((name, names)) = names.split_last() else {
        return true;
    };
    let Some((segment, path)) = path.split_last() else {
        return false;
    };
    segment.is(name) && ends_with(path, names)
        || segment.collection && ends_with(path, &[names, std::slice::from_ref(name)].concat())
}

/// The nodes a path can mean. A full path takes precedence over short ones.
fn matching<'a>(
    graph: &'a Description,
    path: &str,
    candidates: impl Iterator<Item = &'a NodeId>,
) -> Result<Vec<&'a NodeId>> {
    let candidates: Vec<_> = candidates.collect();
    if path.starts_with('/') {
        let by_id = candidates.into_iter().filter(|id| id.as_str() == path);
        return Ok(by_id.collect());
    }
    let names = names(path)?;
    let paths = candidates.into_iter().map(|id| (id, segments(graph, id)));
    let paths: Vec<_> = paths.collect();
    let select = |matches: &dyn Fn(&[Segment<'_>]) -> bool| -> Vec<_> {
        let found = paths.iter().filter(|(_, path)| matches(path));
        found.map(|(id, _)| *id).collect()
    };
    let full = select(&|path| {
        path.len() == names.len() && path.iter().zip(&names).all(|(at, name)| at.is(name))
    });
    if !full.is_empty() {
        return Ok(full);
    }
    Ok(select(&|path| ends_with(path, &names)))
}

/// Find the one node that a path means.
pub(crate) fn find<'a>(
    graph: &'a Description,
    path: &str,
    kind: &str,
    candidates: impl Iterator<Item = &'a NodeId>,
) -> Result<&'a NodeId> {
    const LISTED: usize = 10;
    match matching(graph, path, candidates)?[..] {
        [id] => Ok(id),
        [] => {
            // A name of the other kind is a likely mistake.
            let others = matching(graph, path, graph.nodes.keys())?;
            Err(error(match others[..] {
                [id] if graph.nodes[id].param.is_some() => {
                    format!("{} is a parameter, not a {kind}", graph.nodes[id].path)
                }
                [id] if kind == "parameter" => {
                    format!(
                        "{} is calculated and cannot be changed",
                        graph.nodes[id].path
                    )
                }
                [id] => format!("{} is not published", graph.nodes[id].path),
                _ => format!("there is no {kind} {path}"),
            }))
        }
        ref several => {
            let listed = several.iter().take(LISTED);
            let mut message = format!("{path} matches {} {kind}s", several.len());
            for id in listed {
                message.push_str("\n  ");
                message.push_str(&graph.nodes[*id].path);
            }
            if several.len() > LISTED {
                message.push_str("\n  …");
            }
            Err(error(message))
        }
    }
}

/// Find a parameter, or a parameter and the key of an entry in its value.
pub(crate) fn find_param<'a>(
    graph: &'a Description,
    path: &str,
    params: impl Iterator<Item = &'a NodeId> + Clone,
) -> Result<(&'a NodeId, Option<Key>)> {
    if path.starts_with('/') {
        // An ID can itself contain brackets, so look for it first.
        let entry = params.clone().find_map(|id| {
            let key = path.strip_prefix(id.as_str())?;
            key.starts_with('[').then_some((id, key))
        });
        if let Some((id, key)) = entry {
            // The key needs something before it to be split off.
            let (_, key) = split_key(&format!("x{key}"))?
                .ok_or_else(|| error(format!("invalid path {path:?}")))?;
            return Ok((id, Some(key)));
        }
        return Ok((find(graph, path, "parameter", params)?, None));
    }
    if !matching(graph, path, params.clone())?.is_empty() {
        return Ok((find(graph, path, "parameter", params)?, None));
    }
    if let Some((prefix, key)) = split_key(path)?
        && !matching(graph, prefix, params.clone())?.is_empty()
    {
        return Ok((find(graph, prefix, "parameter", params)?, Some(key)));
    }
    // The path may go further into a value than can be changed.
    for (_, start) in split(path)?.into_iter().skip(1).rev() {
        if let [id] = matching(graph, &path[..start], params.clone())?[..] {
            let (param, part) = (&graph.nodes[id].path, &path[start..]);
            return Err(error(format!(
                "{part} in {param} cannot be changed on its own. Set the whole value, or a whole entry of a map"
            )));
        }
    }
    Ok((find(graph, path, "parameter", params)?, None))
}

/// Keep the nodes that a path means or that are inside a module it means.
pub(crate) fn within<'a>(
    graph: &'a Description,
    path: Option<&str>,
    candidates: impl Iterator<Item = &'a NodeId>,
) -> Result<Vec<&'a NodeId>> {
    let Some(path) = path else {
        return Ok(candidates.collect());
    };
    let names = names(path)?;
    let inside = candidates.filter(|id| {
        let segments = segments(graph, id);
        (1..=segments.len()).any(|end| ends_with(&segments[..end], &names))
    });
    let inside: Vec<_> = inside.collect();
    if inside.is_empty() {
        return Err(error(format!("nothing to list for {path}")));
    }
    Ok(inside)
}
