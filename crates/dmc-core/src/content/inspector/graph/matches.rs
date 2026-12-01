//! Resolve loader-declared providers with their actual JAR identity and alias version.

use super::dependencies::parse_range;
use super::required::{ProviderProof, RequiredProvider};
use super::{is_builtin_language_provider, Node, Provider, Providers};
use crate::types::LoaderKind;

pub(super) fn declared(
    node: &Node<'_>,
    index: usize,
    providers: &Providers<'_>,
) -> Vec<RequiredProvider> {
    let mut candidates = Vec::new();
    visit_declared(node, index, providers, |provider, proof| {
        candidates.push(RequiredProvider {
            location: provider.reported_location(),
            proof,
        });
        false
    });
    candidates.sort();
    candidates.dedup();
    candidates
}

pub(super) fn satisfied(node: &Node<'_>, index: usize, providers: &Providers<'_>) -> bool {
    visit_declared(node, index, providers, |_, _| true)
}

fn visit_declared(
    node: &Node<'_>,
    index: usize,
    providers: &Providers<'_>,
    mut visit: impl FnMut(Provider<'_>, ProviderProof) -> bool,
) -> bool {
    let edge = &node.module.dependencies[index];
    let maven = matches!(
        node.jar.loader,
        Some(LoaderKind::Forge | LoaderKind::NeoForge)
    );
    for id in std::iter::once(&edge.target_mod_id).chain(&edge.alternatives) {
        let alternative = id != &edge.target_mod_id;
        let raw_range = if alternative {
            let Some(range) = node
                .jar
                .alternative_ranges
                .get(&index)
                .and_then(|ranges| ranges.get(id))
            else {
                continue;
            };
            range
        } else {
            &edge.version_range
        };
        let Some(installed) = providers.lookup(id) else {
            continue;
        };
        let range = parse_range(raw_range, maven).ok();
        for provider in installed {
            if !is_builtin_language_provider(id)
                && !range.as_ref().is_some_and(|r| r.matches(provider.version))
            {
                continue;
            }
            let proof = if provider.location.is_virtual {
                ProviderProof::Environment
            } else if alternative {
                ProviderProof::Alternative
            } else if provider.location.mod_id != *id {
                ProviderProof::Alias
            } else {
                ProviderProof::Declared
            };
            if visit(*provider, proof) {
                return true;
            }
        }
    }
    visit_unless(edge, providers, |provider| {
        visit(provider, ProviderProof::Unless)
    })
}

pub(super) fn visit_unless(
    edge: &crate::types::ParsedModDependency,
    providers: &Providers<'_>,
    mut visit: impl FnMut(Provider<'_>) -> bool,
) -> bool {
    for id in &edge.unless {
        if let Some(list) = providers.lookup(id) {
            let ranges = edge.unless_ranges.get(id).map(|raw| {
                raw.iter()
                    .filter_map(|r| parse_range(r, false).ok())
                    .collect::<Vec<_>>()
            });
            for provider in list {
                if ranges
                    .as_ref()
                    .is_none_or(|rs| rs.iter().any(|r| r.matches(provider.version)))
                    && visit(*provider)
                {
                    return true;
                }
            }
        }
    }
    false
}
