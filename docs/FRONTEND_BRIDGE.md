---
doc_id: frontend-bridge
title: 前端联调对接手册与 TypeScript 契约（Tauri v2 ↔ DesktopBridge）
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, desktop]
depends_on: [protocol, gui-spec, harness-spec]
status: locked
---

# DeepMinecraft 前端联调对接手册（Tauri v2 ↔ Rust 后端）

> 🧭 导航：[返回总目录与名词词典](./README.md) · [桌面直通与 CLI 协议](./PROTOCOL.md) · [软件界面规格](./GUI_SPEC.md)
>
> **⚡ 30 秒看懂本篇**：
> * **极简 4 处胶水即可接通全套后端**：Rust 侧已做好开箱即用的 `dmc_ai::DesktopBridge`；未来 `apps/desktop/src-tauri` 只需挂 **3 个 Tauri 命令**（`dmc_call`、`dmc_resolve_l3_approval`、`dmc_resolve_ai_feedback`）+ **1 个事件转发协程**（订阅 `EventBus` → `app.emit("dmc:event", ...)`），全部 **82 条后端能力**（71 条 `dmc-core` 零 AI 核心命令 + 11 条 `dmc-ai` 桌面命令）立即可用！
> * **物理不可伪造 L3 红框（守住 `INV-03`）**：`dmc_resolve_l3_approval` 与 `dmc_resolve_ai_feedback` 仅作为 Tauri 进程内命令暴露，绝不进入 `dmc_call` 或本机 HTTP `/v1/call`；外部 `dmc` CLI 触发 L3 时会复用同一个桌面红框弹窗。
> * **命名边界铁律（守住 `INV-02`）**：前端中文界面统一展示为 **「版本」**，调用后端所有命令、字段与事件载荷统一保持 **`instance` / `instance_id`** 不变。

---

## 1. `apps/desktop/src-tauri` 最小 Rust 接入模板（约 60 行）

桌面壳只需依赖工作区内的 `dmc-core` 与 `dmc-ai`（如需顺手起本机 `127.0.0.1` CLI HTTP/SSE 服务，可将 `crates/dmc-cli/src/local_api.rs` 同构三端点路由挂载到 `bridge.local_http_dispatcher()`）：

```rust
use std::sync::Arc;
use dmc_ai::{DesktopBridge, FeedbackDecision};
use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, CallRequest, CallResponse, L3Decision, TAURI_EVENT_NAME};
use serde_json::Value;
use tauri::{AppHandle, Emitter, State};
use tokio_util::sync::CancellationToken;

pub struct DesktopState {
    pub bridge: DesktopBridge,
}

/// 1. 万能指令入口：统一受理 71 条 dmc-core 命令 + 11 条 ai.* 桌面命令
#[tauri::command]
pub async fn dmc_call(
    state: State<'_, DesktopState>,
    command: String,
    params: Option<Value>,
    confirm_token: Option<String>,
) -> CallResponse {
    let req = CallRequest {
        command,
        params: params.unwrap_or_else(|| Value::Object(Default::default())),
        confirm_token,
    };
    match state.bridge.invoke_desktop(req, CancellationToken::new()).await {
        Ok(result) => CallResponse::success(result),
        Err(err) => CallResponse::failure(err),
    }
}

/// 2. 进程内专属 L3 60 秒红框审批决议（严禁暴露给本机 HTTP！）
#[tauri::command]
pub fn dmc_resolve_l3_approval(
    state: State<'_, DesktopState>,
    request_id: String,
    decision: L3Decision, // "Approved" | "Denied" | "Timeout"（按 Rust 序列化或自定义小写映射）
) -> Result<bool, String> {
    state
        .bridge
        .resolve_l3_approval(&request_id, decision)
        .map_err(|e| e.message)
}

/// 3. 进程内专属 AI 交互卡片反馈（L2 确认卡 / 蓝图卡 / Diff 勾选卡 / 60 轮熔断卡）
#[tauri::command]
pub fn dmc_resolve_ai_feedback(
    state: State<'_, DesktopState>,
    request_id: String,
    decision: FeedbackDecision, // "approved" | "denied" | "timeout" | "cancelled" | "interrupted"
    selected_items: Option<Vec<String>>,
) -> Result<bool, String> {
    state
        .bridge
        .resolve_ai_feedback(&request_id, decision, selected_items)
        .map_err(|e| e.message)
}

/// 4. 应用启动钩子：初始化 AppCore + DesktopBridge，并转发全部高频事件到前端 "dmc:event"
pub fn bootstrap_backend(app: &AppHandle) -> Result<DesktopState, Box<dyn std::error::Error>> {
    let paths = FsPaths::detect()?;
    let core = Arc::new(AppCore::open(paths)?);
    let bridge = DesktopBridge::new(Arc::clone(&core));

    let mut rx = core.events().subscribe();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        while let Ok(envelope) = rx.recv().await {
            let _ = handle.emit(TAURI_EVENT_NAME, &envelope);
        }
    });

    // 如需同步为外部 `dmc` CLI 开放本机 HTTP/SSE：
    // 使用 `bridge.local_http_dispatcher()` 挂起 `127.0.0.1:0` 三端点服务并写 0600 `api.json`。
    Ok(DesktopState { bridge })
}
```

> **提示**：前端需要精确校验任意一条命令的完整参数 JSON Schema 时，可随时在终端运行 `cargo run -q -p dmc-cli -- schema` 导出 71 条核心命令的确定性 JSON Schema，或在 Rust 侧调用 `dmc_ai::export_desktop_command_schemas(None)` 一次导出全部 **82 条**（含 11 条 `ai.*`）。

---

## 2. 全部 82 条可用后端指令速查表（按前端页面分组）

> 风险列说明：`L1` 直接执行 · `L2` 需确认/口令 · `L3` 必弹桌面 60s 红框 · `动态` 按目标路径/字段实时判级 · `沙盒` 限实例玩家白名单目录（硬拒 `saves/` 与 `instance.toml`）。

### 2.1 首次引导、全局设置、磁盘与回收区（10 条）
| 指令 ID | 风险 | 对应页面与用途 |
| :--- | :---: | :--- |
| `app.status` | L1 | 读取运行能力与 UI Slot 开关快照（控制顶栏 `[助手]` 显隐） |
| `system.disk_space` | L1 | 首次引导与存储页：列出各磁盘挂载点剩余/总容量、双根目录与回收区占用 |
| `config.get` / `config.schema` | L1 | 读取当前全局 `config.toml` 或配置 Schema |
| `config.update` | 动态 | 增量更新外观/网络/镜像设置（改代理进 L2，切 `data_root` 进 L3，禁止经此口覆写账号/AI Key） |
| `config.set_mirror_enabled` | L1 | 设置页一键开关 BMCLAPI / 官方源（关 BMCLAPI 毫秒级掐断镜像在途连接切官方源） |
| `config.set_proxy_credentials` | L2 | 将代理账密加密写入 `credentials.enc` 并注册全局脱敏（绝不回显密码） |
| `trash.list` | L1 | 快照与回收区页：列出回收区条目、已用字节与 `2 GiB / 14 天` 配额 |
| `trash.evict` | L1 | 手动触发回收区淘汰（优先清远端有源包，死保绝版本地 Mod） |

### 2.2 三类账号管理（10 条）
| 指令 ID | 风险 | 对应页面与用途 |
| :--- | :---: | :--- |
| `auth.list` / `auth.set_default` / `auth.remove` | L1 | 列出账号与全局默认号、切换默认号、删除账号及清理加密凭据 |
| `auth.create_offline` | L1 | 新建离线账号（支持自定义 UUID） |
| `auth.login_microsoft_browser` | L1 | 微软正版一键弹浏览器 PKCE 回环登录 |
| `auth.start_microsoft_device` / `auth.poll_microsoft_device` | L1 | 微软 8 位设备码登录（`start` 只返 `user_code` + `device_handle_id`，不泄原始 `device_code`） |
| `auth.yggdrasil_presets` / `auth.parse_yggdrasil_shortcut` | L1 | 外置登录内置皮肤站预设列表 + 拖拽 `authlib-injector:yggdrasil-server:...` 快捷链接解析 |
| `auth.login_yggdrasil` | L1 | 外置皮肤站账密登录并加密落盘（密码全程脱敏） |

### 2.3 Java 运行时、核心安装与游戏启动（11 条）
| 指令 ID | 风险 | 对应页面与用途 |
| :--- | :---: | :--- |
| `java.scan` / `java.list` | L1 | 扫描并列出本机与共享池可用 Java（主版本、架构、路径） |
| `java.match` | L1 | 按 `mc_version` 动态匹配推荐 Java（至 MC 26.1 / Java 25 及 Apple Silicon Rosetta 2 状态） |
| `java.install` | L1 | 从 Adoptium 自动下载校验并安全解压 Java 到共享池 |
| `mc.list_versions` / `mc.list_loader_versions` | L1 | 资源下载 → MC 核心页：拉取原版清单与 5 大加载器版本列表 |
| `mc.install_instance` | L1 | 下载校验缺失游戏本体/库/资源至共享池（实时推 100ms `task.progress_batch`） |
| `mc.launch` / `mc.stop` | 动态 / L1 | 启动游戏（自定义 Java/JVM 参数进 L3 并在红框展示真实参数）；优雅停机 |
| `mc.export_script` | 动态 | 导出脱敏 `.sh`/`.bat` 启动脚本（预览文本 L1；写宿主机文件进 L3） |
| `mc.subdir` | L1 | 快捷开目录：返回经过安全校验的 `mods`/`config`/`saves`/`logs`/`screenshots` 等真实路径 |

### 2.4 版本管理、隔离副本、快照、存档与工作区（22 条）
| 指令 ID | 风险 | 对应页面与用途 |
| :--- | :---: | :--- |
| `instance.list` / `instance.get` | L1 | 版本海报库与单版本概览（含损坏实例容错诊断） |
| `instance.create` / `instance.update` | 动态 | 新建或更新版本配置（涉及 `[hooks]` 升 L2） |
| `instance.delete` | **L3** | 永久删除正式版本（必弹 60s 红框） |
| `instance.clone` / `instance.diff_clone` / `instance.apply_clone` / `instance.discard_clone` | L1 | 物理隔离副本创建、三方差异对比、勾选应用（用完即焚）与丢弃 |
| `snapshot.list` / `snapshot.create` / `snapshot.preflight` / `snapshot.rollback` / `snapshot.recover_pending_op` | L1 | 轻快照时间线、手动快照、回滚缺失预检、回滚与中断 `pending_op.json` 安全恢复 |
| `saves.list` / `saves.backup` | L1 | 存档列表与一键 ZIP 备份 |
| `saves.restore` / `saves.delete` | **L3** | 还原或永久删除正式存档（必弹 60s 红框） |
| `workspace.list` / `read` / `write` / `edit` / `delete` / `search` | 沙盒 | 编辑 `.dmc/PROJECT.md` 与配置文件（支持可选 `clone_id`；硬拒 `saves/` 与 `instance.toml`） |

### 2.5 模组市场、体检、0 AI 维护与离线崩报（18 条）
| 指令 ID | 风险 | 对应页面与用途 |
| :--- | :---: | :--- |
| `content.search_zh` / `content.search` | L1 | 0 毫秒中文/拼音词典反查（如 `机械动力`/`钠`/`jxdl`）+ Modrinth 市场聚合与 MC 百科链接 |
| `content.get_project` / `content.list_versions` | L1 | 资源下载页右侧滑出详情与兼容版本列表 |
| `jar.inspect` | L1 | 3 层套娃防炸弹体检（支持可选 `clone_id` 与 `compact` 紧凑视图） |
| `mod.list` / `mod.install` / `mod.toggle` / `mod.remove` | L1 | 模组列表、单包安装、启停与移入回收区（均支持可选 `clone_id`） |
| `mod.plan_missing_deps` / `mod.install_missing_deps` | L1 | 0 AI 唯一无歧义一键补前置（多项目重名自动留给玩家手选） |
| `mod.plan_updates` / `mod.batch_update` | L1 | 0 AI 批量检查与更新模组（旧包自动进回收区） |
| `log.read` | L1 | 读取指定 `run_id` 已脱敏日志尾段 |
| `crash.analyze` | L1 | 15 条 PCL2 级离线崩溃规则 + 堆栈反查高度嫌疑 Mod（支持可选 `clone_id`） |
| `crash.export_bundle` | **L3** | 导出黄金四件套全脱敏 `.zip` 到指定宿主机路径 |
| `artifact.read` | L1 | 分页读取当前会话超 10 KiB 外置脱敏大产物（单页 `32 KiB` / 单行 `4 KiB` 硬上限） |

### 2.6 桌面专属内置 AI 工作台（11 条，经 `DesktopBridge` 直通）
| 指令 ID | 风险 | 对应页面与用途 |
| :--- | :---: | :--- |
| `ai.profile_list` / `ai.profile_upsert` / `ai.profile_delete` / `ai.profile_test` | L1 | 设置页管理 DeepSeek / OpenAI / Ollama 档案（密钥单向入箱，`list` 只返 `has_api_key`）与一键测通 |
| `ai.session_list` / `ai.session_open` / `ai.session_fork` | L1 | 会话列表、打开/新建会话（自动闭合闪退悬空调用并返回 `can_undo`）、历史任意步分叉 |
| `ai.send_message` / `ai.cancel` | 动态 / L1 | 驱动流式对话与工具屏障循环（实时推 `ai.stream_delta`）、无损取消生成 |
| `ai.undo_turn` | L1 | 点击消息底部「↩ 撤回本次修改」（单写锁内复核修订号与磁盘指纹，遇手改自动变灰） |
| `ai.evaluate_clone_diff_card` | L1 | 玩家在副本 Diff 卡片勾选/取消勾选文件时实时求值（少选任意项立刻降级琥珀黄警示条） |

---

## 3. 7 个实时推送事件频道（统一监听 Tauri `"dmc:event"`）

Tauri v2 禁止外层事件名带 `.`，前端只需全局注册一次 `listen<DmcEventEnvelope>("dmc:event", ...)`，按 `event.payload.topic` 分发：

| `topic` | 频率 / 触发时机 | 前端消费处 |
| :--- | :--- | :--- |
| `task.progress_batch` | 至多每 **100ms** 聚合推送一帧 | 顶栏任务胶囊、启动大按钮斜线进度条、资源下载页 |
| `mc.log_batch` | 每 **50ms** 批打包已脱敏日志（带 `dropped_frames`） | 实时日志页 **5,000 行环形虚拟滚动** |
| `mc.process_state` | `STARTING` / `RUNNING` / `EXITED` 瞬间立即推送 | 启动按钮计时、版本卡运行角标、崩溃横幅自动弹出 |
| `app.capabilities` | 配置与功能开关变化时立即推送 | 动态挂载/隐藏 5 个 UI Slot（如顶栏 `[助手]` 入口） |
| `ai.stream_delta` | AI 思考链、正文、工具调用与用量/缓存命中实时流 | 右侧助手抽屉轨迹流与顶栏 `CTX xx% · CACHE xx%` |
| `desktop.l3_approval_requested` | 桌面端或外部 `dmc` CLI 命中 L3 时立即推送 | 屏幕正中 **60 秒倒计时红框模态窗**（调 `dmc_resolve_l3_approval` 回复） |
| `ai.feedback_requested` | AI 触发 L2 确认卡 / 蓝图卡 / Diff 卡 / 60 轮熔断卡时推送 | 对话流内结构化交互卡片（调 `dmc_resolve_ai_feedback` 回复） |

---

## 4. 开箱即用的 TypeScript 类型契约（可直接复制到 `apps/desktop/src/api/dmc.ts`）

```ts
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export const TAURI_EVENT_NAME = "dmc:event" as const;

export type ErrorCode =
  | "INVALID_PARAMS"
  | "NOT_FOUND"
  | "PROCESS_NOT_FOUND"
  | "NETWORK_ERROR"
  | "HASH_MISMATCH"
  | "DISK_FULL"
  | "AUTH_FAILED"
  | "CREDENTIALS_INSECURE_PERMISSIONS"
  | "INSTANCE_BUSY"
  | "CLONE_BASE_CONFLICT"
  | "ROLLBACK_MISSING_FILES"
  | "DEP_CONFLICT"
  | "PAUSED_NO_MIRROR"
  | "SANDBOX_VIOLATION"
  | "CONFIRMATION_REQUIRED"
  | "GUI_NOT_CONNECTED"
  | "APPROVAL_DENIED"
  | "APPROVAL_TIMEOUT"
  | "CANCELLED"
  | "INTERRUPTED"
  | "INTERNAL_ERROR";

export interface DmcError {
  code: ErrorCode;
  message: string;
  retryable: boolean;
  hint?: string;
}

export interface CallResponse<T = unknown> {
  ok: boolean;
  result?: T;
  error?: DmcError;
}

export type DmcEventTopic =
  | "task.progress_batch"
  | "mc.log_batch"
  | "mc.process_state"
  | "app.capabilities"
  | "ai.stream_delta"
  | "desktop.l3_approval_requested"
  | "ai.feedback_requested";

export interface DmcEventEnvelope<T = unknown> {
  topic: DmcEventTopic | string;
  payload: T;
}

export interface DesktopL3ApprovalEvent {
  request_id: string;
  channel: "desktop_ui" | "local_http_api" | "offline_cli";
  command: string;
  target_summary: string;
  risk_summary: string;
  fixed_timeout_secs: number; // 服务端硬性上限 60
}

export type L3Decision = "Approved" | "Denied" | "Timeout";

export type FeedbackDecision =
  | "approved"
  | "denied"
  | "timeout"
  | "cancelled"
  | "interrupted";

export interface TurnSnapshotRef {
  turn_id: string;
  snapshot_id: string;
  instance_id: string;
  base_rev: number;
  last_rev: number;
  interrupted_by_external_write: boolean;
  target_fingerprints: Record<string, string | null>;
}

/** 统一调用任意后端命令（71 条核心 + 11 条 ai.*），失败时直接抛出结构化 DmcError */
export async function dmcCall<T = unknown>(
  command: string,
  params: Record<string, unknown> = {},
  confirmToken?: string,
): Promise<T> {
  const resp = await invoke<CallResponse<T>>("dmc_call", {
    command,
    params,
    confirmToken: confirmToken ?? null,
  });
  if (!resp.ok || resp.error) {
    throw resp.error ?? {
      code: "INTERNAL_ERROR",
      message: "未知后端响应错误",
      retryable: false,
    };
  }
  return resp.result as T;
}

/** 仅限 L3 60 秒红框弹窗点击确认/拒绝时调用 */
export function resolveL3Approval(
  requestId: string,
  decision: L3Decision,
): Promise<boolean> {
  return invoke<boolean>("dmc_resolve_l3_approval", { requestId, decision });
}

/** 仅限 AI 聊天流交互卡片点击确认/勾选/取消时调用 */
export function resolveAiFeedback(
  requestId: string,
  decision: FeedbackDecision,
  selectedItems?: string[],
): Promise<boolean> {
  return invoke<boolean>("dmc_resolve_ai_feedback", {
    requestId,
    decision,
    selectedItems: selectedItems ?? null,
  });
}

/** 全局订阅后端统一事件流（返回取消订阅函数） */
export function subscribeDmcEvents(
  handler: (envelope: DmcEventEnvelope) => void,
): Promise<UnlistenFn> {
  return listen<DmcEventEnvelope>(TAURI_EVENT_NAME, (evt) => handler(evt.payload));
}
```
