//! Decode bounded duplicate snapshot alternatives before contextual resolution.
use std::{collections::BTreeMap, fmt, sync::Arc};

use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use serde_json::Map;

use super::document::{document_kind, document_options, document_ranges};
use crate::{DocumentKind, LockfileError, Value};

pub(crate) fn parse_with_alternatives(
    text: &str,
    max_alternatives: usize,
    mut alternative: impl FnMut(DocumentKind, String, Vec<Value>),
) -> Result<BTreeMap<DocumentKind, Arc<Value>>, LockfileError> {
    let normalized = if text.contains("\r\n") || text.starts_with('\u{feff}') {
        std::borrow::Cow::Owned(text.trim_start_matches('\u{feff}').replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    let mut documents = BTreeMap::new();
    for range in document_ranges(&normalized) {
        let part = &normalized[range];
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
        let kind = document_kind(&mut parsed.value, &documents)?;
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
        documents.insert(kind, Arc::new(Value::Object(parsed.value)));
    }
    if documents.is_empty() {
        return Err(LockfileError::InvalidDocument("empty lockfile".into()));
    }
    Ok(documents)
}

// PassThrough forwards integer-equivalent keys such as 0xB and 11 separately.
// Keep importer paths verbatim and let the YAML parser check the ambiguous spellings.
fn verify_importer_keys(part: &str, document: &Map<String, Value>) -> Result<(), LockfileError> {
    let Some(importers) = document.get("importers").and_then(Value::as_object) else {
        return Ok(());
    };
    let mut numeric = importers
        .keys()
        .filter(|name| name.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-')));
    if numeric.nth(1).is_none() {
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
struct RecoveredDocument {
    value: Map<String, Value>,
    alternatives: BTreeMap<String, Vec<Value>>,
}

struct RecoveredDocumentSeed<'a> {
    max_alternatives: usize,
    overflow: &'a mut Option<String>,
    detected_kind: &'a mut Option<DocumentKind>,
}

impl<'de> DeserializeSeed<'de> for RecoveredDocumentSeed<'_> {
    type Value = RecoveredDocument;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct Root<'a> {
            max_alternatives: usize,
            overflow: &'a mut Option<String>,
            detected_kind: &'a mut Option<DocumentKind>,
        }
        impl<'de> Visitor<'de> for Root<'_> {
            type Value = RecoveredDocument;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a lockfile mapping")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut result = RecoveredDocument::default();
                while let Some(TextKey(key)) = map.next_key::<TextKey>()? {
                    if result.value.contains_key(&key) {
                        return Err(de::Error::custom(format!("duplicate mapping key: {key}")));
                    }
                    let value = if key == "snapshots" {
                        let snapshots = map.next_value_seed(SnapshotsSeed {
                            max_alternatives: self.max_alternatives,
                            overflow: self.overflow,
                        })?;
                        result.alternatives = snapshots.alternatives;
                        Value::Object(snapshots.value)
                    } else if key == "importers" {
                        Value::Object(map.next_value::<ImporterEntries>()?.0)
                    } else {
                        map.next_value::<StrictValue>()?.0
                    };
                    if key == "importers" {
                        let environment = value.get(".").is_some_and(|root| {
                            root.get("configDependencies").is_some()
                                || root.get("packageManagerDependencies").is_some()
                        });
                        *self.detected_kind = Some(if environment {
                            DocumentKind::Environment
                        } else {
                            DocumentKind::Project
                        });
                    }
                    result.value.insert(key, value);
                }
                Ok(result)
            }
        }
        deserializer.deserialize_map(Root {
            max_alternatives: self.max_alternatives,
            overflow: self.overflow,
            detected_kind: self.detected_kind,
        })
    }
}

#[derive(Default)]
struct Snapshots {
    value: Map<String, Value>,
    alternatives: BTreeMap<String, Vec<Value>>,
}

struct SnapshotsSeed<'a> {
    max_alternatives: usize,
    overflow: &'a mut Option<String>,
}

impl<'de> DeserializeSeed<'de> for SnapshotsSeed<'_> {
    type Value = Snapshots;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct Entries<'a> {
            max_alternatives: usize,
            overflow: &'a mut Option<String>,
        }
        impl<'de> Visitor<'de> for Entries<'_> {
            type Value = Snapshots;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a snapshot mapping")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut result = Snapshots::default();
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
        deserializer.deserialize_map(Entries {
            max_alternatives: self.max_alternatives,
            overflow: self.overflow,
        })
    }
}

struct StrictValue(Value);
impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Strict;
        impl<'de> Visitor<'de> for Strict {
            type Value = StrictValue;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a value with unique mapping keys")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrictValue(Value::Null))
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
                serde_json::Number::from_f64(value)
                    .map(|value| StrictValue(Value::Number(value)))
                    .ok_or_else(|| de::Error::custom("non-finite number"))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(StrictValue(value.into()))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<StrictValue>()? {
                    values.push(value.0);
                }
                Ok(StrictValue(Value::Array(values)))
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut values = Map::new();
                while let Some(TextKey(key)) = map.next_key::<TextKey>()? {
                    if values.contains_key(&key) {
                        return Err(de::Error::custom(format!("duplicate mapping key: {key}")));
                    }
                    values.insert(key, map.next_value::<StrictValue>()?.0);
                }
                Ok(StrictValue(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(Strict)
    }
}

struct ImporterEntries(Map<String, Value>);

impl<'de> Deserialize<'de> for ImporterEntries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = ImporterEntries;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a mapping of workspace paths to importers")
            }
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
        deserializer.deserialize_map(Entries)
    }
}

struct TextKey(String);
impl<'de> Deserialize<'de> for TextKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Key;
        impl<'de> Visitor<'de> for Key {
            type Value = TextKey;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string mapping key for snapshot recovery")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(TextKey(value.into()))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(TextKey(value))
            }
        }
        deserializer.deserialize_any(Key)
    }
}
