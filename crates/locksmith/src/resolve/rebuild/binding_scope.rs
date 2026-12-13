//! Select providers and compare the enclosing scopes of peer-bound snapshots.
use super::{
    Context, Environment, InputSnapshot, ProviderBinding, ProviderEvidence, Requirement, Resolver,
    Scope, providers, references, select_provider,
};
use crate::{
    LockfileError,
    model::{
        error::missing,
        graph,
        patch::hash_in_key,
        pin::{package_key, reference},
    },
    peer,
};
use std::{borrow::Cow, collections::BTreeSet};

impl<F: Fn(&str) -> Option<usize>> Resolver<'_, '_, '_, F> {
    fn provider_allowed(&self, key: &str, optional: bool) -> bool {
        if optional {
            (if self.policy.optional_peer_scope == crate::OptionalPeerScope::Workspace {
                self.global
            } else {
                &self.project
            })
            .contains(key)
        } else {
            self.policy.lock.auto_install_peers
                || (self.policy.dedupe_peer_dependents && self.global.contains(key))
        }
    }

    fn provider_fits(&mut self, key: &str, scope: &Environment) -> bool {
        self.peers
            .origin_side(key)
            .or_else(|| (self.source)(key))
            .and_then(|side| {
                self.peers
                    .binding_context_with(side, key, || Cow::Owned(self.environments.owned(scope)))
            })
            .is_some_and(|context| {
                context.iter().all(|(name, value)| {
                    self.environments.get(scope, name).is_none_or(|actual| {
                        actual == value
                            || (self.policy.lock.dedupe_peers
                                && !actual.starts_with("link:")
                                && !value.starts_with("link:")
                                && package_key(actual) == package_key(value)
                                && hash_in_key(actual) == hash_in_key(value))
                    })
                })
            })
    }

    fn provider(
        &mut self,
        consumer: &str,
        name: &str,
        evidence: &Requirement,
        scope: &Environment,
        concrete: bool,
    ) -> Result<Option<String>, LockfileError> {
        let selected;
        let binding = match &evidence.bindings {
            ProviderEvidence::Shared(binding) => Some(binding),
            ProviderEvidence::Unknown => None,
            ProviderEvidence::Competing(bindings) => {
                let key = (
                    self.environments.symbol(consumer),
                    self.environments.symbol(name),
                );
                selected = self
                    .selected_providers
                    .entry(key)
                    .or_insert_with(|| {
                        select_provider(
                            consumer,
                            name,
                            bindings,
                            self.snapshots,
                            self.packages,
                            self.required,
                            self.peer_matching,
                        )
                    })
                    .clone();
                selected.as_ref()
            }
        };
        let Some(binding) = binding else {
            if !evidence.optional && self.policy.lock.auto_install_peers {
                return Err(missing(
                    &["snapshots", consumer, name],
                    "new peer has no unique compatible locked provider",
                ));
            }
            return Ok(None);
        };
        let original = binding.reference();
        let key = graph::snapshot_key(name, original, Some(self.snapshots));
        let known = self.snapshots.contains_key(&key)
            || self.written.contains_key(&key)
            || self.peers.origin_side(&key).is_some()
            || (self.source)(&key).is_some();
        if known && self.provider_allowed(&key, evidence.optional) {
            // Selected instances participate in the same propagation pass as
            // their consumers; rebinding them here would traverse cycles twice.
            if self.snapshots.contains_key(&key) && self.affected.contains_key(&key) {
                return Ok(Some(original.into()));
            }
            if self.provider_fits(&key, scope) {
                return Ok(Some(original.into()));
            }
            let side = self
                .peers
                .origin_side(&key)
                .or_else(|| (self.source)(&key))
                .ok_or_else(|| missing(&["snapshots", &key], "missing peer instance origin"))?;
            let providers = self.environments.owned(scope);
            if let Some(rebound) = self
                .peers
                .recontextualize(side, &key, &providers, &providers)
            {
                return Ok(Some(reference(name, &rebound)));
            }
        }
        let mut selected = None;
        for candidate in self
            .instances
            .get(package_key(&key))
            .cloned()
            .unwrap_or_default()
        {
            if hash_in_key(candidate) != hash_in_key(&key)
                || !self.provider_allowed(candidate, evidence.optional)
            {
                continue;
            }
            // Transitive identities may prove only a release shared by several
            // descendants. Their concrete edges retain the individual contexts;
            // selecting one here would discard information from those edges.
            if !concrete && matches!(binding, ProviderBinding::Release(_)) {
                return Ok(Some(original.into()));
            }
            if !self.provider_fits(candidate, scope) {
                continue;
            }
            if selected.is_some() {
                return Err(missing(
                    &["snapshots", &key],
                    "multiple locked peer instances satisfy the enclosing context",
                ));
            }
            selected = Some(reference(name, candidate));
        }
        if selected.is_none() && !evidence.optional && self.policy.lock.auto_install_peers {
            return Err(missing(
                &["snapshots", &key],
                "no locked peer instance satisfies the enclosing context",
            ));
        }
        Ok(selected)
    }

    pub(super) fn bound_reference(
        &mut self,
        name: &str,
        original: &str,
        scope: &Scope,
    ) -> Result<Option<String>, LockfileError> {
        let Some(bound) =
            peer::bound_reference(name, original, |name| scope.get(name).map(String::as_str))
        else {
            return Ok(None);
        };
        self.concrete_reference(name, original, bound, |_| scope.clone())
    }

    pub(super) fn bound_from_scope(
        &mut self,
        name: &str,
        original: &str,
        scope: &Environment,
    ) -> Result<Option<String>, LockfileError> {
        let bound =
            peer::bound_reference(name, original, |name| self.environments.get(scope, name));
        let Some(bound) = bound else { return Ok(None) };
        self.concrete_reference(name, original, bound, |resolver| {
            resolver.environments.owned(scope)
        })
    }

    fn concrete_reference(
        &mut self,
        name: &str,
        original: &str,
        bound: String,
        providers: impl FnOnce(&Self) -> Scope,
    ) -> Result<Option<String>, LockfileError> {
        // A deduplicated ancestor can prove only the provider's version. Its
        // child's existing edge supplies the concrete nested peer context.
        if self.policy.lock.dedupe_peers && !bound.starts_with("link:") && !bound.contains('(') {
            let key = graph::snapshot_key(name, &bound, Some(self.snapshots));
            if !self.snapshots.contains_key(&key) && !self.written.contains_key(&key) {
                if bound == package_key(original) {
                    return Ok(Some(original.into()));
                }
                let old_key = graph::snapshot_key(name, original, Some(self.snapshots));
                let side = self
                    .peers
                    .origin_side(&old_key)
                    .or_else(|| (self.source)(&old_key))
                    .ok_or_else(|| {
                        missing(&["snapshots", &old_key], "missing peer instance origin")
                    })?;
                let providers = providers(self);
                return self
                    .peers
                    .concrete_provider(side, name, original, &bound, &providers)
                    .map(Some)
                    .ok_or_else(|| {
                        missing(
                            &["snapshots", &key],
                            "no concrete locked provider satisfies the peer binding",
                        )
                    });
            }
        }
        Ok(Some(bound))
    }

    pub(super) fn unchanged_context(&mut self, key: &str, scope: &Environment) -> bool {
        let mut pending = vec![(key.to_owned(), scope.clone())];
        let mut seen = BTreeSet::new();
        while let Some((key, scope)) = pending.pop() {
            if self.retired.contains_key(&key) {
                return false;
            }
            let Some(names) = self.affected.get(&key) else {
                continue;
            };
            let state = (
                key.clone(),
                self.environments
                    .project(&scope, &self.inputs[key.as_str()].observed),
            );
            if !seen.insert(state) {
                continue;
            }
            if self
                .required
                .get(&key)
                .is_some_and(|needs| !needs.is_empty())
            {
                return false;
            }
            let body = &self.snapshots[&key];
            let own = self.packages[package_key(&key)].get("peerDependencies");
            let local = self.environments.overlay(
                &scope,
                providers(body)
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str())),
            );
            for (_, name, value) in references(body) {
                if names.contains(name)
                    && own.is_some_and(|peers| peers.get(name).is_some())
                    && let Some(bound) = peer::bound_reference(name, value, |name| {
                        self.environments.get(&scope, name)
                    })
                    && bound != value
                    && !(self.policy.lock.dedupe_peers && bound == package_key(value))
                {
                    return false;
                }
                if !value.starts_with("link:") {
                    let child = graph::snapshot_key(name, value, Some(self.snapshots));
                    if self.affected.contains_key(&child) {
                        pending.push((child, local.clone()));
                    }
                }
            }
        }
        true
    }

    pub(super) fn indirect_context(
        &mut self,
        key: &str,
        scope: &Environment,
        bindings: &Scope,
    ) -> Context {
        // A release shared by several descendants deliberately has no concrete
        // instance. Keep its enclosing context in the key until children bind it.
        let mut indirect = Vec::new();
        for name in self
            .required
            .get(key)
            .into_iter()
            .flatten()
            .map(|(name, _)| name)
        {
            let Some(value) = bindings.get(name) else {
                continue;
            };
            if !value.starts_with("link:")
                && !value.contains('(')
                && !self.snapshots.contains_key(&graph::snapshot_key(
                    name,
                    value,
                    Some(self.snapshots),
                ))
            {
                indirect.extend(
                    self.provider_dependencies
                        .get(&self.environments.symbol(name))
                        .into_iter()
                        .flatten()
                        .copied(),
                );
            }
        }
        indirect.sort_unstable();
        indirect.dedup();
        self.environments.project(scope, &indirect)
    }

    pub(super) fn input_context(&mut self, key: &str, scope: &Environment) -> Context {
        self.environments.project_reachable(
            scope,
            &self.inputs[key].observed,
            &self.provider_dependencies,
        )
    }

    pub(super) fn bind_providers(
        &mut self,
        key: &str,
        scope: &Environment,
        input: &InputSnapshot<'_>,
        bindings: &mut Scope,
    ) -> Result<BTreeSet<String>, LockfileError> {
        // Assembly may already have repaired a provider's version, patch or
        // peer context. Its current edge supersedes the old identity's binding.
        for (_, name, value) in references(input.original) {
            if input.own.is_some_and(|peers| peers.contains_key(name))
                && let Some(binding) = bindings.get_mut(name)
                && binding != value
            {
                value.clone_into(binding);
            }
        }
        let mut unbound = BTreeSet::new();
        let required = self.required.get(key);
        for name in input.names {
            let Some(binding) = bindings.get_mut(name) else {
                continue;
            };
            if let Some(provider) = self.environments.get(scope, name) {
                provider.clone_into(binding);
            } else if required.is_none_or(|peers| !peers.contains_key(name))
                && self.policy.optional_peer_scope == crate::OptionalPeerScope::Project
                && self.packages[package_key(key)]["peerDependenciesMeta"][name]["optional"] == true
                && !binding.starts_with("link:")
                && !self
                    .project
                    .contains(&graph::snapshot_key(name, binding, Some(self.snapshots)))
            {
                // The parent lost an optional provider. A borrowed descendant
                // must not keep the binding from a different project.
                bindings.remove(name);
                unbound.insert(name.clone());
            }
        }
        for (name, evidence) in required.into_iter().flatten() {
            if let Some(provider) = self.environments.get(scope, name) {
                bindings.insert(name.clone(), provider.to_owned());
                continue;
            }
            let concrete = self.packages[package_key(key)]
                .get("peerDependencies")
                .is_some_and(|peers| peers.get(name).is_some());
            if let Some(binding) = self.provider(key, name, evidence, scope, concrete)? {
                bindings.insert(name.clone(), binding);
                continue;
            }
            bindings.remove(name);
            unbound.insert(name.clone());
        }
        if let Some(retired) = self.retired.get(key) {
            bindings.retain(|name, _| !retired.contains(name));
        }
        Ok(unbound)
    }
}
