use super::{Instances, RootUses};

impl RootUses<'_> {
    /// In both sources the path returned to the same concrete host. A write
    /// can split that path at the returning peer or at its initial host.
    pub(super) fn splits_source_cycle(&self, reader: &str, prior: Instances<'_>) -> bool {
        let [base, installed, previous] = prior;
        // constrain_splits has verified a switch between the two source providers.
        let selected = [
            base,
            installed,
            if previous == base { installed } else { base },
        ];
        let reader = [reader; 3];
        let has_parent = |child: &Instances<'_>, parent: &Instances<'_>| {
            self.parents
                .get(child)
                .is_some_and(|parents| parents.contains(parent))
        };
        if !has_parent(&selected, &reader) {
            return false;
        }
        // prior -> reader -> selected, or reader -> selected -> peer -> prior.
        has_parent(&reader, &prior)
            || self
                .parents
                .get(&prior)
                .is_some_and(|peers| peers.iter().any(|peer| has_parent(peer, &selected)))
    }
}
