//! Compare serialized YAML with the intended graph. The v9 verifier can
//! compare as it reads. Compact v13 references require a whole-document pass.
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    fmt,
};

use serde::{
    Deserialize,
    de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
};

use crate::{LockfileError, Value};

pub(crate) fn verify_document(
    text: &str,
    expected: &Value,
    kind: crate::DocumentKind,
    bindings: &super::v13::Bindings,
    patch_policy: crate::model::patch::RangePolicy,
) -> Result<(), LockfileError> {
    #[cfg(feature = "bench-profile")]
    let _span = crate::profile::span("verify_yaml");
    if crate::model::schema::is_v13(expected) {
        // Rebuild the peer-qualified graph from the emitted selectors. Raw
        // wire equality cannot detect a missing or ambiguous "with".
        let decoded = super::source::Source::parse(
            text.to_string(),
            patch_policy,
            super::source::SourceRole::Current,
        )?;
        return if decoded.documents.len() == 1
            && bindings.matches(kind, expected, &decoded)
            && decoded.documents.values().any(|actual| {
                actual.as_ref() == expected
                    && crate::model::schema::same_override_order(actual, expected)
            }) {
            Ok(())
        } else {
            Err(LockfileError::OutputMismatch)
        };
    }
    verify(text, expected)
}

pub(crate) fn verify(text: &str, expected: &Value) -> Result<(), LockfileError> {
    // Multi-document output prefixes each document with its own marker.
    // Keep the original text for YAML features the streaming reader defers.
    let body = text.strip_prefix("---\n").unwrap_or(text);
    if let Some(result) = super::fast::verify(body, expected) {
        return result;
    }
    let opts =
        super::document::document_options(text).map_err(|_| LockfileError::OutputMismatch)?;
    serde_saphyr::with_deserializer_from_str_with_options(text, opts, |de| {
        Expected {
            value: expected,
            kind: ExpectedKind::Root,
        }
        .deserialize(de)
    })
    .map_err(|_| LockfileError::OutputMismatch)
}

#[derive(Deserialize)]
struct Key<'a>(#[serde(borrow)] Cow<'a, str>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ExpectedKind {
    Root,
    LockfileVersion,
    Overrides,
    Value,
}

impl ExpectedKind {
    #[inline]
    pub(super) fn child(self, key: &str) -> Self {
        if self == Self::Root {
            match key {
                "lockfileVersion" => Self::LockfileVersion,
                "overrides" => Self::Overrides,
                _ => Self::Value,
            }
        } else {
            Self::Value
        }
    }
}

pub(super) struct OverrideOrder<'a>(BTreeMap<&'a str, BTreeMap<&'a str, VecDeque<&'a str>>>);

impl<'a> OverrideOrder<'a> {
    pub(super) fn build(expected: &'a serde_json::Map<String, Value>) -> Self {
        let mut order: BTreeMap<&'a str, BTreeMap<&'a str, VecDeque<&'a str>>> = BTreeMap::new();
        for key in expected.keys() {
            let (name, parent) = crate::model::schema::override_scope(key);
            order
                .entry(name)
                .or_default()
                .entry(parent.unwrap_or(""))
                .or_default()
                .push_back(key.as_str());
        }
        Self(order)
    }

    pub(super) fn accept(&mut self, key: &str) -> bool {
        let (name, parent) = crate::model::schema::override_scope(key);
        self.0
            .get_mut(name)
            .and_then(|parents| parents.get_mut(parent.unwrap_or("")))
            .and_then(VecDeque::pop_front)
            == Some(key)
    }
}

struct Expected<'a> {
    value: &'a Value,
    kind: ExpectedKind,
}
impl Expected<'_> {
    fn check<E: de::Error>(&self, equal: bool) -> Result<(), E> {
        if equal {
            Ok(())
        } else {
            Err(E::custom("serialized lockfile differs from its data"))
        }
    }
}
impl<'de> DeserializeSeed<'de> for Expected<'_> {
    type Value = ();
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Expected<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("the original lockfile value")
    }
    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.check(self.value.is_null())
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<(), E> {
        self.check(self.value.as_bool() == Some(v))
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
        self.check(self.value.as_str() == Some(v))
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<(), E> {
        self.check(
            (self.kind == ExpectedKind::LockfileVersion && v == 9) || self.value == &Value::from(v),
        )
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<(), E> {
        self.check(
            (self.kind == ExpectedKind::LockfileVersion && v == 9) || self.value == &Value::from(v),
        )
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<(), E> {
        self.check(
            (self.kind == ExpectedKind::LockfileVersion && v == 9.0)
                || serde_json::Number::from_f64(v).is_some_and(|n| self.value == &Value::Number(n)),
        )
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let expected = self
            .value
            .as_array()
            .ok_or_else(|| de::Error::custom("expected a different value"))?;
        for value in expected {
            if seq
                .next_element_seed(Expected {
                    value,
                    kind: ExpectedKind::Value,
                })?
                .is_none()
            {
                return Err(de::Error::custom("missing sequence element"));
            }
        }
        self.check(seq.next_element::<IgnoredAny>()?.is_none())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let expected = self
            .value
            .as_object()
            .ok_or_else(|| de::Error::custom("expected a different value"))?;
        let mut count = 0;
        let mut override_order =
            (self.kind == ExpectedKind::Overrides).then(|| OverrideOrder::build(expected));
        while let Some(Key(key)) = map.next_key()? {
            let key = key.as_ref();
            if let Some(order) = &mut override_order {
                self.check(order.accept(key))?;
            }
            let value = expected
                .get(key)
                .ok_or_else(|| de::Error::custom("unexpected mapping key"))?;
            map.next_value_seed(Expected {
                value,
                kind: self.kind.child(key),
            })?;
            count += 1;
        }
        self.check(count == expected.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn non_finite_yaml_floats_never_match_null() {
        let expected = json!({"lockfileVersion": "9.0", "extra": null});
        for scalar in [".nan", ".NaN", ".inf", "+.inf", "-.inf"] {
            let yaml = format!("lockfileVersion: '9.0'\nextra: {scalar}\n");
            assert!(
                matches!(verify(&yaml, &expected), Err(LockfileError::OutputMismatch)),
                "unexpectedly accepted {scalar} as null"
            );
        }
    }
}
