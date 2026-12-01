//! 冻结内置工具的参数 Schema 定义（基础 20 条核心排错与模组工具 + 合并扩展启动器能力）。

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::definitions_launcher;

pub(super) fn schema(properties: &[(&str, Value)], required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties.iter().cloned().collect::<BTreeMap<_, _>>(),
        "required": required,
        "additionalProperties": false
    })
}

fn target_schema(extra: &[(&str, Value)], required: &[&str]) -> Value {
    let mut properties = vec![
        ("instance_id", string("正式实例 ID")),
        ("clone_id", string("隔离副本 ID")),
    ];
    properties.extend_from_slice(extra);
    let mut value = schema(&properties, required);
    value["oneOf"] = json!([{"required": ["instance_id"]}, {"required": ["clone_id"]}]);
    value
}

fn crash_analyze_schema() -> Value {
    let mut value = schema(
        &[
            (
                "run_id",
                string("游戏运行 ID（已知 run_id 时优先定位该次运行）"),
            ),
            (
                "instance_id",
                string("正式实例 ID（无 run_id 时离线分析最新崩溃报告与日志）"),
            ),
            (
                "clone_id",
                string("隔离副本 ID（无 run_id 时离线分析副本最新崩溃报告与日志）"),
            ),
        ],
        &[],
    );
    value["oneOf"] = json!([
        {"required": ["run_id"]},
        {"required": ["instance_id"]},
        {"required": ["clone_id"]}
    ]);
    value
}

pub(super) fn string(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

pub(super) fn count(minimum: u32, description: &str) -> Value {
    json!({"type": "integer", "minimum": minimum, "description": description})
}

pub(super) fn loader_enum() -> Value {
    json!({"type": "string", "enum": ["vanilla", "fabric", "neoforge", "forge", "quilt"]})
}

/// 返回全部冻结内置工具的命令名、中文说明与 JSON Schema（按核心 + 全功能启动器分组汇总）。
pub(super) fn definitions() -> Vec<(&'static str, (&'static str, Value))> {
    let clone = || [("clone_id", string("隔离副本 ID"))];
    let instance = || [("instance_id", string("正式实例 ID"))];
    let run = || ("run_id", string("游戏运行 ID"));
    let path = || ("rel_path", string("实例或副本内的相对路径"));
    let file = || {
        (
            "rel_path",
            string("mods 目录内相对路径，必须以 mods/ 开头（如 mods/example.jar）"),
        )
    };
    let offset = || ("offset_line", count(0, "起始行，从零开始"));
    let limit = || ("limit_lines", count(1, "读取的最大行数"));

    let mut defs = vec![
        (
            "instance.list",
            ("列出正式版本及游戏核心", schema(&[], &[])),
        ),
        (
            "instance.clone",
            (
                "创建默认禁用钩子且不带正式存档的隔离副本",
                schema(&instance(), &["instance_id"]),
            ),
        ),
        (
            "instance.diff_clone",
            (
                "比较副本与正式版本的模组和配置变更",
                schema(&clone(), &["clone_id"]),
            ),
        ),
        (
            "instance.apply_clone",
            (
                "提交选定的副本变更，等待界面确认",
                schema(
                    &[
                        clone()[0].clone(),
                        (
                            "selected_items",
                            json!({"type":"array", "items": string("选中的变更 ID")}),
                        ),
                    ],
                    &["clone_id"],
                ),
            ),
        ),
        (
            "instance.discard_clone",
            ("清理用完的隔离副本", schema(&clone(), &["clone_id"])),
        ),
        (
            "jar.inspect",
            (
                "体检模组、套娃 JAR、前置缺失和加载顺序",
                target_schema(&[], &[]),
            ),
        ),
        (
            "crash.analyze",
            (
                "离线分析指定运行、正式版本或隔离副本的最新崩溃报告与嫌疑模组",
                crash_analyze_schema(),
            ),
        ),
        (
            "content.search",
            (
                "查询 Modrinth / CurseForge(含零密钥 MCIM) / BBSMC 中文站与中文词典，核验模组、整合包、光影、资源包与数据包",
                schema(
                    &[
                        ("query", string("名称、关键词或 slug")),
                        ("mc_version", string("Minecraft 版本")),
                        ("loader", loader_enum()),
                        (
                            "project_type",
                            json!({
                                "type": "string",
                                "enum": ["mod", "modpack", "shader", "resourcepack", "datapack"],
                                "description": "项目类型（默认 mod；查整合包传 modpack）"
                            }),
                        ),
                        (
                            "source",
                            json!({
                                "type": "string",
                                "enum": ["all", "modrinth", "curseforge", "bbsmc"],
                                "description": "来源平台过滤（默认 all；中文社区整合包可含 bbsmc）"
                            }),
                        ),
                        (
                            "category",
                            string("内容分类标签（如 optimization / technology）"),
                        ),
                        (
                            "sort",
                            json!({
                                "type": "string",
                                "enum": ["default", "relevance", "downloads", "updated", "newest", "follows"],
                                "description": "排序方式"
                            }),
                        ),
                        ("offset", count(0, "分页偏移，从零开始")),
                        ("limit", count(1, "最多返回的条数")),
                    ],
                    &["query"],
                ),
            ),
        ),
        (
            "mod.list",
            (
                "列出模组准确 rel_path、mod_id、版本与启停状态（已精简无图标）",
                target_schema(&[], &[]),
            ),
        ),
        (
            "mod.install",
            (
                "安装已核实兼容的 Modrinth / CurseForge 模组版本",
                target_schema(
                    &[
                        (
                            "provider",
                            json!({"type":"string", "enum":["modrinth","curseforge"]}),
                        ),
                        (
                            "project_id",
                            string("已核实的项目 ID（CurseForge 可为 cf:<数字ID>）"),
                        ),
                        ("version_id", string("已核实的版本 / 文件 ID")),
                    ],
                    &["provider", "project_id", "version_id"],
                ),
            ),
        ),
        (
            "mod.toggle",
            (
                "启用或停用一个模组",
                target_schema(
                    &[file(), ("enabled", json!({"type":"boolean"}))],
                    &["rel_path", "enabled"],
                ),
            ),
        ),
        (
            "mod.remove",
            (
                "移除指定模组，正式版本的旧件进入回收区",
                target_schema(&[file()], &["rel_path"]),
            ),
        ),
        (
            "mc.launch",
            ("启动游戏，排错时使用隔离测试副本", target_schema(&[], &[])),
        ),
        (
            "mc.stop",
            ("停止指定的游戏运行", schema(&[run()], &["run_id"])),
        ),
        (
            "log.read",
            (
                "读取已脱敏的游戏运行日志与退出码，支持等待进程结束或就绪",
                schema(
                    &[
                        run(),
                        ("tail_lines", count(1, "从末尾读取的行数")),
                        (
                            "wait_secs",
                            count(
                                0,
                                "可选等待秒数（0-15，进程若提前退出则立即返回），启动游戏后推荐传 8-12 避免频繁轮询",
                            ),
                        ),
                    ],
                    &["run_id"],
                ),
            ),
        ),
        (
            "workspace.read",
            (
                "分页读取沙盒内文本",
                target_schema(&[path(), offset(), limit()], &["rel_path"]),
            ),
        ),
        (
            "workspace.edit",
            (
                "在沙盒内替换唯一精确匹配的一段文本",
                target_schema(
                    &[path(), ("old", string("原文")), ("new", string("替换为"))],
                    &["rel_path", "old", "new"],
                ),
            ),
        ),
        (
            "workspace.search",
            (
                "在沙盒内搜索文本",
                target_schema(
                    &[
                        path(),
                        ("query", string("待查找文本")),
                        ("case_insensitive", json!({"type":"boolean"})),
                    ],
                    &["rel_path", "query"],
                ),
            ),
        ),
        (
            "artifact.read",
            (
                "分页读取或关键词检索当前会话的已脱敏工具产物",
                schema(
                    &[
                        ("artifact_id", string("工具结果给出的产物 ID")),
                        offset(),
                        limit(),
                        (
                            "query",
                            string("可选关键词过滤（不区分大小写，仅返回匹配行并附 0-based 行号）"),
                        ),
                    ],
                    &["artifact_id", "offset_line", "limit_lines"],
                ),
            ),
        ),
        (
            "goal.update",
            (
                "追加目标和当前进度卡",
                schema(
                    &[
                        ("goal", string("当前目标")),
                        ("progress", string("已经完成和接下来要做的事")),
                    ],
                    &["goal", "progress"],
                ),
            ),
        ),
    ];
    defs.extend(definitions_launcher::definitions());
    defs
}
