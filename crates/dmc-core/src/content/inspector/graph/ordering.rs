//! 在加载顺序图中还原有向环。依赖双方可以同时存在并互相要求，只有 Ordering
//! 的先后约束互相矛盾才会阻止排序（INV-08）。

use super::{InspectionAnomaly, Node};
use std::collections::BTreeSet;

/// 显式记录 DFS 活动路径，避免大型整合包耗尽调用栈；回到活动节点时才报告环。
pub(super) fn detect_cycles(
    edges: &[BTreeSet<usize>],
    nodes: &[Node<'_>],
    anomalies: &mut Vec<InspectionAnomaly>,
) {
    let (mut positions, mut visited) = (vec![None; nodes.len()], vec![false; nodes.len()]);
    for root in 0..nodes.len() {
        if std::mem::replace(&mut visited[root], true) {
            continue;
        }
        positions[root] = Some(0);
        let mut stack = vec![(root, edges[root].iter())];
        while let Some((current, next)) = stack.last_mut() {
            let Some(&target) = next.next() else {
                positions[*current] = None;
                stack.pop();
                continue;
            };
            if let Some(position) = positions[target] {
                let cycle = stack[position..]
                    .iter()
                    .map(|&(node, _)| node)
                    .chain([target])
                    .map(|node| nodes[node].location.clone())
                    .collect();
                anomalies.push(InspectionAnomaly::OrderingCycle { cycle });
            } else if !std::mem::replace(&mut visited[target], true) {
                positions[target] = Some(stack.len());
                stack.push((target, edges[target].iter()));
            }
        }
    }
}
