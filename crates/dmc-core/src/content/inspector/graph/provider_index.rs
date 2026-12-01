//! Compile required provider choices to lexically ordered physical JAR IDs for trial masks.

use super::required::RequiredProviderGraph;
use std::collections::BTreeSet;

#[derive(Debug)]
pub(crate) struct ProviderIndex {
    paths: Vec<String>,
    // Each edge is satisfied by any of its provider IDs. Virtual edges are already satisfied.
    choices: Vec<Vec<Vec<usize>>>,
}

impl ProviderIndex {
    pub(super) fn build(graph: &RequiredProviderGraph) -> Self {
        let mut paths = graph.outer_paths();
        let requirements = graph.requirements();
        paths.extend(requirements.keys().cloned());
        for edge in requirements.values().flatten() {
            paths.extend(
                edge.providers
                    .iter()
                    .filter_map(super::required::outer_path),
            );
        }
        let mut index = Self {
            choices: vec![Vec::new(); paths.len()],
            paths: paths.into_iter().collect(),
        };
        for (consumer, edges) in requirements {
            let owner = index.id(consumer).expect("indexed consumer");
            for edge in edges {
                if edge.providers.iter().any(|p| p.location.is_virtual) {
                    continue;
                }
                let mut choices: Vec<_> = edge
                    .providers
                    .iter()
                    .filter_map(super::required::outer_path)
                    .map(|p| index.id(&p).expect("indexed provider"))
                    .collect();
                choices.sort_unstable();
                choices.dedup();
                index.choices[owner].push(choices);
            }
        }
        index
    }

    pub(crate) fn id(&self, path: &str) -> Option<usize> {
        self.paths.binary_search_by(|p| p.as_str().cmp(path)).ok()
    }

    pub(crate) fn mask(&self, paths: &BTreeSet<String>) -> Vec<bool> {
        let mut mask = vec![false; self.paths.len()];
        for id in paths.iter().filter_map(|p| self.id(p)) {
            mask[id] = true;
        }
        mask
    }

    pub(crate) fn paths(&self, mask: &[bool]) -> BTreeSet<String> {
        self.paths
            .iter()
            .zip(mask)
            .filter(|(_, on)| **on)
            .map(|(p, _)| p.clone())
            .collect()
    }

    pub(crate) fn close(&self, mask: &mut [bool], pending: &mut Vec<usize>) -> Option<()> {
        pending.clear();
        pending.extend((0..mask.len()).filter(|&id| mask[id]));
        // The old path-set traversal pops sorted roots in reverse order. That order determines
        // which alternative is added if earlier choices have already enabled one of the providers.
        while let Some(owner) = pending.pop() {
            for choices in &self.choices[owner] {
                if !choices.iter().any(|&id| mask[id]) {
                    let first = *choices.first()?;
                    mask[first] = true;
                    pending.push(first);
                }
            }
        }
        Some(())
    }

    pub(super) fn mandatory(&self, owner: &str) -> impl Iterator<Item = &String> {
        self.id(owner).into_iter().flat_map(move |id| {
            self.choices[id]
                .iter()
                .filter_map(move |providers| match providers.as_slice() {
                    [only] if *only != id => Some(&self.paths[*only]),
                    _ => None,
                })
        })
    }
}
