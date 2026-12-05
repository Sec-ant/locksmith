#[path = "../fuzz_targets/canonical_roundtrip.rs"]
mod canonical_roundtrip;

use std::{fs, path::Path};

#[test]
fn committed_yaml_seeds_survive_canonical_roundtrips() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for corpus in [
        "seeds",
        "../crates/locksmith/tests/fixtures/concurrent-additions",
    ] {
        let directory = root.join(corpus);
        let mut entries = fs::read_dir(&directory)
            .unwrap_or_else(|e| panic!("{}: {e}", directory.display()))
            .peekable();
        assert!(
            entries.peek().is_some(),
            "empty corpus {}",
            directory.display()
        );
        for entry in entries {
            let path = entry.unwrap().path();
            let input =
                fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            canonical_roundtrip::validated(&input)
                .and_then(|lock| {
                    canonical_roundtrip::assert_canonical_roundtrip(&lock, path.display())
                })
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        }
    }
}
