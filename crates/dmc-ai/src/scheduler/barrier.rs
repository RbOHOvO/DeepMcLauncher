//! 根据原发射顺序建立多目标依赖和只读并行屏障。

use std::collections::{BTreeMap, BTreeSet};

use super::{AccessMode, TargetKey};

#[derive(Default)]
struct Lane {
    writer: Option<usize>,
    readers: Vec<usize>,
}

/// 按原下标列出每个工具开始前必须结账的工具。
pub(super) fn dependencies<'a>(
    calls: impl IntoIterator<Item = (&'a [TargetKey], AccessMode)>,
) -> Vec<Vec<usize>> {
    let mut lanes = BTreeMap::<&TargetKey, Lane>::new();
    calls
        .into_iter()
        .enumerate()
        .map(|(index, (keys, mode))| {
            let mut dependencies = BTreeSet::new();
            for key in keys {
                let lane = lanes.entry(key).or_default();
                dependencies.extend(lane.writer);
                match mode {
                    AccessMode::ReadOnly => lane.readers.push(index),
                    AccessMode::Mutating => {
                        dependencies.extend(lane.readers.drain(..));
                        lane.writer = Some(index);
                    }
                }
            }
            dependencies.into_iter().collect()
        })
        .collect()
}
