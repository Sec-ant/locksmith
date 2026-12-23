//! Decode bounded duplicate snapshot alternatives before contextual resolution.
use std::{collections::BTreeMap, fmt, sync::Arc};

use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use serde_json::Map;

use super::document::{document_kind, document_options, document_ranges, normalize_text};
use super::source::{Source, SourceRole};
use crate::{DocumentKind, LockfileError, Value};

type RecoveredDocuments = (BTreeMap<DocumentKind, Arc<Value>>, Vec<Arc<Source>>);
pub(crate) fn parse_with_alternatives(
    text: &str,
    patch_policy: crate::model::patch::RangePolicy,
    max_alternatives: usize,
    mut alternative: impl FnMut(DocumentKind, String, Vec<Value>),
) -> Result<RecoveredDocuments, LockfileError> {
    let normalized = normalize_text(text);
    let mut documents = BTreeMap::new();
    let mut sources = Vec::new();
    for range in document_ranges(&normalized) {
        let part = &normalized[range.clone()];
        let mut opts = document_options(part)?;
        opts.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::PassThrough;
        opts.merge_keys = serde_saphyr::MergeKeyPolicy::Error;
        let mut overflow = None;
        let mut detected_kind = None;
        let parsed = serde_saphyr::with_deserializer_from_str_with_options(part, opts, |de| {
            RecoveredDocumentSeed {
                max_alternatives,
                overflow: &mut overflow,
                detected_kind: &mut detected_kind,
            }
            .deserialize(de)
        });
        let mut parsed = match parsed {
            Ok(parsed) => parsed,
            Err(_) if overflow.is_some() => {
                let mut path = Vec::with_capacity(3);
                if let Some(kind) = detected_kind {
                    path.push(format!("{kind:?}"));
                }
                path.push("snapshots".into());
                path.push(overflow.expect("checked overflow key"));
                return Err(LockfileError::ResolutionRequired {
                    request: None,
                    path,
                    message: format!(
                        "duplicate snapshot recovery exceeds its {max_alternatives}-combination work budget"
                    ),
                });
            }
            Err(error) => return Err(error.into()),
        };
        verify_importer_keys(part, &parsed.value)?;
        let (kind, hints) = document_kind(
            &mut parsed.value,
            &documents,
            patch_policy,
            SourceRole::Current,
        )?;
        crate::model::schema::check_document_declarations(kind, &parsed.value)?;
        for (key, values) in parsed.alternatives {
            for value in &values {
                let mut issues = Vec::new();
                crate::model::schema::check_snapshot_transitive_peers(
                    kind,
                    &key,
                    value,
                    &mut issues,
                );
                if !issues.is_empty() {
                    return Err(LockfileError::InvalidGraph(issues));
                }
            }
            alternative(kind, key, values);
        }
        let document = Arc::new(Value::Object(parsed.value));
        if crate::model::schema::is_v13(&document) {
            sources.push(Arc::new(Source::recovered_v13(
                text,
                &normalized,
                range,
                kind,
                document.clone(),
                hints,
            )));
        }
        documents.insert(kind, document);
    }
    if documents.is_empty() {
        return Err(LockfileError::InvalidDocument("empty lockfile".into()));
    }
    Ok((documents, sources))
}

// PassThrough forwards integer-equivalent keys such as 0xB and 11 separately.
fn verify_importer_keys(part: &str, document: &Map<String, Value>) -> Result<(), LockfileError> {
    let Some(importers) = document.get("importers").and_then(Value::as_object) else {
        return Ok(());
    };
    if importers
        .keys()
        .filter(|name| name.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-')))
        .nth(1)
        .is_none()
    {
        return Ok(());
    }
    #[derive(Deserialize)]
    struct ImporterKeys {
        importers: BTreeMap<String, de::IgnoredAny>,
    }
    let mut opts = document_options(part)?;
    opts.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::FirstWins;
    let unique: ImporterKeys = serde_saphyr::from_str_with_options(part, opts)?;
    if unique.importers.len() != importers.len() {
        return Err(LockfileError::InvalidDocument(
            "duplicate importer path".into(),
        ));
    }
    Ok(())
}

#[derive(Default)]
struct RecoveredMap {
    value: Map<String, Value>,
    alternatives: BTreeMap<String, Vec<Value>>,
}

struct RecoveredDocumentSeed<'a> {
    max_alternatives: usize,
    overflow: &'a mut Option<String>,
    detected_kind: &'a mut Option<DocumentKind>,
}

impl<'de> DeserializeSeed<'de> for RecoveredDocumentSeed<'_> {
    type Value = RecoveredMap;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for RecoveredDocumentSeed<'_> {
    type Value = RecoveredMap;
    // patchcov: coverage ignore reason="serde-saphyr deserialize_map rejects non-maps directly without calling Visitor::expecting"
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a lockfile mapping")
    }
    // patchcov: coverage end
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut result = RecoveredMap::default();
        while let Some(TextKey(key)) = map.next_key::<TextKey>()? {
            if result.value.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate mapping key: {key}")));
            }
            let value = match key.as_str() {
                "snapshots" => {
                    let s = map.next_value_seed(SnapshotsSeed {
                        max_alternatives: self.max_alternatives,
                        overflow: self.overflow,
                    })?;
                    result.alternatives = s.alternatives;
                    Value::Object(s.value)
                }
                "importers" => {
                    let v = Value::Object(map.next_value::<ImporterEntries>()?.0);
                    let env = v.get(".").is_some_and(|r| {
                        r.get("configDependencies").is_some()
                            || r.get("packageManagerDependencies").is_some()
                    });
                    *self.detected_kind = Some(if env {
                        DocumentKind::Environment
                    } else {
                        DocumentKind::Project
                    });
                    v
                }
                _ => map.next_value::<StrictValue>()?.0,
            };
            result.value.insert(key, value);
        }
        Ok(result)
    }
}

struct SnapshotsSeed<'a> {
    max_alternatives: usize,
    overflow: &'a mut Option<String>,
}

impl<'de> DeserializeSeed<'de> for SnapshotsSeed<'_> {
    type Value = RecoveredMap;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for SnapshotsSeed<'_> {
    type Value = RecoveredMap;
    // patchcov: coverage ignore reason="serde-saphyr deserialize_map rejects non-maps directly without calling Visitor::expecting"
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a snapshot mapping")
    }
    // patchcov: coverage end
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut result = RecoveredMap::default();
        while let Some(TextKey(key)) = map.next_key::<TextKey>()? {
            let value = map.next_value::<StrictValue>()?.0;
            if let Some(first) = result.value.get(&key) {
                if first != &value {
                    let values = result
                        .alternatives
                        .entry(key.clone())
                        .or_insert_with(|| vec![first.clone()]);
                    if !values.contains(&value) {
                        if values.len() >= self.max_alternatives {
                            *self.overflow = Some(key);
                            return Err(de::Error::custom(
                                "duplicate snapshot work budget exceeded",
                            ));
                        }
                        values.push(value);
                    }
                }
            } else {
                result.value.insert(key, value);
            }
        }
        Ok(result)
    }
}

struct StrictValue(Value);
impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StrictValue;
            // patchcov: coverage ignore reason="the visitor implements every node type emitted by serde-saphyr deserialize_any"
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a strict value")
            }
            // patchcov: coverage end
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::Null))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| StrictValue(Value::Number(n)))
                    .ok_or_else(|| de::Error::custom("non-finite number"))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(StrictValue(v.into()))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let mut out = Vec::new();
                while let Some(v) = seq.next_element::<StrictValue>()? {
                    out.push(v.0);
                }
                Ok(StrictValue(Value::Array(out)))
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut out = Map::new();
                while let Some(TextKey(key)) = map.next_key::<TextKey>()? {
                    if out.contains_key(&key) {
                        return Err(de::Error::custom(format!("duplicate mapping key: {key}")));
                    }
                    out.insert(key, map.next_value::<StrictValue>()?.0);
                }
                Ok(StrictValue(Value::Object(out)))
            }
        }
        d.deserialize_any(V)
    }
}

struct ImporterEntries(Map<String, Value>);
impl<'de> Deserialize<'de> for ImporterEntries {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ImporterEntries;
            // patchcov: coverage ignore reason="serde-saphyr deserialize_map rejects non-maps directly without calling Visitor::expecting"
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("importers")
            }
            // patchcov: coverage end
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut entries = Map::new();
                while let Some(path) = map.next_key::<String>()? {
                    if entries.contains_key(&path) {
                        return Err(de::Error::custom(format!(
                            "duplicate importer path: {path}"
                        )));
                    }
                    entries.insert(path, map.next_value::<StrictValue>()?.0);
                }
                Ok(ImporterEntries(entries))
            }
        }
        d.deserialize_map(V)
    }
}

struct TextKey(String);
impl<'de> Deserialize<'de> for TextKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = TextKey;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string key")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(TextKey(v.into()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(TextKey(v))
            }
        }
        d.deserialize_any(V)
    }
}
