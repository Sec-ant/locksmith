pub(crate) fn linked_importer(from: &str, target: &str) -> String {
    let mut segments = Vec::new();
    for segment in from.split('/').chain(target.split('/')) {
        match segment {
            "" | "." => {}
            ".." if segments.last().is_some_and(|last| *last != "..") => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        ".".into()
    } else {
        segments.join("/")
    }
}

/// Relative POSIX path from workspace importer `from` to `to` (`.` when equal).
/// Returns `None` if stepping out of `from` would have to descend back through
/// an unnamed ancestor above `.` (i.e., `from` has more leading `..` than `to`).
pub(crate) fn relative_path(from: &str, to: &str) -> Option<String> {
    let from: Vec<_> = from
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let to: Vec<_> = to
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    if from[common..].contains(&"..") {
        return None;
    }
    let relative = std::iter::repeat_n("..", from.len() - common)
        .chain(to[common..].iter().copied())
        .collect::<Vec<_>>()
        .join("/");
    Some(if relative.is_empty() {
        ".".into()
    } else {
        relative
    })
}

#[cfg(test)]
mod tests {
    use super::{linked_importer, relative_path};

    #[test]
    fn relative_links_render_across_siblings() {
        for (target, expected) in [("p/a", "."), ("p/b", "../b"), ("q/b", "../../q/b")] {
            let link = relative_path("p/a", target).unwrap();
            assert_eq!(link, expected);
            assert_eq!(linked_importer("p/a", &link), target);
        }
        assert_eq!(relative_path("..", "p/a"), None);
    }

    #[test]
    fn relative_links_round_trip_across_normalized_workspace_paths() {
        let mut paths = Vec::new();
        for (outside, prefix) in [(0, "."), (1, ".."), (2, "../..")] {
            let mut level = vec![prefix.to_string()];
            paths.push((prefix.to_string(), outside));
            for _ in 0..3 {
                level = level
                    .iter()
                    .flat_map(|parent| {
                        ["a", "b"].map(|child| {
                            if parent == "." {
                                child.into()
                            } else {
                                format!("{parent}/{child}")
                            }
                        })
                    })
                    .collect();
                paths.extend(level.iter().cloned().map(|path| (path, outside)));
            }
        }
        for (from, from_outside) in &paths {
            for (to, to_outside) in &paths {
                let link = relative_path(from, to);
                assert_eq!(link.is_some(), from_outside <= to_outside, "{from} to {to}");
                if let Some(link) = link {
                    assert_eq!(linked_importer(from, &link), *to, "{from} via {link}");
                }
            }
        }
    }
}
