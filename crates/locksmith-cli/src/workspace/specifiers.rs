//! pnpm 12.24 reads catalog/override specifiers as scalar text, not YAML numbers.
//! Keep the order and the original spelling before converting settings to JSON.
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, MapAccess, Visitor},
};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, fmt};

pub(super) struct WorkspaceSpecifiers(pub(super) Map<String, Value>);

impl<'de> Deserialize<'de> for WorkspaceSpecifiers {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(WorkspaceMap).map(Self)
    }
}

struct WorkspaceMap;
impl<'de> Visitor<'de> for WorkspaceMap {
    type Value = Map<String, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("workspace settings map")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut source: A) -> Result<Self::Value, A::Error> {
        let mut settings = Map::new();
        while let Some(key) = source.next_key::<String>()? {
            let value = match key.as_str() {
                "catalog" => source.next_value_seed(Section("entries"))?,
                "overrides" => source.next_value_seed(Section("rules"))?,
                "catalogs" => serde_json::to_value(
                    source.next_value::<Option<BTreeMap<String, BTreeMap<String, String>>>>()?,
                )
                .map_err(serde::de::Error::custom)?,
                _ => source.next_value()?,
            };
            settings.insert(key, value);
        }
        Ok(settings)
    }
}

struct Section(&'static str);
impl<'de> DeserializeSeed<'de> for Section {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for Section {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("package specifiers map")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut source: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(key) = source.next_key::<String>()? {
            // pnpm detects a mapping under the reserved key; a scalar here
            // still denotes a package with that literal name.
            let value = if key == self.0 {
                source.next_value::<SpecifierOrMap>()?.0
            } else {
                Value::String(source.next_value()?)
            };
            map.insert(key, value);
        }
        Ok(Value::Object(map))
    }
}

struct SpecifierOrMap(Value);
impl<'de> Deserialize<'de> for SpecifierOrMap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(SpecifierOrMapVisitor)
            .map(Self)
    }
}
struct SpecifierOrMapVisitor;
impl<'de> Visitor<'de> for SpecifierOrMapVisitor {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("package specifier or map")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut source: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some((key, value)) = source.next_entry::<String, String>()? {
            map.insert(key, Value::String(value));
        }
        Ok(Value::Object(map))
    }
    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.into()))
    }
    // The reserved key must be inspected dynamically; pnpm also converts
    // inferred scalar values here rather than interpreting them as a group.
    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::String(value.to_string()))
    }
    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::String(value.to_string()))
    }
    fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Value, E> {
        Ok(Value::String(Value::from(value).to_string()))
    }
    fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::String(value.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn specifiers_preserve_scalar_text_and_order() {
        let settings = serde_saphyr::from_str::<WorkspaceSpecifiers>(
            "packages: []\nautoInstallPeers: false\ncatalog: {entries: {z: 1.20, a: '1.20'}}\ncatalogs: {tools: {leaf: 1.20, other: '1.20'}}\noverrides: {rules: {z: 1.20, a: '1.20'}, unused: ignore}\n",
        ).unwrap().0;
        assert_eq!(
            settings["catalog"]["entries"],
            json!({"z":"1.20", "a":"1.20"})
        );
        assert_eq!(
            settings["overrides"]["rules"],
            json!({"z":"1.20", "a":"1.20"})
        );
        assert_eq!(
            settings["overrides"]["rules"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["z", "a"]
        );
        assert_eq!(
            settings["catalogs"]["tools"],
            json!({"leaf":"1.20", "other":"1.20"})
        );
        assert_eq!(settings["autoInstallPeers"], false);
        assert_eq!(settings["packages"], json!([]));
        assert_eq!(settings["overrides"]["unused"], "ignore");
        let flat = serde_saphyr::from_str::<WorkspaceSpecifiers>(
            "catalog: {leaf: 1.20, entries: '^2'}\noverrides: {leaf: 1.20, rules: '^2'}\n",
        )
        .unwrap()
        .0;
        assert_eq!(flat["catalog"], json!({"leaf":"1.20", "entries":"^2"}));
        assert_eq!(flat["overrides"], json!({"leaf":"1.20", "rules":"^2"}));
    }

    #[test]
    fn reserved_names_are_scalar_specifiers_when_not_a_map() {
        let visitor = SpecifierOrMapVisitor;
        // Exercise the scalar cases, independent of YAML parser integer sign
        // selection, matching the upstream reserved-key conversion policy.
        type Error = serde::de::value::Error;
        assert_eq!(visitor.visit_i64::<Error>(-2).unwrap(), "-2");
        assert_eq!(SpecifierOrMapVisitor.visit_u64::<Error>(2).unwrap(), "2");
        assert_eq!(
            SpecifierOrMapVisitor.visit_f64::<Error>(1.2).unwrap(),
            "1.2"
        );
        assert_eq!(
            SpecifierOrMapVisitor.visit_bool::<Error>(true).unwrap(),
            "true"
        );
        for (text, expected) in [
            ("[]", "workspace settings map"),
            (r#"{"catalog": []}"#, "package specifiers map"),
        ] {
            let error = serde_json::from_str::<WorkspaceSpecifiers>(text)
                .err()
                .unwrap();
            assert!(error.to_string().contains(expected), "{error}");
        }
        for text in [
            "catalog: {entries: [a]}",
            "overrides: {rules: null}",
            "overrides: [a]",
            "[a]",
        ] {
            assert!(
                serde_saphyr::from_str::<WorkspaceSpecifiers>(text).is_err(),
                "{text}"
            );
        }
    }
}
