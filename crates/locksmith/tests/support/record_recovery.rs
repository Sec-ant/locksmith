use locksmith::{Lockfile, RepairContext, RepairInput};

/// All records in these v9 graphs are reachable and have an exact witness.
/// Delete one record at a time. Repeating a parent adds no information.
/// Return one checked result for a frozen install of the common graph.
pub fn assert_record_recovery(parent: &Lockfile, context: &RepairContext<'_>) -> Lockfile {
    let project = parent.project().unwrap();
    let parents = [(parent, context.configuration); 3];
    let mut example = None;
    for section in ["packages", "snapshots"] {
        for key in project[section].as_object().unwrap().keys() {
            let mut damaged = project.clone();
            damaged[section]
                .as_object_mut()
                .unwrap()
                .remove(key)
                .unwrap();
            let text = match parent.environment() {
                Some(env) => format!("{env}\n---\n{damaged}"),
                None => damaged.to_string(),
            };
            let input =
                RepairInput::parse_for_pnpm(&text, context.configuration.pnpm_version.as_ref())
                    .unwrap();
            for n in 1..=parents.len() {
                let repaired = input
                    .apply(&context.with_parents(&parents[..n]))
                    .unwrap_or_else(|e| panic!("{section}/{key}, {n} parents, {project}: {e}"));
                assert!(
                    repaired.documents_equal(parent),
                    "{section}/{key}, {n} parents: expected {project}, got {}",
                    repaired.project().unwrap()
                );
                repaired
                    .validate(Default::default())
                    .unwrap_or_else(|e| panic!("{section}/{key}, {n} parents, {project}: {e}"));
                example.get_or_insert(repaired);
            }
        }
    }
    example.expect("the fixture must exercise at least one deletion")
}
