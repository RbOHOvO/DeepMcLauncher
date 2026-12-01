//! 扫描外部 .minecraft 目录并迁移版本至 DeepMinecraft（支持系统默认目录哨兵、原始路径绑定与精确取消）。
import { useCallback, useMemo, useState } from "react";
import { cancelDmcCall, dmcCall, toDmcError, useWindowCallIds } from "@/api/dmc";
import { HostPathButton } from "@/components/HostPathButton";
import type { ExternalMcImportResult, ExternalMcScanResult, ExternalMcVersion, TaskProgressItem } from "@/api/types";
import { useAppActions, useAppSelector, useLiveTasks } from "@/state/store";
import { TaskStrip } from "./DownloadParts";
import { LoaderTile } from "./Tiles";

const DEFAULT_MC_SENTINEL = "__default__";

interface BoundScanResult {
  /** 扫描提交时的原始宿主机输入或 "__default__"，导入时原样回传，避免提交脱敏后的 <USER_HOME>。 */
  requestMcDir: string;
  displayMcDir: string;
  versions: ExternalMcVersion[];
}

function defaultExternalMcDirHint(): string {
  const ua = typeof navigator !== "undefined" ? `${navigator.userAgent} ${navigator.platform}` : "";
  if (/Mac|Darwin/i.test(ua)) return "~/Library/Application Support/minecraft";
  if (/Win/i.test(ua)) return "%APPDATA%\\.minecraft";
  return "~/.minecraft";
}

function formatLoaderLabel(ver: ExternalMcVersion): string {
  if (ver.loader === "vanilla") return "VANILLA";
  return ver.loader_version ? `${ver.loader.toUpperCase()} ${ver.loader_version}` : ver.loader.toUpperCase();
}

export default function ExternalMcImportPanel() {
  const instanceCount = useAppSelector((s) => s.instances.length);
  const { navigate, pushToast, refreshAll, setSelectedInstanceId } = useAppActions();
  const { tasks } = useLiveTasks();
  const ownCallIds = useWindowCallIds();
  const [mcDir, setMcDir] = useState("");
  const [scanning, setScanning] = useState(false);
  const [scanError, setScanError] = useState("");
  const [scanned, setScanned] = useState<BoundScanResult | null>(null);
  const [selectedId, setSelectedId] = useState("");
  const [customName, setCustomName] = useState("");
  const [includeSaves, setIncludeSaves] = useState(true);
  const [installCore, setInstallCore] = useState(true);
  const [importing, setImporting] = useState(false);
  const [outcome, setOutcome] = useState<{ instanceId: string; message: string } | null>(null);

  const versions = scanned?.versions ?? [];
  const selected = versions.find((item) => item.version_id === selectedId) ?? versions[0] ?? null;
  const importTasks = useMemo(
    () => [...tasks.values()].filter((t) => t.label === "instance.import_external_mc"),
    [tasks],
  );
  const nextSeq = String(instanceCount + 1).padStart(2, "0");

  const handleCancelTask = useCallback((task: TaskProgressItem) => {
    if (!task.call_id) return;
    void cancelDmcCall(task.call_id).catch(() => false);
  }, []);

  function changeDirectory(path: string) {
    setMcDir(path);
    setScanned(null);
    setOutcome(null);
    setScanError("");
  }

  function selectVersion(ver: ExternalMcVersion) {
    const verId = ver.version_id ?? "";
    setSelectedId(verId);
    setCustomName(verId);
    setIncludeSaves(ver.saves_count > 0);
    setOutcome(null);
  }

  async function scanDirectory(targetPath?: string) {
    const requestDir = (targetPath ?? mcDir).trim();
    if (!requestDir) { setScanError("请输入或选择外部 .minecraft 目录路径。"); return; }
    setScanning(true);
    setScanError("");
    setOutcome(null);
    try {
      const result = await dmcCall<ExternalMcScanResult>("instance.scan_external_mc", { mc_dir: requestDir });
      setScanned({
        requestMcDir: requestDir,
        displayMcDir: result.mc_dir,
        versions: result.versions,
      });
      if (result.versions.length > 0) selectVersion(result.versions[0]);
      else { setSelectedId(""); setCustomName(""); }
    } catch (failure) {
      const err = toDmcError(failure);
      if (err.code === "APPROVAL_DENIED" || err.code === "APPROVAL_TIMEOUT") {
        pushToast({ tone: "info", message: "已取消扫描外部 .minecraft 目录。" });
      } else {
        setScanError(err.hint ? `${err.message} ${err.hint}` : err.message);
        setScanned(null);
        setSelectedId("");
      }
    } finally {
      setScanning(false);
    }
  }

  async function importSelected() {
    if (!scanned || !selected || importing) return;
    const versionId = (selected.version_id ?? "").trim();
    if (!versionId) return;
    setImporting(true);
    setOutcome(null);
    const targetName = (customName ?? "").trim() || versionId;
    const callId = `ext_mc_import_${crypto.randomUUID()}`;
    try {
      const report = await dmcCall<ExternalMcImportResult>(
        "instance.import_external_mc",
        {
          mc_dir: scanned.requestMcDir,
          version_id: versionId,
          name: targetName,
          include_saves: includeSaves,
          install_core: installCore,
        },
        undefined,
        callId,
      );
      await refreshAll();
      setSelectedInstanceId(report.instance_id);
      const message = `已迁移版本「${report.name}」（复制 ${report.copied_files} 项 · 补齐核心 ${report.downloaded_core_files} 项）`;
      setOutcome({ instanceId: report.instance_id, message });
      pushToast({ tone: "success", message });
    } catch (failure) {
      const err = toDmcError(failure);
      if (err.code === "APPROVAL_DENIED" || err.code === "APPROVAL_TIMEOUT") {
        pushToast({ tone: "info", message: "已暂缓迁移，可随时重新点击「导入选定版本」。" });
      } else if (err.code === "CANCELLED") {
        pushToast({ tone: "info", message: `已取消迁移「${targetName}」。` });
      } else {
        pushToast({ tone: "error", message: `迁移「${targetName}」失败`, error: err });
      }
    } finally {
      setImporting(false);
    }
  }

  return (
    <div className="split core-layout">
      <section className="d-index" aria-label="外部 .minecraft 扫描">
        <div className="bar">
          <h3>扫描已有 .minecraft 目录</h3>
          <button type="button" className="btn ext-preset-btn" disabled={scanning || importing}
            onClick={() => void scanDirectory(DEFAULT_MC_SENTINEL)}>
            默认 .minecraft 目录
          </button>
        </div>

        <form className="ext-path-row" onSubmit={(e) => { e.preventDefault(); void scanDirectory(); }}>
          <input id="dl-ext-mc-dir" value={mcDir} disabled={scanning || importing} spellCheck={false}
            placeholder={`输入 .minecraft 目录路径，例如 ${defaultExternalMcDirHint()}`}
            onChange={(e) => changeDirectory(e.target.value)} />
          <HostPathButton kind="directory" disabled={scanning || importing}
            onPicked={({ path }) => changeDirectory(path)}>浏览目录…</HostPathButton>
          <button type="submit" className="btn pri ext-scan-btn" disabled={scanning || importing || !mcDir.trim()}>
            {scanning ? "扫描中…" : "扫描版本"}
          </button>
        </form>

        {scanError && <p className="notice bad" role="alert">{scanError}</p>}

        <div className="scroll ext-mc-list">
          {!scanned && !scanning && <p className="blank">
            输入外部启动器（官方 / PCL2 / HMCL / Prism）的 `.minecraft` 路径，或点击右上角「默认 .minecraft 目录」开始扫描。
          </p>}
          {scanned && versions.length === 0 && (
            <p className="blank">在 `{scanned.displayMcDir}` 下未发现可迁移的 Minecraft 版本目录。</p>
          )}
          {versions.map((ver) => {
            const isSel = selected?.version_id === ver.version_id;
            return (
              <button type="button" key={ver.version_id} className={`flat ext-mc-row${isSel ? " sel" : ""}`}
                aria-pressed={isSel} disabled={importing} onClick={() => selectVersion(ver)}>
                <LoaderTile loader={ver.loader} size={28} />
                <div className="ext-mc-main">
                  <div className="ext-mc-head">
                    <b>{ver.version_id}</b>
                    <span className="core-badge">{formatLoaderLabel(ver)}</span>
                  </div>
                  <div className="ext-mc-sub mono">
                    <span>MC {ver.mc_version}</span>
                    <span>·</span>
                    <span>{ver.isolated ? "独立版本隔离" : "共享 .minecraft"}</span>
                    {ver.has_config && <span>· 含配置</span>}
                    {ver.has_resourcepacks && <span>· 含资源包</span>}
                    {ver.has_shaderpacks && <span>· 含光影</span>}
                  </div>
                </div>
                <div className="ext-mc-counts mono">
                  <span className="dl-cat-badge">{ver.mods_count} 模组</span>
                  <span className="dl-cat-badge">{ver.saves_count} 存档</span>
                </div>
              </button>
            );
          })}
        </div>
      </section>

      <aside className="d-detail" aria-label="迁移配置单">
        <div className="dl-head-card">
          <LoaderTile loader={selected?.loader ?? "vanilla"} size={42} />
          <div className="dl-head-copy">
            <h2>{selected ? selected.version_id : "外部版本迁移单"}</h2>
            <span className="micro">{selected ? `迁移为全新独立版本 #${nextSeq}` : "扫描并在左侧选定版本后即可迁移"}</span>
          </div>
        </div>

        {importTasks.length > 0 && <div className="scroll">
          {importTasks.map((task) => <TaskStrip key={task.task_id} task={task}
            onCancel={task.call_id && ownCallIds.has(task.call_id) ? handleCancelTask : undefined} />)}
        </div>}

        {selected ? <>
          <div className="dl-spec-grid">
            <div className="dl-spec-cell"><span>游戏版本</span><b className="mono">{selected.mc_version}</b></div>
            <div className="dl-spec-cell"><span>模组加载器</span><b className="mono">{formatLoaderLabel(selected)}</b></div>
            <div className="dl-spec-cell"><span>原目录结构</span><b>{selected.isolated ? "版本隔离" : "共享目录"}</b></div>
            <div className="dl-spec-cell"><span>发现资产</span><b className="mono">{selected.mods_count} 模组 · {selected.saves_count} 存档</b></div>
          </div>

          <div className="dl-field">
            <label htmlFor="dl-ext-name">新建版本名称</label>
            <input id="dl-ext-name" value={customName} disabled={importing} placeholder="输入迁移后的版本名称"
              onChange={(e) => setCustomName(e.target.value)} />
          </div>

          <div className="ext-checks">
            <label className={`ext-check-item${includeSaves ? " sel" : ""}`}>
              <input type="checkbox" checked={includeSaves} disabled={importing}
                onChange={(e) => setIncludeSaves(e.target.checked)} />
              <span>
                <b>同步复制世界存档</b>
                <small>{selected.saves_count > 0 ? `将拷贝 ${selected.saves_count} 个世界存档，保留原目录不动` : "未检测到世界存档，勾选后跳过"}</small>
              </span>
            </label>
            <label className={`ext-check-item${installCore ? " sel" : ""}`}>
              <input type="checkbox" checked={installCore} disabled={importing}
                onChange={(e) => setInstallCore(e.target.checked)} />
              <span>
                <b>自动校验并补齐核心与加载器</b>
                <small>确保依赖库、资源索引与加载器完整，迁移后可直接启动</small>
              </span>
            </label>
          </div>
        </> : <>
          <p className="dl-kicker">无损只读迁移流程</p>
          <div className="dl-steps">
            <div className="dl-step-item"><span className="dl-step-num">01</span><div><b>扫描本地版本目录</b><small>自动识别原版、Fabric、NeoForge、Forge 与 Quilt</small></div></div>
            <div className="dl-step-item"><span className="dl-step-num">02</span><div><b>选择性复制资产</b><small>按需迁入模组、配置、资源包、光影与世界存档</small></div></div>
            <div className="dl-step-item"><span className="dl-step-num">03</span><div><b>原目录零修改</b><small>仅只读拷贝至新版本槽位，不影响原有启动器</small></div></div>
          </div>
        </>}

        {outcome && <div className="notice good" role="status">
          <span>{outcome.message}</span>
          <div className="tools">
            <button type="button" className="btn" onClick={() => navigate("versions")}>管理版本</button>
            <button type="button" className="btn" onClick={() => navigate("home")}>回首页启动</button>
          </div>
        </div>}

        <div className="tail">
          <button type="button" className={selected ? "cta wide" : "btn-blocked"} disabled={!selected || importing}
            onClick={() => void importSelected()}>
            {importing ? "正在迁移外部版本…" : selected ? "导入选定版本" : "请先扫描并选定外部版本"}
          </button>
        </div>
      </aside>
    </div>
  );
}
