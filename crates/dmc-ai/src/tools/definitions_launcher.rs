//! 扩展启动器全能力的一等冻结工具定义（版本创建/安装/市场直装 + 受策略监管的通用指令查询与派发）。

use serde_json::{json, Value};

use super::definitions::{count, loader_enum, schema, string};

fn object(description: &str) -> Value {
    json!({"type": "object", "description": description})
}

fn boolean(description: &str) -> Value {
    json!({"type": "boolean", "description": description})
}

/// 返回 12 条扩展一等冻结工具（版本全生命周期、核心与加载器管理、整合包/资源直装、受监管通用启动器能力）。
pub(super) fn definitions() -> Vec<(&'static str, (&'static str, Value))> {
    vec![
        (
            "instance.get",
            (
                "读取单个版本的完整配置（不含敏感凭据）",
                schema(&[("instance_id", string("目标版本 ID"))], &["instance_id"]),
            ),
        ),
        (
            "instance.create",
            (
                "创建新的独立游戏版本（含钩子脚本时强制 L2 确认）",
                schema(
                    &[
                        ("id", string("新版本 ID（仅字母、数字、下划线或短横线）")),
                        ("name", string("版本展示名称")),
                        ("mc_version", string("Minecraft 版本号（如 1.21.1）")),
                        ("loader", loader_enum()),
                        (
                            "loader_version",
                            string("选定的加载器版本号（原版可留空）"),
                        ),
                        (
                            "hooks",
                            object("可选启动前/退出后命令钩子（非空强制 L2 确认）"),
                        ),
                    ],
                    &["id", "name", "mc_version"],
                ),
            ),
        ),
        (
            "instance.update",
            (
                "更新版本配置（名称/分组/收藏/内存/窗口/Java/加载器；改钩子或自定义 Java 强制确认）",
                schema(
                    &[
                        ("instance_id", string("目标版本 ID")),
                        ("name", string("版本展示名称")),
                        ("group", string("分组名")),
                        ("starred", boolean("是否收藏")),
                        ("icon", string("图标标识")),
                        ("game", object("可选完整 GameSpec（mc_version/loader/loader_version）")),
                        (
                            "runtime",
                            object("可选 RuntimeSpec（java_mode/memory_mode/max_memory_mb/窗口等）"),
                        ),
                        ("account", object("可选账号绑定覆盖配置")),
                        ("hooks", object("可选启动/退出钩子（修改强制 L2 确认）")),
                        ("mutation_rev", count(0, "可选乐观锁预期修订号")),
                    ],
                    &["instance_id"],
                ),
            ),
        ),
        (
            "mc.list_versions",
            (
                "拉取 Minecraft 官方/镜像版本目录清单",
                schema(
                    &[
                        ("include_snapshots", boolean("是否包含快照与远古版本")),
                        ("force_refresh", boolean("是否绕过缓存强制刷新")),
                    ],
                    &[],
                ),
            ),
        ),
        (
            "mc.list_loader_versions",
            (
                "查询指定 Minecraft 版本的可用模组加载器版本列表",
                schema(
                    &[
                        ("mc_version", string("Minecraft 版本号（如 1.21.1）")),
                        ("loader", loader_enum()),
                        ("force_refresh", boolean("是否绕过缓存强制刷新")),
                    ],
                    &["mc_version", "loader"],
                ),
            ),
        ),
        (
            "mc.install_instance",
            (
                "下载并校验版本缺失的核心、依赖库、加载器与资源文件至共享池",
                schema(
                    &[
                        ("instance_id", string("目标版本 ID")),
                        ("download_assets", boolean("是否补齐散列游戏资源对象（默认 true）")),
                    ],
                    &["instance_id"],
                ),
            ),
        ),
        (
            "mc.change_loader",
            (
                "为已安装版本安装、切换或升级模组加载器（或退回原版）并补齐依赖",
                schema(
                    &[
                        ("instance_id", string("目标版本 ID")),
                        ("loader", loader_enum()),
                        ("loader_version", string("目标加载器版本（原版留空）")),
                        ("install_core", boolean("变更后立即补齐依赖与处理器（默认 true）")),
                    ],
                    &["instance_id", "loader"],
                ),
            ),
        ),
        (
            "mc.verify_instance",
            (
                "全量 SHA-1 校验并自动修复版本核心、依赖库、加载器与资源文件",
                schema(
                    &[
                        ("instance_id", string("目标版本 ID")),
                        ("download_assets", boolean("是否同时校验资源对象（默认 true）")),
                    ],
                    &["instance_id"],
                ),
            ),
        ),
        (
            "content.list_versions",
            (
                "列出 Modrinth / CurseForge / BBSMC 项目的兼容发布版本与文件 ID",
                schema(
                    &[
                        ("id_or_slug", string("项目 ID、slug、cf:<数字ID> 或 bbsmc:<ID/slug>")),
                        (
                            "source",
                            json!({"type": "string", "enum": ["modrinth", "curseforge", "bbsmc"]}),
                        ),
                        (
                            "loaders",
                            json!({"type": "array", "items": loader_enum(), "description": "加载器过滤"}),
                        ),
                        (
                            "game_versions",
                            json!({"type": "array", "items": string("MC 版本"), "description": "MC 版本过滤"}),
                        ),
                    ],
                    &["id_or_slug"],
                ),
            ),
        ),
        (
            "content.install",
            (
                "从 Modrinth / CurseForge / BBSMC 一键安装整合包（自动建版补核心；网盘托管包返回外部链接）、模组、资源包、光影包或数据包",
                schema(
                    &[
                        (
                            "content_kind",
                            json!({
                                "type": "string",
                                "enum": ["mod", "modpack", "resourcepack", "shader", "datapack"],
                                "description": "资源类型；modpack 会自动下载并新建独立版本"
                            }),
                        ),
                        ("project_id_or_slug", string("已核实的项目 ID、slug、cf:<数字ID> 或 bbsmc:<ID/slug>")),
                        (
                            "source",
                            json!({"type": "string", "enum": ["modrinth", "curseforge", "bbsmc"]}),
                        ),
                        ("version_id", string("已核实的远端发布版本或文件 ID")),
                        ("instance_id", string("目标版本 ID（安装 modpack 新建版本时可省略）")),
                        ("clone_id", string("可选隔离副本 ID（仅非整合包生效）")),
                        ("name", string("安装整合包时的可选自定义版本名")),
                        ("install_core", boolean("安装整合包后自动补齐游戏核心与加载器（默认 true）")),
                    ],
                    &["content_kind", "project_id_or_slug"],
                ),
            ),
        ),
        (
            "launcher.schema",
            (
                "列出或查询所有受安全策略允许的启动器内置指令与精确参数 Schema（含 Java、存档、快照、回收区、依赖补全、批量更新、账号、配置、导入导出、迁移等）",
                schema(
                    &[
                        ("command", string("可选：查询单条指令的完整 JSON 参数 Schema")),
                        ("prefix", string("可选：按前缀筛选清单（如 java. / saves. / snapshot. / mod. / auth. / config.）")),
                    ],
                    &[],
                ),
            ),
        ),
        (
            "launcher.invoke",
            (
                "在统一安全门禁（规划拦截、L2 确认卡、L3 60s 桌面红框审批与全局脱敏）下调用 launcher.schema 允许的任意启动器指令",
                schema(
                    &[
                        ("command", string("已通过 launcher.schema 核实的启动器指令名")),
                        ("params", object("该指令的参数 JSON 对象（无参时传空对象）")),
                    ],
                    &["command"],
                ),
            ),
        ),
        (
            "web.search",
            (
                "通用联网检索网页（适合查国内整合包出处、GitHub Issue 崩溃排查、Mod 攻略与加载器变更日志）",
                schema(
                    &[
                        ("query", string("搜索关键词")),
                        ("max_results", count(1, "最多返回条数（1-8，默认 5）")),
                    ],
                    &["query"],
                ),
            ),
        ),
        (
            "web.fetch",
            (
                "安全读取指定公网 HTTP(S) 网页正文（受 SSRF 保护，自动提取可读文本并脱敏）",
                schema(
                    &[
                        ("url", string("待读取的公网 http:// 或 https:// 地址")),
                        ("max_chars", count(500, "最多返回的字符数（500-16000，默认 8000）")),
                    ],
                    &["url"],
                ),
            ),
        ),
        (
            "memory.save",
            (
                "持久化保存跨会话全局偏好记忆（global）或指定版本笔记（instance -> .dmc/PROJECT.md），自动脱敏且供后续新会话读取",
                schema(
                    &[
                        (
                            "scope",
                            json!({
                                "type": "string",
                                "enum": ["global", "instance"],
                                "description": "global 写入全局用户偏好；instance 写入指定版本 .dmc/PROJECT.md"
                            }),
                        ),
                        (
                            "instance_id",
                            string("scope=instance 时必填目标版本 ID"),
                        ),
                        (
                            "mode",
                            json!({
                                "type": "string",
                                "enum": ["append", "replace"],
                                "description": "append 追加新条目（自动去重）；replace 覆写精简全文"
                            }),
                        ),
                        ("content", string("Markdown 记忆或笔记正文（严禁写入密钥或密码）")),
                    ],
                    &["scope", "mode", "content"],
                ),
            ),
        ),
    ]
}
