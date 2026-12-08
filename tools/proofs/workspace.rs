#[path = "../../crates/locksmith/src/model/schema/workspace_paths.rs"]
mod production;

/// Resolve the actual rendered link from a nested importer back to equal,
/// sibling, and unrelated importers. An unnamed parent cannot name the root.
#[kani::proof]
#[kani::unwind(10)]
fn relative_link_round_trip_across_siblings() {
    let check = |target: &str, expected_link: &str| {
        let link = production::relative_path("p/a", target).unwrap();
        assert_eq!(link, expected_link);
        assert_eq!(production::linked_importer("p/a", &link), target);
    };
    if kani::any() {
        check("p/a", ".");
        kani::cover!(true, "same nested importer");
    } else if kani::any() {
        check("p/b", "../b");
        kani::cover!(true, "sibling nested importer");
    } else if kani::any() {
        check("q/b", "../../q/b");
        kani::cover!(true, "different workspace branches");
    } else {
        assert!(production::relative_path("..", "p/a").is_none());
        kani::cover!(true, "unnameable ancestor");
    }
}
