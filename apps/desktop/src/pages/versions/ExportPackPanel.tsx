/** 版本管理一键导出整合包面板（支持 Modrinth .mrpack 与 MCBBS / PCL .zip，强制 L3 审批保护）。 */
import { useEffect, useRef, useState } from "react";
import { cancelDmcCall, dmcCall, toDmcError } from "@/api/dmc";
import type { ExportModpackReport, InstanceRecord, ModpackExportFormat } from "@/api/types";
import { resolveActiveAccount } from "@/components/accountHelpers";
import { useAppActions, useAppSelector } from "@/state/store";
import { formatBytes } from "@/utils/format";

interface Props {
  instance: InstanceRecord;
  disabled?: boolean;
  onClose: () => void;
}

function safeFileBase(name: string): string {
  const cleaned = name.trim().replace(/[\\/:*?"<>|]+/g, "-").replace(/\s+/g, "-");
  return cleaned || "deepmc-pack";
}

function swapPathExtension(current: string, nextFormat: ModpackExportFormat): string {
  const trimmed = current.trim();
  const ext = `.${nextFormat}`;
  if (!trimmed) return `~/Desktop/deepmc-pack${ext}`;
  if (/\.(mrpack|zip)$/i.test(trimmed)) return trimmed.replace(/\.(mrpack|zip)$/i, ext);
  return `${trimmed}${ext}`;
}

export default function ExportPackPanel({ instance, disabled, onClose }: Props) {
  const accounts = useAppSelector((s) => s.accounts);
  const { pushToast } = useAppActions();
  const { defaultAccount } = resolveActiveAccount(accounts.accounts, accounts.default_account_id);
  const [format, setFormat] = useState<ModpackExportFormat>("mrpack");
  const [name, setName] = useState(instance.name);
  const [version, setVersion] = useState("1.0.0");
  const [author, setAuthor] = useState(defaultAccount?.username ?? "");
  const [summary, setSummary] = useState("");
  const [outputPath, setOutputPath] = useState(`~/Desktop/${safeFileBase(instance.name)}.mrpack`);
  const [includeResourcepacks, setIncludeResourcepacks] = useState(true);
  const [includeShaderpacks, setIncludeShaderpacks] = useState(true);
  const [includeOptions, setIncludeOptions] = useState(true);
  const [includeSaves, setIncludeSaves] = useState(false);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [error, setError] = useState("");
  const [report, setReport] = useState<ExportModpackReport | null>(null);
  const callIdRef = useRef<string | null>(null);
  const aliveRef = useRef(true);

  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  const validPath = Boolean(outputPath.trim()) && outputPath.trim().toLowerCase().endsWith(`.${format}`);
  const canSubmit = !disabled && !busy && Boolean(name.trim()) && Boolean(version.trim()) && validPath;

  function switchFormat(next: ModpackExportFormat) {
    setFormat(next);
    setOutputPath((prev) => swapPathExtension(prev, next));
    setError("");
  }

  async function handleExport() {
    if (!canSubmit) return;
    const callId = `export_pack_${crypto.randomUUID()}`;
    callIdRef.current = callId;
    setBusy(true);
    setCancelling(false);
    setError("");
    setReport(null);
    try {
      const res = await dmcCall<ExportModpackReport>(
        "instance.export",
        {
          instance_id: instance.id,
          format,
          output_path: outputPath.trim(),
          name: name.trim(),
          version: version.trim(),
          author: author.trim(),
          summary: summary.trim(),
          include_resourcepacks: includeResourcepacks,
          include_shaderpacks: includeShaderpacks,
          include_options: includeOptions,
          include_saves: includeSaves,
        },
        undefined,
        callId,
      );
      if (aliveRef.current) setReport(res);
      pushToast({
        tone: "success",
        message: `整合包导出完成 · ${res.file_count} 个文件（${formatBytes(res.total_bytes)}）`,
      });
    } catch (failure) {
      const err = toDmcError(failure);
      if (err.code === "APPROVAL_DENIED" || err.code === "CANCELLED") {
        pushToast({ tone: "info", message: "已取消整合包导出。" });
      } else {
        if (aliveRef.current) setError(err.message || "导出整合包失败。");
        pushToast({ tone: "error", message: "导出整合包失败", error: err });
      }
    } finally {
      callIdRef.current = null;
      if (aliveRef.current) {
        setBusy(false);
        setCancelling(false);
      }
    }
  }

  function handleCancel() {
    const id = callIdRef.current;
    if (!id || cancelling) return;
    setCancelling(true);
    void cancelDmcCall(id).catch(() => false);
  }

  return (
    <section className="v-action-panel" aria-label="一键导出整合包">
      <div className="v-action-head">
        <div>
          <h4>一键导出整合包</h4>
          <span className="micro">
            自动打包模组与配置文件并排除 .dmc 内部元数据与敏感凭据 · 写入目标路径需 L3 确认
          </span>
        </div>
        <button type="button" className="btn" disabled={busy} onClick={onClose}>收起</button>
      </div>

      <div className="v-export-formats" role="radiogroup" aria-label="整合包格式">
        <button
          type="button"
          role="radio"
          aria-checked={format === "mrpack"}
          disabled={busy || disabled}
          className={`v-export-fmt${format === "mrpack" ? " sel" : ""}`}
          onClick={() => switchFormat("mrpack")}
        >
          <b>Modrinth (.mrpack)</b>
          <small>含 modrinth.index.json 与 overrides/，跨启动器通用</small>
        </button>
        <button
          type="button"
          role="radio"
          aria-checked={format === "zip"}
          disabled={busy || disabled}
          className={`v-export-fmt${format === "zip" ? " sel" : ""}`}
          onClick={() => switchFormat("zip")}
        >
          <b>MCBBS / PCL (.zip)</b>
          <small>含 mcbbs.packmeta 与 overrides/，兼容 PCL2 / HMCL</small>
        </button>
      </div>

      <div className="v-export-meta">
        <label>
          <span>整合包名称</span>
          <input value={name} disabled={busy || disabled} onChange={(e) => setName(e.target.value)} />
        </label>
        <label>
          <span>整合包版本</span>
          <input className="mono" value={version} disabled={busy || disabled} onChange={(e) => setVersion(e.target.value)} />
        </label>
        <label>
          <span>作者（可选）</span>
          <input value={author} disabled={busy || disabled} placeholder="留空则不写作者"
            onChange={(e) => setAuthor(e.target.value)} />
        </label>
        <label>
          <span>简介（可选）</span>
          <input value={summary} disabled={busy || disabled} placeholder="简述玩法或配置说明"
            onChange={(e) => setSummary(e.target.value)} />
        </label>
      </div>

      <div className="v-export-checks" role="group" aria-label="附加打包内容">
        <label className="v-export-chk">
          <input type="checkbox" className="res-check" checked={includeResourcepacks}
            disabled={busy || disabled} onChange={(e) => setIncludeResourcepacks(e.target.checked)} />
          <span>资源包</span>
        </label>
        <label className="v-export-chk">
          <input type="checkbox" className="res-check" checked={includeShaderpacks}
            disabled={busy || disabled} onChange={(e) => setIncludeShaderpacks(e.target.checked)} />
          <span>光影包</span>
        </label>
        <label className="v-export-chk">
          <input type="checkbox" className="res-check" checked={includeOptions}
            disabled={busy || disabled} onChange={(e) => setIncludeOptions(e.target.checked)} />
          <span>游戏设置 options.txt</span>
        </label>
        <label className="v-export-chk">
          <input type="checkbox" className="res-check" checked={includeSaves}
            disabled={busy || disabled} onChange={(e) => setIncludeSaves(e.target.checked)} />
          <span>世界存档（默认不打包）</span>
        </label>
      </div>

      <label className="v-export-path">
        <span>导出文件路径（支持 ~/ 开头或绝对路径，须以 .{format} 结尾）</span>
        <input
          className="mono"
          value={outputPath}
          disabled={busy || disabled}
          placeholder={`~/Desktop/${safeFileBase(instance.name)}.${format}`}
          onChange={(e) => setOutputPath(e.target.value)}
        />
      </label>

      {error && <div className="notice bad" role="alert">{error}</div>}
      {report && (
        <div className="notice good" role="status">
          已导出至 <span className="mono">{report.output_path}</span>（共 {report.file_count} 个文件 · {formatBytes(report.total_bytes)}）
        </div>
      )}

      <div className="v-action-foot">
        <span className="micro">打包进度同步显示于全局任务中心</span>
        <div className="tools">
          {busy && (
            <button type="button" className="btn danger" disabled={cancelling} onClick={handleCancel}>
              {cancelling ? "正在取消…" : "取消导出"}
            </button>
          )}
          <button
            type="button"
            className={`btn${canSubmit ? " pri" : ""}`}
            disabled={!canSubmit}
            onClick={() => void handleExport()}
          >
            {busy ? "等待确认 / 打包中…" : `导出为 .${format}`}
          </button>
        </div>
      </div>
    </section>
  );
}
