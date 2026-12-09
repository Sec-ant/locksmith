#[path = "../support/graph/records.rs"]
mod records;
#[path = "../support/graph/recovery.rs"]
mod recovery;

// The complete input space fits in the normal test suite. libFuzzer uses the
// same checks when exploring the graph operations target.
#[test]
fn repairs_only_the_records_supported_by_the_final_workspace_and_parents() {
    for left in 0..3 {
        for right in 0..3 {
            for current in 0..3 {
                for group in 0..3 {
                    for reverse in [false, true] {
                        recovery::check_repair([left, right, current], group, reverse);
                    }
                }
            }
        }
    }
}
