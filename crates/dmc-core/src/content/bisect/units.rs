//! Collapse strongly connected required-provider components into physical toggle units.

use std::collections::{BTreeMap, BTreeSet};

type Links = BTreeMap<String, BTreeSet<String>>;

pub(super) fn toggle_units(links: &Links) -> Links {
    // Kosaraju visits the transposed graph in reverse finishing order. Each component
    // must toggle as a whole because its members require one another.
    let mut visited = BTreeSet::new();
    let mut finish = Vec::new();
    for root in links.keys() {
        if !visited.insert(root) {
            continue;
        }
        let mut stack = vec![(root, links[root].iter())];
        while let Some((_, neighbours)) = stack.last_mut() {
            if let Some(next) = neighbours.next() {
                if visited.insert(next) {
                    stack.push((next, links[next].iter()));
                }
            } else {
                finish.push(stack.pop().expect("stack has a current node").0);
            }
        }
    }
    let mut reverse: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (owner, targets) in links {
        for target in targets {
            reverse.entry(target).or_default().push(owner);
        }
    }
    let mut units = Links::new();
    for root in finish.into_iter().rev() {
        if !visited.remove(root) {
            continue;
        }
        let mut members = BTreeSet::from([root.clone()]);
        let mut queue = vec![root];
        while let Some(node) = queue.pop() {
            for &other in reverse.get(node).into_iter().flatten() {
                if visited.remove(other) {
                    members.insert(other.clone());
                    queue.push(other);
                }
            }
        }
        units.insert(
            members.first().expect("unit includes root").clone(),
            members,
        );
    }
    units
}
