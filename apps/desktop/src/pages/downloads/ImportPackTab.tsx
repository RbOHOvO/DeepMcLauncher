/** 本地整合包拖放导入页：支持全窗口拖入即导入、自动识别四类整合包元数据、自定义版本名与实时进度取消。 */
import { useRef } from "react";
import { cancelCommandCalls } from "@/api/dmc";
import { ICONS } from "@/assets/icons";
import { useAppStore } from "@/state/store";
import { TaskStrip } from "./DownloadParts";
import {
  cancelModpackImport,
  clearPackOutcome,
  handleDroppedModpack,
  isSupportedPackFile,
  setCustomPackName,
  setManualPackPath,
  startModpackImport,
  useModpackImportState,
} from "./importTracker";
import { cancelCoreInstall } from "./installTracker";
import { FormatTile } from "./Tiles";

const FORMAT_LABELS = {
  modrinth: "Modrinth (.mrpack)",
  curseforge: "CurseForge (.zip)",
  mcbbs: "MCBBS / PCL (.zip)",
  multimc: "MultiMC / Prism (.zip)",
} as const;

export default function ImportPackTab() {
  const { state, navigate, pushToast, refreshAll, setSelectedInstanceId } = useAppStore();
  const pack = useModpackImportState();
  const input = useRef<HTMLInputElement>(null);
  const tasks = [...state.tasks.values()];
  const fileName = pack.path.trim().split(/[\\/]/).pop() ?? "";
  const validExt = isSupportedPackFile(pack.path);
  const detectedFormat = pack.preview
    ? FORMAT_LABELS[pack.preview.format]
    : /\.mrpack$/i.test(fileName) ? "Modrinth (.mrpack)" : /\.zip$/i.test(fileName) ? "ZIP 整合包" : "";
  const nextSeq = String(state.instances.length + 1).padStart(2, "0");
  const bmcl = state.config?.mirrors.bmclapi.enabled ?? true;
  const mojang = state.config?.mirrors.mojang.enabled ?? true;
  const busy = Boolean(pack.active);

  const importHooks = {
    onSuccess: async (report: { instance_id: string }) => {
      await refreshAll();
      setSelectedInstanceId(report.instance_id);
    },
    onToast: (tone: "info" | "success" | "error", message: string, error?: Parameters<typeof pushToast>[0]["error"]) =>
      pushToast({ tone, message, error }),
  };

  function runImportNow() {
    void startModpackImport(importHooks);
  }

  return <div className="split core-layout">
    <section className="d-index" aria-label="本地整合包">
      <div className="bar"><h3>从本地文件导入整合包</h3></div>
      <button type="button" className="pcl-drop" disabled={busy}
        onClick={() => input.current?.click()}>
        <span className="pcl-drop-ico" aria-hidden="true" dangerouslySetInnerHTML={{ __html: ICONS.downloads }} />
        <b>{pack.inspecting ? `正在解析 ${fileName}…` : fileName ? `已载入：${fileName}` : "直接把整合包拖到启动器任意界面即可导入"}</b>
        <span className="micro">{fileName ? "可继续拖入新整合包替换，或在右侧确认开始导入" : "支持从访达 / 资源管理器直接拖入窗口任意位置，自动识别格式、MC 版本与加载器"}</span>
      </button>
      <input type="file" ref={input} hidden aria-label="选择本地整合包" accept=".mrpack,.zip"
        onChange={(e) => {
          const file = e.target.files?.[0];
          if (file) void handleDroppedModpack(file.name, importHooks);
          e.target.value = "";
        }} />
      <div className="pcl-formats">
        <div className="pcl-fmt"><FormatTile kind="modrinth" size={28} /><div><b>Modrinth</b><span className="mono muted">.mrpack 格式</span></div></div>
        <div className="pcl-fmt"><FormatTile kind="curseforge" size={28} /><div><b>CurseForge</b><span className="mono muted">.zip 整合包</span></div></div>
        <div className="pcl-fmt"><FormatTile kind="pcl" size={28} /><div><b>MCBBS / MultiMC</b><span className="mono muted">通用压缩包</span></div></div>
      </div>
      <div className="dl-field dl-pack-input"><label htmlFor="dl-pack-path">本地路径</label>
        <input id="dl-pack-path" value={pack.path} disabled={busy} placeholder="拖入文件自动填充，或手动粘贴 .mrpack / .zip 完整路径"
          onChange={(e) => setManualPackPath(e.target.value)} /></div>
      {pack.path.trim() && !validExt && <p className="notice bad" role="alert">请选择扩展名为 .mrpack 或 .zip 的整合包文件。</p>}
      {pack.inspectError && <p className="notice bad" role="alert">{pack.inspectError}</p>}
      {pack.outcome && <div className={`notice ${pack.outcome.status === "done" ? "good" : pack.outcome.status === "error" ? "bad" : ""}`} role="status">
        <span>{pack.outcome.message}</span>
        {pack.outcome.report && <div className="tools">
          <button type="button" className="btn" onClick={() => { clearPackOutcome(); navigate("versions"); }}>管理版本</button>
          <button type="button" className="btn" onClick={() => { clearPackOutcome(); navigate("home"); }}>回首页启动</button>
        </div>}
      </div>}
    </section>

    <aside className="d-detail" aria-label="整合包导入单与任务队列">
      <div className="dl-head-card">
        <FormatTile kind={pack.preview?.format === "modrinth" ? "modrinth" : pack.preview?.format === "curseforge" ? "curseforge" : "pcl"} size={42} />
        <div>
          <h2>{pack.active ? `正在导入：${pack.active.packName}` : tasks.length ? `活动任务队列 (${tasks.length})` : "整合包导入单"}</h2>
          <span className="micro">{detectedFormat ? `${detectedFormat} · 新建版本 #${nextSeq}` : `将安装为全新独立版本 #${nextSeq}`}</span>
        </div>
      </div>

      {tasks.length > 0 && <div className="scroll">{tasks.map((task) => <TaskStrip key={task.task_id} task={task}
        onCancel={task.label === "instance.import"
          ? cancelModpackImport
          : task.label === "mc.install_instance"
            ? () => {
                if (pack.active) cancelModpackImport();
                else { cancelCoreInstall(); void cancelCommandCalls("mc.install_instance"); }
              }
            : undefined} />)}</div>}

      {pack.preview ? <div className="pack-preview-card">
        <div className="pack-preview-head">
          <b>{pack.preview.name}</b>
          {pack.preview.version && <span className="res-ver-tag mono">{pack.preview.version}</span>}
        </div>
        {pack.preview.summary && <p className="micro pack-summary">{pack.preview.summary}</p>}
        <div className="dl-spec-grid">
          <div className="dl-spec-cell"><span>游戏版本</span><b className="mono">{pack.preview.mc_version}</b></div>
          <div className="dl-spec-cell"><span>模组加载器</span><b className="mono">
            {pack.preview.loader === "vanilla" ? "原版" : `${pack.preview.loader.toUpperCase()} ${pack.preview.loader_version}`}
          </b></div>
          <div className="dl-spec-cell"><span>远端下载</span><b className="mono">{pack.preview.remote_file_count} 项</b></div>
          <div className="dl-spec-cell"><span>覆盖文件</span><b className="mono">{pack.preview.override_file_count} 项</b></div>
        </div>
        {pack.preview.skipped_curseforge_files > 0 && <p className="micro pack-cf-hint">
          提示：包含 {pack.preview.skipped_curseforge_files} 个 CurseForge 远端模组清单项；本机将自动解包全部内置文件并补齐游戏核心与加载器。
        </p>}
      </div> : <>
        <p className="dl-kicker">拖放即导入流程</p>
        <div className="dl-steps">
          <div className="dl-step-item"><span className="dl-step-num">01</span><div><b>拖入启动器任意界面</b><small>无需先切到此页，松开鼠标自动识别 .mrpack / .zip</small></div></div>
          <div className="dl-step-item"><span className="dl-step-num">02</span><div><b>自动解包与下载补齐</b><small>解包覆盖配置、下载所需模组并自动安装游戏核心与加载器</small></div></div>
          <div className="dl-step-item"><span className="dl-step-num">03</span><div><b>独立版本即刻可玩</b><small>新建独立版本目录，不影响现有版本与世界存档</small></div></div>
        </div>
        <div className="dl-spec-grid">
          <div className="dl-spec-cell"><span>目标槽位</span><b>版本 #{nextSeq}</b></div>
          <div className="dl-spec-cell"><span>下载通道</span><b>{bmcl ? "BMCLAPI 镜像" : mojang ? "Mojang 官方" : "已暂停"}</b></div>
        </div>
      </>}

      {validExt && <div className="dl-field pack-name-field">
        <label htmlFor="dl-pack-name">新建版本名称</label>
        <input id="dl-pack-name" value={pack.customName} disabled={busy} placeholder="输入版本名称"
          onChange={(e) => setCustomPackName(e.target.value)} />
      </div>}

      <div className="tail">
        {pack.active ? <button type="button" className="btn danger wide" disabled={pack.active.cancelling} onClick={cancelModpackImport}>
          {pack.active.cancelling ? "正在取消并清理…" : "取消导入"}
        </button> : <button type="button" className={validExt ? "cta wide" : "btn-blocked"} disabled={!validExt || pack.inspecting}
          onClick={runImportNow}>
          {pack.inspecting ? "正在解析整合包…" : validExt ? "开始导入整合包" : "拖入整合包到窗口任意位置即可导入"}
        </button>}
      </div>
    </aside>
  </div>;
}
