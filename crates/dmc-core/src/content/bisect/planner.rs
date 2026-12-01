//! Choose reproducible, graph-valid partitions and verify a final candidate against a control.

use super::units::toggle_units;
use crate::content::inspector::RequiredProviderGraph;
use crate::{DmcError, DmcResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

type Paths = BTreeSet<String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BisectVerdict {
    Candidate,
    Confirmed,
    InteractionOrFlaky,
    Unsplittable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BisectPlanner {
    graph: RequiredProviderGraph,
    units: BTreeMap<String, Paths>,
    remaining: Paths,
    pins: Paths,
    observations: Vec<(Paths, bool)>,
    next: Option<Paths>,
    verdict: Option<BisectVerdict>,
}

impl BisectPlanner {
    /// Caller supplies a positively reproduced baseline. Paths identify active physical outer JARs.
    pub fn new(
        graph: RequiredProviderGraph,
        suspect_paths: &[String],
        pin_paths: &[String],
    ) -> DmcResult<Self> {
        let inventory = graph.outer_paths();
        let requested: Paths = suspect_paths.iter().cloned().collect();
        let mut pins: Paths = pin_paths.iter().cloned().collect();
        if !requested.is_subset(&inventory)
            || !pins.is_subset(&inventory)
            || !requested.is_disjoint(&pins)
        {
            return Err(DmcError::invalid_params(
                "Suspects and pins must name distinct active outer JARs",
            ));
        }
        let links = graph.mandatory_links();
        let units = toggle_units(&links);
        if !requested.is_empty() {
            // Selecting one member selects its whole strongly connected toggle unit.
            for members in units
                .values()
                .filter(|members| members.is_disjoint(&requested))
            {
                pins.extend(members.iter().cloned());
            }
        }
        // Keep shared libraries present in both arms, even during final confirmation.
        let mut owners = BTreeMap::<_, usize>::new();
        for targets in links.values() {
            for provider in targets {
                *owners.entry(provider).or_default() += 1;
            }
        }
        pins.extend(
            owners
                .into_iter()
                .filter(|(_, count)| *count > 1)
                .map(|(p, _)| p.clone()),
        );
        let pins = graph.closure(&pins).unwrap_or(pins);
        let remaining = units
            .iter()
            .filter(|(_, group)| group.is_disjoint(&pins))
            .map(|(unit, _)| unit.clone())
            .collect();
        let mut planner = Self {
            graph,
            units,
            remaining,
            pins,
            observations: vec![(inventory, true)],
            next: None,
            verdict: None,
        };
        planner.plan();
        Ok(planner)
    }

    pub fn next_trial(&self) -> Option<Paths> {
        self.next.clone()
    }

    pub fn remaining_suspects(&self) -> Vec<String> {
        self.remaining
            .iter()
            .flat_map(|unit| self.units[unit].iter().cloned())
            .collect::<Paths>()
            .into_iter()
            .collect()
    }

    pub fn pinned_dependencies(&self) -> Vec<String> {
        self.pins.iter().cloned().collect()
    }

    pub fn estimated_remaining_trials(&self) -> Option<usize> {
        match self.verdict {
            Some(BisectVerdict::Unsplittable) => None,
            Some(BisectVerdict::Confirmed | BisectVerdict::InteractionOrFlaky) => Some(0),
            Some(BisectVerdict::Candidate) => {
                self.next.as_ref()?;
                let (positive, control) = self.confirmation_masks()?;
                Some(
                    [positive, control]
                        .iter()
                        .filter(|mask| !self.observations.iter().any(|(seen, _)| seen == *mask))
                        .count(),
                )
            }
            None => {
                let n = self.remaining.len().max(1);
                Some((usize::BITS - (n - 1).leading_zeros()) as usize)
            }
        }
    }

    pub fn verdict(&self) -> Option<BisectVerdict> {
        self.verdict
    }

    /// Record only a campaign-validated observation. Inconclusive trials leave the planner unchanged.
    pub fn record(&mut self, enabled: &Paths, reproduced: bool) {
        if self.next.as_ref() != Some(enabled) {
            return;
        }
        self.observations.push((enabled.clone(), reproduced));
        self.remaining
            .retain(|unit| enabled.contains(unit) == reproduced);
        self.plan();
    }

    fn plan(&mut self) {
        self.next = None;
        self.verdict = None;
        if !self.graph.complete() || self.remaining.is_empty() {
            self.verdict = Some(
                if self.observations.len() > 1 && self.remaining.is_empty() {
                    BisectVerdict::InteractionOrFlaky
                } else {
                    BisectVerdict::Unsplittable
                },
            );
        } else if self.remaining.len() == 1 {
            self.confirmation();
        } else {
            self.next = self.partition();
            if self.next.is_none() {
                self.verdict = Some(BisectVerdict::Unsplittable);
            }
        }
    }

    fn candidate(&self, roots: &Paths) -> Option<Paths> {
        let enabled = self.graph.closure(roots)?;
        self.graph.admits(&enabled).then_some(enabled)
    }

    fn confirmation_masks(&self) -> Option<(Paths, Paths)> {
        let unit = &self.units[self.remaining.first()?];
        let roots = self.pins.union(unit).cloned().collect();
        let positive = self.candidate(&roots)?;
        let control: Paths = positive.difference(unit).cloned().collect();
        (self.candidate(&control).as_ref() == Some(&control)).then_some((positive, control))
    }

    fn confirmation(&mut self) {
        let unit = &self.units[self.remaining.first().expect("one remaining unit")];
        self.verdict = Some(BisectVerdict::Candidate);
        if self.seen_confirmation_pair(unit) {
            self.verdict = Some(BisectVerdict::Confirmed);
            return;
        }
        let Some((positive, control)) = self.confirmation_masks() else {
            return;
        };
        for (mask, expected) in [(positive, true), (control, false)] {
            match self.observations.iter().find(|(seen, _)| seen == &mask) {
                None => {
                    self.next = Some(mask);
                    return;
                }
                Some((_, actual)) if *actual != expected => {
                    self.verdict = Some(BisectVerdict::InteractionOrFlaky);
                    return;
                }
                _ => {}
            }
        }
        self.verdict = Some(BisectVerdict::Confirmed);
    }

    // Previously observed positive/control masks suffice when only this unit differs.
    fn seen_confirmation_pair(&self, unit: &Paths) -> bool {
        self.observations.iter().any(|(mask, reproduced)| {
            *reproduced
                && unit.is_subset(mask)
                && self
                    .observations
                    .iter()
                    .any(|(control, control_reproduced)| {
                        !control_reproduced && mask.difference(unit).eq(control.iter())
                    })
        })
    }

    fn indexed_units(&self) -> Option<Vec<IndexedUnit>> {
        let index = self.graph.index();
        let mut units = Vec::with_capacity(self.remaining.len());
        for unit in &self.remaining {
            let members = self.units[unit]
                .iter()
                .map(|path| index.id(path))
                .collect::<Option<Vec<_>>>()?;
            units.push(IndexedUnit {
                representative: index.id(unit)?,
                members,
            });
        }
        Some(units)
    }

    fn partition(&self) -> Option<Paths> {
        let index = self.graph.index();
        let units = self.indexed_units()?;
        let pins = index.mask(&self.pins);
        let observed: Vec<_> = self
            .observations
            .iter()
            .map(|(seen, _)| index.mask(seen))
            .collect();
        let half = units.len().div_ceil(2);
        let mut candidates = Vec::new();
        let mut mask = pins.clone();
        let mut pending = Vec::new();
        // Generate probes in historical tie-break order. Only the inspector can authorize a
        // projected mask, but it need not validate an imbalanced probe before a better one.
        let attempts = units.len().min(32);
        for width in [half, 1] {
            for i in 0..attempts {
                mask.copy_from_slice(&pins);
                let offset = i * units.len() / attempts;
                enable_window(&mut mask, &units, offset, width);
                // Work in one reused indexed mask until the candidate is worth projecting
                // back to paths. Closure may enable units outside the proposed window.
                if index.close(&mut mask, &mut pending).is_none() {
                    continue;
                }
                let active = units
                    .iter()
                    .filter(|unit| mask[unit.representative])
                    .count();
                if active == 0 || active == units.len() || observed.contains(&mask) {
                    continue;
                }
                let score = active.max(units.len() - active);
                if score == half {
                    let paths = index.paths(&mask);
                    if self.graph.admits(&paths) {
                        return Some(paths);
                    }
                } else {
                    candidates.push((score, mask.clone()));
                }
            }
        }
        candidates.sort_by_key(|(score, _)| *score);
        candidates
            .into_iter()
            .map(|(_, mask)| index.paths(&mask))
            .find(|paths| self.graph.admits(paths))
    }
}

struct IndexedUnit {
    representative: usize,
    members: Vec<usize>,
}

fn enable_window(mask: &mut [bool], units: &[IndexedUnit], offset: usize, width: usize) {
    for step in 0..width {
        for &member in &units[(offset + step) % units.len()].members {
            mask[member] = true;
        }
    }
}
