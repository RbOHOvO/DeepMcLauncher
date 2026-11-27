---
doc_id: readme
title: 设计文档索引与术语约定（v1.0）
phase: [1, 2, 3]
audience: [human, agent]
applies_to_crates: [all]
depends_on: []
status: locked
---

# DeepMinecraft 文档索引

本项目包含 12 份规格文档。参与编码的开发者与 Agent 应先阅读根目录 [AGENTS.md](../AGENTS.md) 中的 8 条全局不变量（`INV-01`–`INV-08`）与模块目录边界，再按负责领域读取对应文档。

## 1. 核心架构概览

1. **无 AI 独立可用**：`dmc-core` 不包含任何 AI 依赖。未配置 API Key 时，跨平台启动（Windows / macOS / Linux）、多渠道多账号登录、5 大加载器安装、0ms 中文搜索、3 层 Jar-in-Jar 体检、确定性前置补齐、15 条离线崩溃规则、脱敏错误包导出与快照回收区全部可用。
2. **4-Crate 极简结构**：`dmc-core`、`dmc-ai`、`dmc-cli`、`apps/desktop`。桌面端直接内嵌 Rust 核心，同时监听 `127.0.0.1` 随机端口供 `dmc` CLI 联动；桌面未启动时 CLI 通过排他锁直调内嵌 `dmc-core`。
3. **内置 AI 工作台**：`dmc-ai` 以项目（`管理所有` / `启动器本体` / 各独立版本）组织多会话，结合提示词预设、只追加 JSONL 记录与物理隔离测试副本（不含 `saves/`、默认禁用 `[hooks]`）完成排查、验证与变更交付。

## 2. 按模块阅读路径

| 负责模块 | 必读文档 |
| :--- | :--- |
| 全局与里程碑规划 | [DESIGN.md](./DESIGN.md)、[ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md) |
| 存储与安全（`dmc-core/{storage,security}`） | [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md)、[STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) |
| 下载、登录、Java、启动（`dmc-core/{net,auth,java,mc}`） | [ECOSYSTEM.md](./ECOSYSTEM.md)、[STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) |
| 体检、中文搜索、离线崩报（`dmc-core/content`） | [INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md)、[ECOSYSTEM.md](./ECOSYSTEM.md) |
| 命令行与本机接口（`dmc-cli`） | [PROTOCOL.md](./PROTOCOL.md)、[STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) |
| 内置 AI 工作台（`dmc-ai`） | [HARNESS_SPEC.md](./HARNESS_SPEC.md)、[WORKFLOWS.md](./WORKFLOWS.md) |
| 桌面界面（`apps/desktop`） | [GUI_SPEC.md](./GUI_SPEC.md)、[PROTOCOL.md](./PROTOCOL.md) |

## 3. 文档目录

| 编号 | 文档 | 内容摘要 | 阶段 |
| :--- | :--- | :--- | :--- |
| 01 | [DESIGN.md](./DESIGN.md) | 架构总纲、技术选型、安全边界、功能清单与 M1–M3 验收标准 | 全局 |
| 02 | [GUI_SPEC.md](./GUI_SPEC.md) | 新构成主义视觉规范、左侧 5 页导航壳、多色可动矢量壁纸、多账号与助手交互 | P1 / P2 |
| 03 | [WORKFLOWS.md](./WORKFLOWS.md) | 副本排错、整合包规划、日常模组推荐与配置的执行流程 | P1 / P2 |
| 04 | [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) | 4-Crate 依赖方向、4 个核心 Trait、配置开关、UI Slot 与 Phase 3 MCP 边界 | P1 / P3 |
| 05 | [PROTOCOL.md](./PROTOCOL.md) | Tauri 直通、本机 HTTP JSON/SSE 接口、L1–L3 风控与 `dmc` CLI 规范 | P1 |
| 06 | [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) | 双根目录、`instance.toml` 单源真值、SQLite 4 表 + FTS5、隔离副本与 5 出口脱敏 | P1 |
| 07 | [HARNESS_SPEC.md](./HARNESS_SPEC.md) | 项目化多会话、提示词预设、JSONL 续跑、思考链回放、确定性前缀、`artifact.read` 与撤回锚点 | P1 / P2 |
| 08 | [INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md) | 4 大加载器元数据解析、3 层防炸弹套娃体检、确定性补前置、15 条离线规则与脱敏 ZIP | P1 |
| 09 | [ECOSYSTEM.md](./ECOSYSTEM.md) | 多渠道多账号登录、Java 25/Rosetta 匹配、BMCLAPI 合规、中文词典与双程序更新 | P1 |
| 10 | [SERVER_SYNC_SPEC.md](./SERVER_SYNC_SPEC.md) | 服务器整合包同步清单协议与伴生工具 `DeepMcServerSync` | P2 |
| 11 | [SAVE_GIT_SPEC.md](./SAVE_GIT_SPEC.md) | 区块级存档版本管理（SaveGit）：`.mca` 零解压切片、64 MiB Packfile 与单区块恢复 | P2 |
| 12 | [ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md) | Phase 1 的 M1 / M2 / M3 里程碑拆分、模块分工与必测反例 | P1 |

## 4. 核心术语表

| 术语 | 定义 |
| :--- | :--- |
| **`instance` ↔「版本」** | 前后端命名边界：中文界面统一称「版本」；后端代码、协议命令（`instance.*`）、字段（`instance_id`）和目录（`instances/`）统一使用 `instance`，与官方游戏版本号 `mc_version` 区分。 |
| **4-Crate 结构** | `dmc-core`（核心引擎，零 AI 依赖）、`dmc-ai`（AI 工作台）、`dmc-cli`（命令行）、`apps/desktop`（Tauri v2 桌面端）。 |
| **物理隔离副本（Clone）** | 位于 `<DataRoot>/clones/<clone_id>/` 的临时排错目录。macOS/Linux 优先 CoW，Windows 直接拷贝；排除 `saves/` 并默认禁用 `[hooks]`，应用或丢弃后立即删除。 |
| **`pending_op.json`** | 正式实例写入前创建的恢复标记。记录前置快照 ID 与逐项文件指纹，写入完成后删除；异常退出后重开依据此文件恢复或冻结现场。 |
| **Prefix Cache（前缀缓存）** | 固定静态系统提示词与按 `BTreeMap` 字典序规范化的工具定义字节，避免请求前缀变化导致云端 KV Cache 失效。 |
| **`artifact.read`** | 面向超 8–12 KB 外置工具产物的只读分页工具，运行时强绑定当前 `session_id`，禁止跨会话或越界访问。 |
| **Jar-in-Jar（套娃 Mod）** | `.jar` 内嵌子模块（如 `META-INF/jars/`）。体检器限制最多 3 层递归、64 MiB 解压与 4,096 条条目上限。 |
| **SaveGit** | 面向 `.mca` 区域文件的区块级去重存档仓库，使用 64 MiB 只追加 Packfile，支持分支切换与单区块三件套恢复，不做自动 Merge。 |
