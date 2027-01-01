//! A selector names one peer instance, even when many paths lead to the same base.
use super::{FormatOptions, Lockfile, Value, json, lock, roundtrip};

const HOSTS: [(&str, &str); 2] = [("one", "1.0.0"), ("two", "2.0.0")];

// Each project supplies a different base. Every layer binds that base and
// up to `width` earlier layers from the same project.
fn layers(count: usize, width: usize) -> Value {
    let mut doc = json!({"lockfileVersion":"13.0","settings":{"peersSuffixMaxLength":16}});
    for (id, base) in HOSTS {
        doc["projects"][id]["dependencies"]["base"] = base.into();
        doc["packages"][format!("base@{base}")] = json!({"integrity":format!("sha512-{id}")});
    }
    for i in 0..count {
        let name = format!("p{i:02}");
        let mut ranges = json!({"base":"*"});
        let mut peers = json!({});
        for j in i.saturating_sub(width)..i {
            let prior = format!("p{j:02}");
            ranges[&prior] = "*".into();
            peers[&prior] = json!({"version":"1.0.0"});
        }
        let snapshots = HOSTS.map(|(id, base)| {
            doc["projects"][id]["dependencies"][&name] = "1.0.0".into();
            peers["base"] = json!({"version":base});
            json!({"peerDependencies":peers})
        });
        doc["packages"][format!("{name}@1.0.0")] =
            json!({"integrity":"sha512-layer","peerDependencies":ranges,"snapshots":snapshots});
    }
    doc
}

fn canonical(doc: &Value) -> Value {
    let input = lock(doc.clone());
    let text = roundtrip(&input);
    let parsed = Lockfile::parse(&text).unwrap();
    // Peer roles are stored separately from the expanded documents.
    assert!(parsed.documents_equal(&input));
    assert_eq!(
        text,
        parsed
            .to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap()
    );
    serde_saphyr::from_str(&text).unwrap()
}

fn choose_top(doc: &mut Value, id: &str, peers: Value, selector: Value) {
    let top = &mut doc["packages"]["top@1.0.0"];
    if top.is_null() {
        *top = json!({"integrity":"sha512-top","snapshots":[]});
        for name in peers.as_object().unwrap().keys() {
            top["peerDependencies"][name] = "*".into();
        }
    }
    top["snapshots"]
        .as_array_mut()
        .unwrap()
        .push(json!({"peerDependencies":peers}));
    doc["projects"][id]["dependencies"]["top"] = json!({"specifier":"1.0.0","with":selector});
}

fn check_top_selectors(doc: &Value, minimum_explicit: usize) {
    let output = canonical(doc);
    let variants = output["packages"]["top@1.0.0"]["snapshots"]
        .as_array()
        .unwrap();
    let mut explicit = 0;
    for (id, project) in output["projects"].as_object().unwrap() {
        if let Some(selector) = project["dependencies"]["top"].get("with") {
            assert_eq!(
                selector, &doc["projects"][id]["dependencies"]["top"]["with"],
                "{id}"
            );
            // A successful round trip alone could be due to array order.
            // Count matches against the bindings actually written to YAML.
            let matches = variants.iter().filter(|row| {
                selector.as_object().unwrap().iter().all(|(name, wanted)| {
                    let binding = &row["peerDependencies"][name];
                    binding["version"] == *wanted.get("version").unwrap_or(wanted)
                        && wanted
                            .get("with")
                            .is_none_or(|w| binding.get("with") == Some(w))
                })
            });
            assert_eq!(matches.count(), 1, "{id}: {selector}");
            explicit += 1;
        }
    }
    assert!(
        explicit >= minimum_explicit,
        "only {explicit} explicit selectors"
    );
}

#[test]
fn dense_peer_layers_need_only_the_distinguishing_base() {
    for direct in [true, false] {
        let mut doc = layers(12, 12);
        // Request the other project's instance to force an explicit selector.
        for ((id, _), (_, base)) in HOSTS.into_iter().zip(HOSTS.into_iter().rev()) {
            let mut peers = json!({"p11":{"version":"1.0.0","with":{"base":base}}});
            let selector = if direct {
                peers["base"] = json!({"version":base});
                json!({"base":base})
            } else {
                json!({"p11":{"version":"1.0.0","with":{"base":base}}})
            };
            choose_top(&mut doc, id, peers, selector);
        }
        // Without a direct base, one project may get its instance by array order.
        check_top_selectors(&doc, if direct { 2 } else { 1 });
    }
}

#[test]
fn two_bare_versions_together_distinguish_four_instances() {
    let mut doc = layers(1, 0);
    for (left, base) in HOSTS {
        for (right, other) in HOSTS {
            let id = format!("z-{left}-{right}");
            doc["packages"][format!("other@{other}")] = json!({"integrity":"sha512-other"});
            doc["projects"][&id]["dependencies"]["base"] =
                if base == "1.0.0" { "2.0.0" } else { "1.0.0" }.into();
            let peers = json!({"base":{"version":base},"other":{"version":other},
                "p00":{"version":"1.0.0","with":{"base":base}}});
            choose_top(&mut doc, &id, peers, json!({"base":base,"other":other}));
        }
    }
    check_top_selectors(&doc, 4);
}

#[test]
fn only_repeated_provider_versions_need_nested_selectors() {
    let mut doc = layers(2, 0);
    doc["packages"]["p00@2.0.0"] = json!({"integrity":"sha512-new"});
    // p01 varies too, but its first instance recurs in the third row.
    for (id, base) in HOSTS {
        let id = format!("z-{id}");
        doc["projects"][&id]["dependencies"]["p00"] = "2.0.0".into();
        let instance = json!({"version":"1.0.0","with":{"base":base}});
        choose_top(
            &mut doc,
            &id,
            json!({"p00":instance,"p01":instance}),
            json!({"p00":instance}),
        );
    }
    doc["projects"]["z-three"]["dependencies"]["p00"] = "1.0.0".into();
    choose_top(
        &mut doc,
        "z-three",
        json!({"p00":{"version":"2.0.0"},"p01":{"version":"1.0.0","with":{"base":"1.0.0"}}}),
        json!({"p00":"2.0.0"}),
    );
    check_top_selectors(&doc, 3);
}

#[test]
fn a_direct_base_at_each_layer_keeps_deep_selectors_short() {
    canonical(&layers(33, 1));
}

#[test]
fn a_selector_exceeding_pnpms_nesting_limit_fails_before_expansion() {
    let mut doc = layers(1, 0);
    // Only p00 binds base. Keep the input shallow: the first snapshot's
    // selector matches the first predecessor, while the second inherits its
    // predecessor from project two. An empty nested "with" names the latter.
    let mut previous_peer = "base".to_owned();
    for i in 1..33 {
        let prior = format!("p{:02}", i - 1);
        let name = format!("p{i:02}");
        doc["packages"][format!("{name}@1.0.0")] = json!({
            "integrity":"sha512-layer","peerDependencies":{&prior:"*"},"snapshots":[
                {"peerDependencies":{&prior:{"version":"1.0.0","with":{&previous_peer:"1.0.0"}}}},
                {"peerDependencies":{&prior:{"version":"1.0.0"}}}
            ]
        });
        doc["projects"]["one"]["dependencies"][&name] = "1.0.0".into();
        doc["projects"]["two"]["dependencies"][&name] =
            json!({"specifier":"1.0.0","with":{&prior:{"version":"1.0.0","with":{}}}});
        previous_peer = prior;
    }
    let input = lock(doc);
    input
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    let error = input
        .to_yaml(FormatOptions {
            canonical: true,
            ..Default::default()
        })
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("peer selector too large for p32@1.0.0"),
        "{error}"
    );
}
