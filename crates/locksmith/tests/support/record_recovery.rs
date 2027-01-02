use locksmith::{Lockfile, RepairContext, RepairInput, Value, repair};

/// Delete one record at a time from a reachable graph with an exact witness.
/// Mutate the serialized graph so expanded v13 keys and peer selections cannot
/// leak into repair. Return one checked result for a frozen install.
pub fn assert_record_recovery(parent: &Lockfile, context: &RepairContext<'_>) -> Lockfile {
    assert_recovery_from(parent, context, &[])
}

pub fn assert_recovery_from(
    parent: &Lockfile,
    context: &RepairContext<'_>,
    branches: &[Vec<&Lockfile>],
) -> Lockfile {
    let text = parent.to_yaml(Default::default()).unwrap();
    let documents: Vec<Value> = serde_saphyr::from_str_multiple(&text).unwrap();
    let project = documents.last().unwrap();
    let v13 = parent.project().unwrap()["lockfileVersion"] == "13.0";
    let version = context.configuration.pnpm_version.as_ref();
    let mut sets: Vec<_> = (1..=3)
        .map(|n| vec![(parent, context.configuration); n])
        .collect();
    sets.extend(branches.iter().map(|order| {
        order
            .iter()
            .map(|&source| (source, context.configuration))
            .collect()
    }));
    let independent: RepairContext = context.with_parents(&[]);
    let mut example = None;
    let mut check = |damaged: Value, path: String| {
        let text = match documents.as_slice() {
            [env, _] => format!("{env}\n---\n{damaged}"),
            _ => damaged.to_string(),
        };
        let input = RepairInput::parse_for_pnpm(&text, version).unwrap();
        for (label, sources) in sets.iter().enumerate() {
            let repaired = input
                .apply(&context.with_parents(sources))
                .unwrap_or_else(|e| panic!("{path}, {label}, {project}: {e}"));
            assert!(
                repaired.documents_equal(parent),
                "{path}, {label}: expected {project}, got {}",
                repaired.project().unwrap()
            );
            repaired.validate(Default::default()).unwrap();
            let output = repaired.to_yaml(Default::default()).unwrap();
            let roundtrip = Lockfile::parse_for_pnpm(&output, version).unwrap();
            assert!(
                roundtrip.documents_equal(parent),
                "{path}, {label}: {output}"
            );
            // The repaired bytes must stand on their own after the parents disappear.
            let again = repair(&output, &independent)
                .unwrap_or_else(|e| panic!("{path}, {label}, repeat repair: {e}"));
            assert_eq!(
                again.to_yaml(Default::default()).unwrap(),
                output,
                "{path}, {label}"
            );
            example = Some(repaired);
        }
    };
    for section in ["packages", "snapshots"] {
        for (key, record) in project[section].as_object().into_iter().flatten() {
            let mut damaged = project.clone();
            damaged[section]
                .as_object_mut()
                .unwrap()
                .remove(key)
                .unwrap();
            check(damaged, format!("{section}/{key}"));
            if v13 && let Some(variants) = record["snapshots"].as_array().filter(|v| v.len() > 1) {
                for index in 0..variants.len() {
                    let mut damaged = project.clone();
                    damaged[section][key]["snapshots"]
                        .as_array_mut()
                        .unwrap()
                        .remove(index);
                    check(damaged, format!("{section}/{key}/snapshots/{index}"));
                }
            }
        }
    }
    example.expect("the fixture must exercise at least one deletion")
}
