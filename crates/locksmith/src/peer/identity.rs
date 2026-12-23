//! Encode and decode pnpm peer identities, and linked paths.
use super::{WorkspaceLinks, canonical_binding};
pub(super) use crate::model::pin::{context_tokens, suffix_tokens};
use crate::{
    LinkedPeerEncoding,
    model::checksum::{HashStyle, digest},
    model::graph,
    model::patch::hash_in_key,
    model::pin,
};
use std::{borrow::Cow, collections::BTreeMap};

/// Parse balanced suffixes without splitting nested peer identities. Hash-only
/// suffixes deliberately remain opaque.
pub(crate) fn context(key: &str) -> Option<BTreeMap<&str, &str>> {
    let mut result = BTreeMap::new();
    for (name, value) in context_tokens(key)? {
        if result.insert(name, value).is_some() {
            return None;
        }
    }
    Some(result)
}

pub(super) fn peer_text(
    peers: &BTreeMap<String, String>,
    flat: bool,
    linked_peer_encoding: LinkedPeerEncoding,
) -> String {
    let mut ids = peers
        .iter()
        .map(|(n, v)| peer_id(n, v, flat, linked_peer_encoding))
        .collect::<Vec<_>>();
    // pnpm sorts complete identities: `react-dom@…` precedes `react@…`.
    ids.sort_unstable();
    ids.join(")(")
}

pub(super) fn peer_id(name: &str, value: &str, flat: bool, encoding: LinkedPeerEncoding) -> String {
    if let Some(path) = value.strip_prefix("link:") {
        return format!("{name}@{}", link_peer_id(path, encoding));
    }
    let (name, value) = canonical_binding(name, value);
    format!(
        "{name}@{}",
        if flat { pin::package_key(value) } else { value }
    )
}

// A v9 key can spell a local file peer by its manifest version. Reuse that
// spelling for the same recorded file. A different parent must witness the
// complete consumer record with the requested peer bindings.
fn recorded_file_versions<'a>(
    doc: Option<&crate::Value>,
    parents: &[Option<&crate::Value>],
    key: &str,
    source: &BTreeMap<String, String>,
    target: &'a BTreeMap<String, String>,
) -> Cow<'a, BTreeMap<String, String>> {
    let mut encoded = Cow::Borrowed(target);
    let Some(doc) = doc else { return encoded };
    for (peer, provider) in target {
        let Some((name, path)) = pin::file_pin(peer, provider) else {
            continue;
        };
        let Some(previous) = source.get(peer) else {
            continue;
        };
        let (original_name, version) = canonical_binding(peer, previous);
        if original_name == name
            && parents.iter().flatten().any(|&parent| {
                parent["packages"][format!("{name}@file:{path}")]["version"].as_str()
                    == Some(version)
                    && witnesses_file_peer(doc, parent, key, peer, provider, target)
            })
        {
            encoded.to_mut().insert(peer.clone(), previous.clone());
        }
    }
    encoded
}

// Named transitive peers carry their version through ordinary wrappers. Follow
// the recorded consumers that actually requested the peer; unrelated packages
// or a version token alone do not identify a local archive.
fn witnesses_file_peer(
    origin: &crate::Value,
    witness: &crate::Value,
    key: &str,
    peer: &str,
    provider: &str,
    target: &BTreeMap<String, String>,
) -> bool {
    let Some(snapshots) = graph::section(witness, "snapshots") else {
        return false;
    };
    let Some((root, _)) = snapshots.get_key_value(key) else {
        return false;
    };
    let mut pending = vec![root.as_str()];
    let mut seen = std::collections::HashSet::new();
    let mut found = false;
    while let Some(key) = pending.pop() {
        if !seen.insert(key) {
            continue;
        }
        let record = &snapshots[key];
        let release = pin::package_key(key);
        let package = &witness["packages"][release];
        let transitive = graph::transitive(record).any(|n| n == peer);
        if !transitive && !graph::declares_peer(witness, package, peer) {
            continue;
        }
        if !std::ptr::eq(origin, witness)
            && !(package["resolution"]["integrity"].is_string()
                && graph::same_package(&origin["packages"][release], package)
                && graph::matching_snapshot_edges(
                    record,
                    &origin["snapshots"][key],
                    |_, name, observed, old| {
                        observed == old
                            || (graph::declares_peer(witness, package, name)
                                && target.get(name).is_some_and(|wanted| wanted == observed))
                    },
                ))
        {
            return false;
        }
        if let Some((_, actual)) = graph::dependency(record, peer) {
            if actual != provider {
                return false;
            }
            found = true;
        } else if transitive {
            for (_, alias, raw) in graph::dep_edges(record) {
                let child = graph::snapshot_key(
                    alias,
                    raw.as_str().expect("snapshot reference"),
                    Some(snapshots),
                );
                if let Some((key, _)) = snapshots.get_key_value(&child) {
                    pending.push(key);
                }
            }
        }
    }
    found
}

pub(crate) fn root_provider(importer: &str, reference: &str) -> String {
    reference.strip_prefix("link:").map_or_else(
        || reference.into(),
        |path| format!("link:{}", graph::linked_importer(importer, path)),
    )
}

// Version-specific path encoding belongs to the instance identifier. The
// dependency edge retains the original root-relative workspace link.
pub(crate) fn link_peer_id(path: &str, encoding: LinkedPeerEncoding) -> String {
    if encoding == LinkedPeerEncoding::Path {
        return pin::link_path_peer_id(path);
    }
    let mut encoded = String::with_capacity(path.len().min(100));
    for ch in path.chars() {
        let ch = if ch <= '\u{1f}'
            || ('\u{80}'..='\u{9f}').contains(&ch)
            || "<>:\"/\\|?*".contains(ch)
        {
            '+'
        } else {
            ch
        };
        if ch != '+' || !encoded.ends_with('+') {
            encoded.push(ch);
        }
    }
    if encoded.starts_with('.') {
        encoded = format!("+{}", encoded.trim_start_matches('.'));
    }
    let encoded = encoded.trim_end_matches('.');
    let encoded = if !encoded.is_empty() && encoded.chars().all(|ch| ch == '+') {
        "+"
    } else if encoded.len() > 1 {
        encoded.trim_matches('+')
    } else {
        encoded
    };
    let lower = encoded.to_ascii_lowercase();
    let reserved = matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || (lower.len() == 4
            && (lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.as_bytes()[3].is_ascii_digit());
    let mut units: Vec<_> = encoded.encode_utf16().take(100).collect();
    if reserved && units.len() < 100 {
        units.push(u16::from(b'+'));
    }
    String::from_utf16_lossy(&units)
}

pub(crate) fn token_matches(name: &str, reference: &str, token_name: &str, token: &str) -> bool {
    if let Some(path) = reference.strip_prefix("link:") {
        return name == token_name
            && [LinkedPeerEncoding::Filename, LinkedPeerEncoding::Path]
                .into_iter()
                .any(|encoding| link_peer_id(path, encoding) == token);
    }
    let (actual, reference) = canonical_binding(name, reference);
    actual == token_name && (reference == token || pin::package_key(reference) == token)
}

pub(super) fn token_reference(links: &WorkspaceLinks, name: &str, token: &str) -> Option<String> {
    links
        .get(name)
        .and_then(|values| values.get(token))
        .cloned()
        .unwrap_or_else(|| Some(token.into()))
}
fn peer_hash(key: &str) -> Option<HashStyle> {
    HashStyle::recognize(key.rsplit_once('(')?.1.strip_suffix(')')?)
}

/// Verify a projected provider map against an identity already written by pnpm.
/// A new peer can move an instance across pnpm's suffix length threshold.
pub(crate) fn matches_bindings(
    key: &str,
    bindings: &BTreeMap<String, String>,
    flat: bool,
    encoding: LinkedPeerEncoding,
) -> bool {
    let style = peer_hash(key);
    encode(
        pin::package_key(key),
        hash_in_key(key),
        bindings,
        style,
        flat,
        encoding,
    ) == key
}

pub(super) fn v13_peers(
    target: &BTreeMap<String, String>,
    flatten: impl Fn(&str, &str) -> bool,
) -> pin::V13Peers<'static> {
    let mut peers = pin::V13Peers::default();
    for (name, value) in target {
        if let Some(path) = value.strip_prefix("link:") {
            peers.link(name, path);
        } else {
            let mut provider = peer_id(name, value, false, LinkedPeerEncoding::Path);
            if flatten(name, &provider) {
                provider.truncate(pin::package_key(&provider).len());
            }
            peers.push(provider);
        }
    }
    peers
}

pub(super) fn v13_identity(
    package: &str,
    patch: Option<&str>,
    target: &BTreeMap<String, String>,
    limit: u64,
    flatten: impl Fn(&str, &str) -> bool,
) -> String {
    let mut result = package.to_owned();
    if let Some(hash) = patch {
        result.push_str(&format!("(patch_hash={hash})"));
    }
    v13_peers(target, flatten).append_to(&mut result, limit);
    result
}

impl super::Merger<'_> {
    pub(super) fn rebound_identity(
        &self,
        side: usize,
        key: &str,
        source: &super::Bindings,
        target: &BTreeMap<String, String>,
        patch: Option<&str>,
    ) -> String {
        if let Some(doc) = self.documents[side].filter(|doc| crate::model::schema::is_v13(doc)) {
            let limit = doc["settings"]["peersSuffixMaxLength"]
                .as_u64()
                .unwrap_or(1000);
            v13_identity(
                pin::package_key(key),
                patch,
                target,
                limit,
                |name, provider| {
                    self.dedupe_peers
                        || doc["settings"]["dedupePeers"] == true
                        || (provider.contains('(')
                            && (self.index.cyclic(side, key, name, provider)
                                || self
                                    .previous_bindings
                                    .get(provider)
                                    .is_some_and(|bindings| {
                                        bindings.iter().any(|(n, v)| {
                                            let (target, version) = canonical_binding(n, v);
                                            pin::package_parts(pin::package_key(key))
                                                == Some((target, pin::package_key(version)))
                                        })
                                    })))
                },
            )
        } else {
            let encoded = recorded_file_versions(
                self.documents[side],
                &self.documents[..3],
                key,
                &source.peers,
                target,
            );
            source.identity(
                key,
                &encoded,
                patch,
                self.dedupe_peers,
                self.linked_peer_encoding
                    .unwrap_or(source.linked_peer_encoding),
            )
        }
    }

    pub(crate) fn compatible_nested_identities(
        &self,
        side: usize,
        keys: [&str; 2],
        evidence: [&BTreeMap<String, String>; 2],
        config: &crate::WorkspaceConfig,
    ) -> bool {
        let doc = self.documents[side].expect("source of the recorded snapshot");
        let verifies = |pins: [&BTreeMap<String, String>; 2]| {
            self.projected_identity(keys, pins, pins[0], config, doc)
                .as_deref()
                == Some(keys[0])
        };
        if verifies(evidence) {
            return true;
        }
        // pnpm can shorten just the cyclic providers before hashing a v9
        // context. Check the original digest in each graph while retaining
        // the concrete bindings for the ordinary subtree projection.
        if keys.iter().any(|key| peer_hash(key).is_none()) {
            return false;
        }
        let shortened = [
            (side, keys[0], evidence[0]),
            (1 - side, keys[1], evidence[1]),
        ]
        .map(|(side, key, bindings)| {
            let mut pins = Cow::Borrowed(bindings);
            for (name, value) in bindings {
                if value.contains('(')
                    && !value.starts_with("link:")
                    && self.index.cyclic(
                        side,
                        key,
                        name,
                        &peer_id(name, value, false, LinkedPeerEncoding::Path),
                    )
                {
                    pins.to_mut()
                        .insert(name.clone(), pin::package_key(value).into());
                }
            }
            pins
        });
        shortened.iter().any(|pins| matches!(pins, Cow::Owned(_)))
            && verifies([&shortened[0], &shortened[1]])
    }

    /// Encode a mix of two witnessed contexts only if the same pnpm encoding
    /// reproduces both input identities, including the suffix length threshold.
    pub(crate) fn projected_identity(
        &self,
        keys: [&str; 2],
        evidence: [&BTreeMap<String, String>; 2],
        target: &BTreeMap<String, String>,
        config: &crate::WorkspaceConfig,
        lock: &crate::Value,
    ) -> Option<String> {
        let observed = keys.iter().find_map(|key| peer_hash(key));
        let hash = observed.or(config.extension_checksum.map(|h| match h {
            crate::ExtensionChecksum::Md5 => HashStyle::Md5Base32,
            crate::ExtensionChecksum::Sha256 => HashStyle::Sha256,
        }));
        // pnpm persists non-default suffix limits in lockfile settings.
        let limit = lock["settings"]
            .get("peersSuffixMaxLength")
            .map_or(Some(1000), |v| v.as_u64())?;
        let package = pin::package_key(keys[0]);
        let identity = |key, pins: &BTreeMap<String, String>, encoding| {
            let flat = config.resolution.lock.dedupe_peers;
            let long = peer_text(pins, flat, encoding).encode_utf16().count() as u64 > limit;
            Some(encode(
                package,
                hash_in_key(key),
                pins,
                if long { Some(hash?) } else { None },
                flat,
                encoding,
            ))
        };
        // Without configuration both formats are possible. Only workspace links
        // distinguish them; ordinary peer projections need just one pass.
        let infer_links = self.linked_peer_encoding.is_none()
            && evidence
                .into_iter()
                .chain([target])
                .any(|pins| pins.values().any(|value| value.starts_with("link:")));
        let formats = std::iter::once(self.linked_peer_encoding.unwrap_or_default())
            .chain(infer_links.then_some(LinkedPeerEncoding::Path));
        let mut matching = formats.filter(|format| {
            keys.into_iter()
                .zip(evidence)
                .all(|(key, pins)| identity(key, pins, *format).as_deref() == Some(key))
        });
        let projected = identity(keys[0], target, matching.next()?)?;
        for format in matching {
            if identity(keys[0], target, format)? != projected {
                return None;
            }
        }
        Some(projected)
    }
}

pub(super) fn encode(
    package: &str,
    patch: Option<&str>,
    peers: &BTreeMap<String, String>,
    hash: Option<HashStyle>,
    flat: bool,
    linked_peer_encoding: LinkedPeerEncoding,
) -> String {
    let mut key = package.to_owned();
    if let Some(patch) = patch {
        key.push_str(&format!("(patch_hash={patch})"));
    }
    let text = peer_text(peers, flat, linked_peer_encoding);
    if !text.is_empty() {
        key.push('(');
        match hash {
            Some(style) => key.push_str(&digest(&text, style)),
            None => key.push_str(&text),
        };
        key.push(')');
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inferred_formats_must_agree_on_the_projected_identity() {
        let merger = super::super::Merger::new([None; 3]);
        let pins = |path: &str| BTreeMap::from([("host".to_owned(), format!("link:{path}"))]);
        let source = pins("src");
        let common = "widget@1.0.0(host@src)";
        let project = |keys, evidence, target: &_| {
            merger.projected_identity(
                keys,
                evidence,
                target,
                &Default::default(),
                &crate::Value::Null,
            )
        };

        assert_eq!(
            project([common; 2], [&source; 2], &pins("dest")).as_deref(),
            Some("widget@1.0.0(host@dest)")
        );
        assert!(project([common; 2], [&source; 2], &pins("con")).is_none());

        let reserved = pins("con");
        assert!(
            project(
                ["widget@1.0.0(host@con+)", "widget@1.0.0(host@con)"],
                [&reserved; 2],
                &source
            )
            .is_none()
        );
    }
}
