use crate::model::{patch::split_suffix, pin};

/// Split the last balanced parenthesized group, including nested peer contexts.
pub(super) fn trailing_group(reference: &str) -> Option<(&str, &str)> {
    let before_close = reference.strip_suffix(')')?;
    let mut depth = 1;
    for (i, byte) in before_close.bytes().enumerate().rev() {
        match byte {
            b')' => depth += 1,
            b'(' => {
                depth -= 1;
                if depth == 0 {
                    return (i > 0).then(|| (&reference[..i], &before_close[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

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

/// pnpm shortens references to a package participating in a peer cycle
/// even from consumers outside the cycle. Names span all installed versions.
pub(crate) fn cyclic_peer_names<'a>(
    pairs: impl Iterator<Item = (&'a str, &'a str)>,
) -> std::collections::HashSet<&'a str> {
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
        .flatten()
        .map(|node| graph[node])
        .collect()
}

/// v13 hashes the complete sorted list, framing paths containing parentheses
/// so that a file name cannot be read as a nested peer.
pub(crate) fn append_v13_suffix(key: &mut String, mut peers: Vec<String>, limit: u64) {
    use crate::model::checksum::{HashStyle, digest};
    if !peers.is_empty() {
        peers.sort_unstable();
        let framed = peers.iter().any(|p| {
            pin::package_parts(pin::package_key(p))
                .and_then(|(_, v)| v.strip_prefix("file:"))
                .is_some_and(|path| path.contains(['(', ')']))
        });
        let body = if framed {
            digest(&format!("\0{}", peers.join("\0")), HashStyle::Sha256)
        } else {
            let text = peers.join(")(");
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
