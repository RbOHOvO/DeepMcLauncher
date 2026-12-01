//! Versioned built-in player instructions and their allowed session scopes.

use super::{Preset, PresetScope, StoredPreset};

pub(super) fn entries() -> impl Iterator<Item = StoredPreset> {
    use PresetScope::{All, Instance};
    [
        ("crash", "崩溃诊断", Instance, "分析附带运行的 crash.analyze 证据，再用 mc.preflight 和 jar.inspect 核对。仅在隔离副本中修复和试启动，核实症状后展示 instance.diff_clone 供玩家确认。"),
        ("conflict", "模组排冲", Instance, "读取依赖和渲染器体检结果，用已安装构件的元数据核实嫌疑项，仅在隔离副本中尝试有证据支持的最小改动。"),
        ("perf", "性能调优", All, "报告 JVM、堆内存、渲染器和 tick 耗时证据，标出缺失的测量。每次副本试验只改变一项参数，帧率结论必须有实测数据。"),
        ("bisect", "副本二分排查", Instance, "复用当前分支绑定的隔离副本或创建副本，先复现基线。用 mod.bisect 的 status 恢复中断的试验，再按 start、启动、观察、record 循环缩小范围。结束后 reset 还原掩码，再验证实际修复。"),
        ("pack", "整合包规划", All, "只读规划整合包，按性能、玩法、工具与资源分类。用 content.search、content.get_project 和 content.list_versions 核实兼容发布，列出受限来源的手动下载项，提交待确认蓝图。"),
        ("migrate", "版本迁移规划", All, "盘点当前版本，比较目标加载器、Java 与模组发布可用性，规划独立的目标版本。标出存档复制和外部路径操作，交由玩家通过启动器执行。"),
    ].into_iter().map(|(cmd, name, scope, template)| StoredPreset {
        preset: Preset {
            id: format!("builtin.{cmd}"),
            cmd: cmd.into(),
            name: name.into(),
            system_template: template.into(),
            scope,
        },
        template_revision: 1,
    })
}
