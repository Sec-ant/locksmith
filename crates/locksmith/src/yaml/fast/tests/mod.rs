use super::*;
use proptest::prelude::*;
use serde_json::json;

#[test]
fn fast_path_handles_standard_pnpm_lockfiles() {
    let sample = include_str!("../../../../../../examples/converge/before/pnpm-lock.yaml");
    let text = Arc::new(sample.to_owned());
    let (fast_map, _) = parse_document(&text, 0..text.len()).expect("fast path parses sample");
    let opts = super::super::document::options(sample.len());
    let slow: Map<String, Value> = serde_saphyr::from_str_with_options(sample, opts).unwrap();
    assert_eq!(fast_map, slow);
    assert!(verify(sample, &Value::Object(fast_map)).unwrap().is_ok());
}

#[test]
fn quoted_values_preserve_unicode_around_successive_escapes() {
    let yaml = r#"ordinary: '猫/é'
single: '猫''é''終'
double: "猫\né\\終\""
"#;
    let expected = json!({"ordinary": "猫/é", "single": "猫'é'終", "double": "猫\né\\終\""});
    let text = Arc::new(yaml.to_owned());
    let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
    assert_eq!(Value::Object(fast), expected);
    assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
}

#[test]
fn unescaped_quoted_keys_at_the_yaml_limit_borrow_their_source() {
    // The YAML simple-key limit counts the two quotes and ends at the colon.
    let name = "k".repeat(1022);
    let value = "v".repeat(2048);
    for quote in ['\'', '"'] {
        let line = format!("{quote}{name}{quote}: {value}");
        let (key, tail) = split_block_key(&line).expect("valid ASCII simple key");
        let Cow::Borrowed(key) = key else {
            panic!("unescaped key was copied");
        };
        assert!(std::ptr::eq(key, &line[1..1 + name.len()]));
        assert_eq!(tail.strip_prefix(' '), Some(value.as_str()));
    }
}

#[test]
fn fast_path_normalizes_block_sequence_items() {
    let yaml = "os:\n  - linux # supported platform\n  - darwin   \n  - 'win#32' # comment\n  - \"a # b\"  \n  - foo#bar\n";
    let expected = json!({"os": ["linux", "darwin", "win#32", "a # b", "foo#bar"]});
    let text = Arc::new(yaml.to_owned());
    let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
    let slow: Value =
        serde_saphyr::from_str_with_options(yaml, super::super::document::options(yaml.len()))
            .unwrap();
    assert_eq!(Value::Object(fast), expected);
    assert_eq!(slow, expected);
    assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
}

#[test]
fn fast_path_checks_content_after_document_end() {
    let expected = json!({"lockfileVersion": "9.0"});
    let yaml = "lockfileVersion: '9.0'\n...\n\n # trailing comment\n\t# another\n";
    let text = Arc::new(yaml.to_owned());
    let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
    assert_eq!(Value::Object(fast), expected);
    assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
    let yaml = "lockfileVersion: '9.0'\n...\n# comment\nlockfileVersion: '9.0'\n";
    let text = Arc::new(yaml.to_owned());
    assert!(parse_document(&text, 0..text.len()).is_none());
    assert!(verify(yaml, &expected).is_none());
    assert!(super::super::verify::verify(yaml, &expected).is_err());
}

#[test]
fn fast_verifier_defers_unsupported_value_syntax() {
    for (yaml, expected) in [
        ("marker:\n  hello\n", json!({"marker": "hello"})),
        (
            "extra: ['name': value]\n",
            json!({"extra": [{"name": "value"}]}),
        ),
        (
            "extra: [\"name\" : value]\n",
            json!({"extra": [{"name": "value"}]}),
        ),
    ] {
        assert!(verify(yaml, &expected).is_none());
        assert!(super::super::verify::verify(yaml, &expected).is_ok());
    }
    assert!(matches!(
        verify("extra: ['name']\n", &json!({"extra": ["name"]})),
        Some(Ok(()))
    ));
    assert!(matches!(
        verify(
            "marker:\n  key: value\n",
            &json!({"marker": {"key": "value"}})
        ),
        Some(Ok(()))
    ));
}

#[test]
fn fast_path_defers_raw_nonprintable_characters() {
    for ch in ['\u{1}', '\u{7f}', '\u{9f}', '\u{fffe}', '\u{ffff}'] {
        let yaml = format!("extra: a{ch}b\n");
        let text = Arc::new(yaml.clone());
        assert!(parse_document(&text, 0..text.len()).is_none());
        assert!(verify(&yaml, &json!({"extra": format!("a{ch}b")})).is_none());
    }
    let yaml = "extra: \"a\\bb\"\n";
    let expected = json!({"extra": "a\u{8}b"});
    let text = Arc::new(yaml.to_owned());
    let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
    assert_eq!(Value::Object(fast), expected);
    assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
}

#[test]
fn fast_parser_defers_interior_bom_and_terminal_plain_colons() {
    for (suffix, extra) in [
        ("\u{feff}extra: value\n", json!({"\u{feff}extra": "value"})),
        ("extra: value:\n", json!({"extra": "value:"})),
        ("extra:\n  - value:\n", json!({"extra": ["value:"]})),
    ] {
        let yaml = format!("lockfileVersion: '9.0'\n{suffix}");
        let mut expected = extra;
        expected["lockfileVersion"] = json!("9.0");
        let text = Arc::new(yaml.clone());
        assert!(parse_document(&text, 0..text.len()).is_none());
        assert!(verify(&yaml, &expected).is_none());
        // A terminal colon in a sequence can denote a mapping; it must not be
        // silently treated as part of a string.
        assert!(super::super::verify::verify(&yaml, &expected).is_err());
    }
    for (yaml, expected) in [
        ("extra: value:part\n", json!({"extra": "value:part"})),
        ("extra: 'value:'\n", json!({"extra": "value:"})),
    ] {
        let text = Arc::new(yaml.to_owned());
        let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
        assert_eq!(Value::Object(fast), expected);
        assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
    }
}

#[test]
fn flow_keys_do_not_treat_block_sequence_indicators_as_plain_text() {
    let yaml = "lockfileVersion: '9.0'\nextra: { - foo: bar }\n";
    let expected = json!({"lockfileVersion": "9.0", "extra": {"- foo": "bar"}});
    let text = Arc::new(yaml.to_owned());
    assert!(parse_document(&text, 0..text.len()).is_none());
    assert!(verify(yaml, &expected).is_none());
    assert!(super::super::verify::verify(yaml, &expected).is_err());

    let yaml = "lockfileVersion: '9.0'\nextra: { -foo: bar, '- foo': quoted }\n";
    let expected = json!({"lockfileVersion": "9.0", "extra": {"-foo": "bar", "- foo": "quoted"}});
    let text = Arc::new(yaml.to_owned());
    let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
    let slow: Value =
        serde_saphyr::from_str_with_options(yaml, super::super::document::options(yaml.len()))
            .unwrap();
    assert_eq!(Value::Object(fast), expected);
    assert_eq!(slow, expected);
    assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
}

#[test]
fn verifier_folds_multiline_root_flow_scalars_via_the_general_parser() {
    let expected = json!({"extra": "hello world"});
    let yaml = "{extra: hello\n  world}\n";
    assert!(verify(yaml, &expected).is_none());
    assert!(super::super::verify::verify(yaml, &expected).is_ok());
    let single_line = "{extra: hello world}\n# trailing comment\n";
    assert!(matches!(verify(single_line, &expected), Some(Ok(()))));
    assert!(matches!(
        verify(single_line, &json!({"extra": "different"})),
        Some(Err(LockfileError::OutputMismatch))
    ));
}

#[test]
fn verifier_defers_incomplete_block_flow_values_before_reporting_mismatch() {
    for (yaml, expected) in [
        ("extra: [hello\nworld]\n", json!({"extra": ["hello world"]})),
        (
            "extra: {name: hello\nworld}\n",
            json!({"extra": {"name": "hello world"}}),
        ),
        (
            "extra:\n  [hello\nworld]\n",
            json!({"extra": ["hello world"]}),
        ),
        (
            "extra: [[hello]\n, [world]]\n",
            json!({"extra": [["hello"], ["world"]]}),
        ),
        (
            "extra:\n  - [hello\n  world]\n",
            json!({"extra": [["hello world"]]}),
        ),
    ] {
        let slow: Value =
            serde_saphyr::from_str_with_options(yaml, super::super::document::options(yaml.len()))
                .unwrap();
        assert_eq!(slow, expected, "{yaml:?}");
        assert!(verify(yaml, &expected).is_none(), "{yaml:?}");
        assert!(
            super::super::verify::verify(yaml, &expected).is_ok(),
            "{yaml:?}"
        );
    }
    let yaml = "extra: [hello world] # retained comment\n";
    let expected = json!({"extra": ["hello world"]});
    assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
    assert!(matches!(
        verify(yaml, &json!({"extra": ["different"]})),
        Some(Err(LockfileError::OutputMismatch))
    ));
}

#[test]
fn verifier_uses_the_explicit_yaml_boolean_schema() {
    let expected = json!({"extra": true});
    let yaml = "%YAML 1.1\n---\nextra: on\n";
    assert!(verify(yaml, &expected).is_none());
    assert!(super::super::verify::verify(yaml, &expected).is_ok());
    let expected = json!({"extra": "on"});
    for yaml in ["extra: on\n", "%YAML 1.2\n---\nextra: on\n"] {
        assert!(super::super::verify::verify(yaml, &expected).is_ok());
    }
    let invalid = "%TAG !custom! tag:example.org,2026:\n---\nextra: on\n";
    assert!(matches!(
        super::super::verify::verify(invalid, &expected),
        Err(LockfileError::OutputMismatch)
    ));
}

#[test]
fn signed_nan_is_not_a_plain_string() {
    for scalar in ["+.nan", "-.nan", "+.NaN", "-.NaN", "+.NAN", "-.NAN"] {
        let yaml = format!("extra: {scalar}\n");
        let expected = json!({"extra": scalar});
        let text = Arc::new(yaml.clone());
        assert!(parse_document(&text, 0..text.len()).is_none());
        assert!(verify(&yaml, &expected).is_none());
        assert!(super::super::verify::verify(&yaml, &expected).is_err());
        let quoted = format!("extra: '{scalar}'\n");
        let text = Arc::new(quoted.clone());
        let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
        assert_eq!(Value::Object(fast), expected);
        assert!(matches!(verify(&quoted, &expected), Some(Ok(()))));
    }
}

#[test]
fn fast_verifier_distinguishes_root_keys_from_sequences() {
    let yaml = "-custom: true\n";
    let expected = json!({"-custom": true});
    let text = Arc::new(yaml.to_owned());
    let (fast, _) = parse_document(&text, 0..text.len()).unwrap();
    assert_eq!(Value::Object(fast), expected);
    assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
    assert!(matches!(
        verify("- custom\n", &expected),
        Some(Err(LockfileError::OutputMismatch))
    ));
}

#[test]
fn supported_inline_and_block_forms_match_yaml_values() {
    for (yaml, expected) in [
        (
            r#"{extra: {missing: , names: [one, two,], path: "a\/b\f", controls: "\r\t",},} # trailing comment"#,
            json!({"extra": {"missing": null, "names": ["one", "two"], "path": "a/b\u{c}", "controls": "\r\t"}}),
        ),
        (
            "missing:\nextra:\n  [one, two]\n",
            json!({"missing": null, "extra": ["one", "two"]}),
        ),
        ("extra:\n- false\n- two\n", json!({"extra": [false, "two"]})),
        (
            "quoted: [\"a\tb\", 'a\tb']\n",
            json!({"quoted": ["a\tb", "a\tb"]}),
        ),
        (
            "importers:\n  packages/demo app: {}\nrevisions: [repo.git#main, repo.git#release]\n",
            json!({"importers":{"packages/demo app":{}}, "revisions":["repo.git#main", "repo.git#release"]}),
        ),
    ] {
        let slow: Value =
            serde_saphyr::from_str_with_options(yaml, super::super::document::options(yaml.len()))
                .unwrap();
        assert_eq!(slow, expected);
        if !yaml.starts_with('{') {
            let text = Arc::new(yaml.to_owned());
            let (map, _) = parse_document(&text, 0..text.len()).unwrap();
            assert_eq!(Value::Object(map), expected);
        }
        assert!(matches!(verify(yaml, &expected), Some(Ok(()))));
    }
}

#[test]
fn valid_yaml_outside_fast_subset_uses_the_same_values() {
    let docs = [
        "extra: \"line\n  break\"\n",
        "extra: 'line\n  break'\n",
        "extra: {&name key: value}\n",
        "extra:   a\tb\n",
        "extra: [\tword]\n",
        "extra: [one, two\n  ]\n",
        "extra:\n  - # comment\n    name: value\n",
        "extra:\n  - name:\n      value\n",
        "extra: [key: value]\n",
        "extra: {key # comment\n  : value}\n",
        "extra: {key\t: value}\n",
        "extra:\n  [one,\n   two]\n",
        "extra:\n  - name: value\n",
        "extra:\n  - 'name': value\n",
        "importers:\n    .: {}\n",
    ];
    for yaml in docs {
        let slow: Value =
            serde_saphyr::from_str_with_options(yaml, super::super::document::options(yaml.len()))
                .unwrap_or_else(|e| panic!("valid fixture {yaml:?}: {e}"));
        let text = Arc::new(yaml.to_owned());
        assert!(parse_document(&text, 0..text.len()).is_none(), "{yaml:?}");
        assert!(
            super::super::verify::verify(yaml, &slow).is_ok(),
            "{yaml:?}"
        );
    }
}

#[test]
fn malformed_yaml_never_produces_a_verified_document() {
    let yaml = "extra: [one,, two]\n";
    let text = Arc::new(yaml.to_owned());
    assert!(parse_document(&text, 0..text.len()).is_none());
    assert!(super::super::verify::verify(yaml, &json!({"extra": ["one", "two"]})).is_err());

    for yaml in [
        "extra: 'unterminated\n",
        "extra: \"unterminated\n",
        "extra: ['one' unexpected]\n",
        "{extra: 'value'} unexpected\n",
        "extra: {'key' unexpected}\n",
        "extra:\n\tvalue\n",
        "extra:\n  - one\n    - two\n",
        "extra: one\n  other: two\n",
        "extra:\n    name: value\n  other: two\n",
        "extra: {key # comment}\n",
        "extra: first\nextra: second\n",
    ] {
        let text = Arc::new(yaml.to_owned());
        assert!(parse_document(&text, 0..text.len()).is_none(), "{yaml:?}");
        assert!(
            super::super::verify::verify(yaml, &json!({"extra": "value"})).is_err(),
            "{yaml:?}"
        );
    }
}

#[test]
fn scanner_preserves_duplicate_key_ranges_and_crlf_bytes() {
    let yaml = "# prefix\r\n  package@1.0.0: {}\r\n  package@1.0.0: {optional: true}\r\n";
    let ranges = block_ranges(yaml, 1).unwrap();
    let slices: Vec<_> = ranges
        .iter()
        .map(|(name, range)| (name.as_str(), &yaml[range.clone()]))
        .collect();
    assert_eq!(
        slices,
        [
            ("package@1.0.0", "  package@1.0.0: {}\r\n"),
            ("package@1.0.0", "  package@1.0.0: {optional: true}\r\n")
        ]
    );
    for (yaml, level) in [
        ("extra: value\n...\n# suffix\n", 0),
        ("extra:\n  &anchor\n    name: value\n", 0),
        ("extra: value\n", 1),
    ] {
        // Only blocks at the requested indentation can be edited as standalone ranges.
        assert!(block_ranges(yaml, level).is_none());
    }
}

#[test]
fn long_unicode_keys_and_deep_nesting_use_general_yaml_parser() {
    // A simple key is limited by character count, not UTF-8 byte count.
    let key = "雪".repeat(400);
    let expected = json!({key.clone(): "value"});
    for yaml in [
        format!("\"{key}\": value\n"),
        format!("extra: {{{key}: value}}\n"),
    ] {
        let text = Arc::new(yaml.clone());
        let slow: Value =
            serde_saphyr::from_str_with_options(&yaml, super::super::document::options(yaml.len()))
                .unwrap();
        assert!(parse_document(&text, 0..text.len()).is_none());
        let value = if yaml.starts_with("extra:") {
            &slow["extra"]
        } else {
            &slow
        };
        assert_eq!(value, &expected);
        assert!(super::super::verify::verify(&yaml, &slow).is_ok());
    }

    for depth in [2, 40] {
        let mut block = String::new();
        let mut value = json!("leaf");
        for i in 0..depth {
            block.push_str(&format!(
                "{}key:{}\n",
                " ".repeat(i * 2),
                if i + 1 == depth { " leaf" } else { "" }
            ));
            value = json!({"key": value});
        }
        let flow = format!(
            "extra: {}leaf{}\n",
            "{key: ".repeat(depth),
            "}".repeat(depth)
        );
        let indented_flow = format!(
            "extra:\n  {}leaf{}\n",
            "{key: ".repeat(depth),
            "}".repeat(depth)
        );
        for (yaml, expected) in [
            (block, value.clone()),
            (flow, json!({"extra": value})),
            (indented_flow, json!({"extra": value})),
        ] {
            let slow: Value = serde_saphyr::from_str_with_options(
                &yaml,
                super::super::document::options(yaml.len()),
            )
            .unwrap();
            assert_eq!(slow, expected);
            let text = Arc::new(yaml.clone());
            let fast = parse_document(&text, 0..text.len());
            if depth == 2 {
                assert_eq!(Value::Object(fast.unwrap().0), expected);
                assert!(matches!(verify(&yaml, &expected), Some(Ok(()))));
            } else {
                assert!(fast.is_none());
                assert!(verify(&yaml, &expected).is_none());
            }
            assert!(super::super::verify::verify(&yaml, &expected).is_ok());
        }
    }
}

#[test]
fn verifier_defers_explicit_document_prefix_and_indented_root() {
    let expected = json!({"extra": "value"});
    for yaml in [
        "---\nextra: value\n",
        "# document header\n--- # explicit start\nextra: value\n",
        "  extra: value\n",
    ] {
        assert!(verify(yaml, &expected).is_none());
        assert!(super::super::verify::verify(yaml, &expected).is_ok());
    }
    // A document indicator needs a separator; otherwise it is part of the key.
    assert!(matches!(
        verify("---custom: true\n", &json!({"---custom": true})),
        Some(Ok(()))
    ));
    assert!(
        verify(
            "extra:\n    name: value\n  misplaced: two\n",
            &json!({"extra": {"name": "value"}})
        )
        .is_none()
    );
}

#[test]
fn verifier_rejects_duplicate_fields_and_order_dependent_overrides() {
    let expected = json!({"extra": "value"});
    assert!(matches!(
        verify("extra: value\nextra: value\n", &expected),
        Some(Err(LockfileError::OutputMismatch))
    ));
    let expected = json!({"overrides": {"foo@^1": "1.5.0", "foo": "2.0.0"}});
    // The order of rules for one dependency determines which rule wins.
    assert!(matches!(
        verify("overrides:\n  foo: 2.0.0\n  foo@^1: 1.5.0\n", &expected),
        Some(Err(LockfileError::OutputMismatch))
    ));
    // Explicit document start uses the general verifier, which must enforce the same order.
    assert!(
        super::super::verify::verify("--- {overrides: {foo: 2.0.0, foo@^1: 1.5.0}}\n", &expected)
            .is_err()
    );
}

fn pnpm_key() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-z][a-z0-9_.-]{0,10}",
        "@[a-z]{1,6}/[a-z]{1,6}@[0-9]\\.[0-9]\\.[0-9]",
        "[a-z]{1,6}@[0-9]\\.[0-9]\\.[0-9]\\([a-z]{1,5}@[0-9]\\.[0-9]\\.[0-9]\\)",
        "[a-zA-Z0-9_@./-]{1,12}",
    ]
}

fn pnpm_scalar() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("true".into()),
        Just("false".into()),
        Just("null".into()),
        Just("~".into()),
        (0u64..10_000).prop_map(|n| n.to_string()),
        (-1000i64..-1).prop_map(|n| n.to_string()),
        "[a-zA-Z][a-zA-Z0-9._/@+-]{0,12}",
        "'((\\^|~|>=)?[0-9]\\.[0-9]\\.[0-9]|sha512-[a-zA-Z0-9+/=]{8}|a''b|true|0x10)'",
        "\"[a-zA-Z0-9 /._-]{0,10}\"",
    ]
}

/// Generates documents strictly inside pnpm's lockfile YAML subset.
fn pnpm_subset_doc() -> impl Strategy<Value = String> {
    (
        any::<bool>(),
        prop::collection::btree_map("[a-z]{1,6}", pnpm_scalar(), 0..4),
        prop::collection::btree_map(
            pnpm_key(),
            (
                0..3,
                prop::collection::btree_map("[a-z]{1,5}", pnpm_scalar(), 0..3),
            ),
            0..4,
        ),
        prop::collection::vec("[a-z]{1,6}", 1..4),
        prop::collection::btree_map("[a-z]{1,5}", pnpm_scalar(), 0..3),
    )
        .prop_map(|(auto_peers, overrides, pkgs, os_list, flow_res)| {
            let mut out = String::from("lockfileVersion: '9.0'\n\nsettings:\n");
            out.push_str(&format!("  autoInstallPeers: {auto_peers}\n"));
            out.push_str("  excludeLinksFromLockfile: false\n\n");
            if !overrides.is_empty() {
                out.push_str("overrides:\n");
                for (k, v) in &overrides {
                    let k = super::super::format::scalar(k);
                    out.push_str(&format!("  {k}: {v}\n"));
                }
                out.push('\n');
            }
            out.push_str("importers:\n  .:\n    dependencies:\n");
            out.push_str("      app:\n        specifier: ^1.0.0\n        version: 1.0.0\n\n");
            out.push_str("packages:\n");
            if pkgs.is_empty() {
                out.push_str("  a@1.0.0:\n    resolution: {integrity: sha512-abc}\n");
            } else {
                for (k, (style, deps)) in &pkgs {
                    let k = match style {
                        0 => super::super::format::scalar(k),
                        1 => format!("'{k}'"),
                        _ => format!("\"{k}\""),
                    };
                    out.push_str(&format!("  {k}:\n"));
                    let res: Vec<_> = flow_res
                        .iter()
                        .map(|(rk, rv)| format!("{}: {rv}", super::super::format::scalar(rk)))
                        .collect();
                    out.push_str(&format!("    resolution: {{{}}}\n", res.join(", ")));
                    out.push_str(&format!("    os: [{}]\n", os_list.join(", ")));
                    if !deps.is_empty() {
                        out.push_str("    dependencies:\n");
                        for (dk, dv) in deps {
                            let dk = super::super::format::scalar(dk);
                            out.push_str(&format!("      {dk}: {dv}\n"));
                        }
                    }
                }
            }
            out.push_str("\nsnapshots:\n  a@1.0.0:\n    transitivePeerDependencies:\n");
            for item in &os_list {
                out.push_str(&format!("      - {item}\n"));
            }
            out
        })
}

fn adversarial_scalar() -> impl Strategy<Value = String> {
    prop_oneof![
        pnpm_scalar(),
        Just("yes".into()),
        Just("no".into()),
        Just("on".into()),
        Just("off".into()),
        Just(".nan".into()),
        Just(".inf".into()),
        Just("-.inf".into()),
        Just("0x10".into()),
        Just("0X10".into()),
        Just("0o17".into()),
        Just("0b101".into()),
        Just("007".into()),
        Just("-0.0".into()),
        Just("2024-01-02".into()),
        Just("1e5".into()),
        Just("1_000".into()),
        Just("{}".into()),
        Just("[]".into()),
        Just("{a: 1, b: [true, 'x']}".into()),
        Just("foo # comment".into()),
        Just("foo:bar".into()),
    ]
}

fn adversarial_doc() -> impl Strategy<Value = String> {
    prop::collection::btree_map("[a-z]{1,6}", adversarial_scalar(), 1..8).prop_map(|entries| {
        let mut out = String::from("lockfileVersion: '9.0'\n");
        for (k, v) in entries {
            out.push_str(&format!("{k}: {v}\n"));
        }
        out
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// 0%-bailout differential proof over pnpm's lockfile YAML subset:
    /// fast path MUST accept every generated document and agree with serde_saphyr.
    #[test]
    fn fast_path_zero_bailout_matches_serde_saphyr(yaml in pnpm_subset_doc()) {
        let text = Arc::new(yaml.clone());
        let (fast_map, _) = parse_document(&text, 0..text.len())
            .unwrap_or_else(|| panic!("unexpected bail-out on pnpm subset:\n{yaml}"));
        let opts = super::super::document::options(yaml.len());
        let slow: Map<String, Value> = serde_saphyr::from_str_with_options(&yaml, opts)
            .expect("serde_saphyr parses pnpm subset");
        prop_assert_eq!(&fast_map, &slow);
        prop_assert!(matches!(verify(&yaml, &Value::Object(fast_map)), Some(Ok(()))));
        prop_assert!(block_ranges(&yaml, 0).is_some());
    }

    /// Soundness over adversarial YAML: whenever fast path accepts, it MUST agree with serde_saphyr.
    #[test]
    fn fast_path_sound_on_adversarial_yaml(yaml in adversarial_doc(), mutate in any::<bool>()) {
        let text = Arc::new(yaml.clone());
        let opts = super::super::document::options(yaml.len());
        let slow: Result<Map<String, Value>, _> = serde_saphyr::from_str_with_options(&yaml, opts);
        if let Some((fast_map, _)) = parse_document(&text, 0..text.len()) {
            let slow_map = slow.as_ref().expect("fast path accepted YAML rejected by serde_saphyr");
            prop_assert_eq!(&fast_map, slow_map);
        }
        if let Ok(mut expected) = slow {
            if mutate {
                expected.insert("__mutated__".into(), Value::Bool(true));
            }
            let expected_val = Value::Object(expected);
            if let Some(res) = verify(&yaml, &expected_val) {
                prop_assert_eq!(res.is_ok(), !mutate);
            }
        }
    }
}
