//! Interpret and encode peer groups shared by the resolver and the v13 codec.
use crate::model::{patch::split_suffix, pin};

pub(crate) fn context_tokens(key: &str) -> Option<Vec<(&str, &str)>> {
    suffix_tokens(
        split_suffix(&key[pin::package_key(key).len()..])
            .ok()?
            .peers,
    )
}

pub(crate) fn suffix_tokens(mut suffix: &str) -> Option<Vec<(&str, &str)>> {
    let mut result = Vec::new();
    while !suffix.is_empty() {
        let mut depth = 0;
        let mut end = None;
        for (i, c) in suffix.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end?;
        let token = suffix.get(1..end)?;
        let head = token.split('(').next()?;
        let start = if head.starts_with('@') {
            head.find('/')? + 1
        } else {
            0
        };
        let at = start + head[start..].find('@')?;
        result.push((&token[..at], &token[at + 1..]));
        suffix = &suffix[end + 1..];
    }
    Some(result)
}

/// pnpm 12+ uses a path-derived identifier for a linked peer.
pub(crate) fn link_path_peer_id(path: &str) -> String {
    let mut result = String::with_capacity(path.len());
    let mut last_plus = true;
    for ch in path.trim_start_matches('.').chars() {
        if ch < ' ' || "\"*+/:<>?\\|".contains(ch) {
            if !last_plus {
                result.push('+');
            }
            last_plus = true;
        } else {
            result.push(ch);
            last_plus = false;
        }
    }
    let len = result.trim_end_matches(['+', '.']).len();
    result.truncate(len);
    if result.is_empty() && !path.is_empty() {
        result.push('+');
    }
    result
}

/// Identify cyclic components in either the peer-name graph (across
/// releases) or the concrete provider graph (including aliases).
pub(crate) fn peer_cycles<'a>(
    pairs: impl Iterator<Item = (&'a str, &'a str)>,
) -> std::collections::HashMap<&'a str, usize> {
    use petgraph::{algo::kosaraju_scc, graph::DiGraph};
    let mut graph = DiGraph::<&str, ()>::new();
    let mut names = std::collections::HashMap::new();
    for (package, name) in pairs {
        let from = *names
            .entry(package)
            .or_insert_with(|| graph.add_node(package));
        let to = *names.entry(name).or_insert_with(|| graph.add_node(name));
        graph.update_edge(from, to, ());
    }
    kosaraju_scc(&graph)
        .into_iter()
        .filter(|scc| scc.len() > 1 || graph.contains_edge(scc[0], scc[0]))
        .enumerate()
        .flat_map(|(id, nodes)| nodes.into_iter().map(move |node| (node, id)))
        .map(|(node, id)| (graph[node], id))
        .collect()
}

/// Borrow already expanded provider keys. Preserve the distinction between
/// literal path parentheses and nested peer suffixes until hashing.
#[derive(Default)]
pub(crate) struct V13Peers<'a> {
    segments: Vec<std::borrow::Cow<'a, str>>,
    framed: bool,
}

impl<'a> V13Peers<'a> {
    pub(crate) fn needs_framing(reference: &str) -> bool {
        reference
            .strip_prefix("link:")
            .or_else(|| pin::file_pin("", reference).map(|(_, path)| path))
            .is_some_and(|path| path.contains(['(', ')']))
    }

    pub(crate) fn push(&mut self, id: impl Into<std::borrow::Cow<'a, str>>) {
        let id = id.into();
        self.framed |= Self::needs_framing(&id);
        self.segments.push(id);
    }

    pub(crate) fn link(&mut self, name: &str, path: &str) {
        self.framed |= path.contains(['(', ')']);
        self.segments
            .push(format!("{name}@{}", link_path_peer_id(path)).into());
    }

    pub(crate) fn append_to(mut self, key: &mut String, limit: u64) {
        use crate::model::checksum::{HashStyle, digest};
        if self.segments.is_empty() {
            return;
        }
        self.segments.sort_unstable();
        let body = if self.framed {
            digest(
                &format!("\0{}", self.segments.join("\0")),
                HashStyle::Sha256,
            )
        } else {
            let text = self.segments.join(")(");
            if text.len() as u64 > limit {
                digest(&text, HashStyle::Sha256)
            } else {
                text
            }
        };
        key.push('(');
        key.push_str(&body);
        key.push(')');
    }
}
