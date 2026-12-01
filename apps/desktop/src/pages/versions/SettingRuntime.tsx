//! 运行环境、Java 匹配与窗口折叠面板（对齐 v26 两栏 .v-fold 与 .toggle 拨片）。
import { useState } from "react";
import { dmcCall } from "@/api/dmc";
import { HostPathButton } from "@/components/HostPathButton";
import type { JavaRuntime, RuntimeSpec } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { useAppSelector } from "@/state/store";
import { useOperation } from "./operations";

interface MatchResult {
  plan: { required_major: number; existing_match?: JavaRuntime; requires_rosetta: boolean };
  rosetta: { state: "not_applicable" | "installed" | "missing" };
}

interface Props {
  runtime: RuntimeSpec;
  mcVersion: string;
  disabled: boolean;
  patch: (change: Partial<RuntimeSpec>) => void;
}

export default function SettingRuntime({ runtime, mcVersion, disabled, patch }: Props) {
  const runtimes = useAppSelector((s) => s.java);
  const op = useOperation();
  const [open, setOpen] = useState(false);
  const [match, setMatch] = useState<MatchResult | null>(null);
  const autoJava = runtime.java_mode === "auto";
  const options = runtimes.map((java) => ({
    value: java.path, label: `Java ${java.major_version} · ${java.arch} · ${java.vendor}`,
  }));
  if (!options.some((item) => item.value === runtime.java_path)) {
    options.unshift({ value: runtime.java_path, label: runtime.java_path || "选择本机 Java" });
  }
  const summary = `${autoJava ? "自动匹配 Java" : "自定义 Java"} · ${runtime.fullscreen ? "全屏" : `窗口 ${runtime.window_width}×${runtime.window_height}`}`;

  return <div className={`v-fold${open ? " open" : ""}`}>
    <button type="button" className="v-fold-head" aria-expanded={open} onClick={() => setOpen(!open)}>
      <span className="v-fold-title">
        <svg className="v-fold-chev" viewBox="0 0 10 10" aria-hidden="true"><path fill="currentColor" d="M2 1 8 5 2 9Z" /></svg>
        运行环境、窗口与性能选项
      </span>
      <span className="v-fold-summary">{summary}</span>
    </button>
    {open && <div className="v-fold-body"><div className="v-params-grid">
      <div className="v-params-col">
        <div className="settingrow"><div>自动选择 Java<small>{autoJava ? "按游戏版本自动选择合适的 Java" : "手动指定下方本机 Java 路径"}</small></div>
          <div className="tools">
            <button type="button" className="btn" disabled={!!op.busy} onClick={() => void op.run("正在匹配 Java…", async () => {
              setMatch(await dmcCall<MatchResult>("java.match", { mc_version: mcVersion }));
            })}>{op.busy || "检测匹配"}</button>
            <button type="button" role="switch" className="toggle" aria-label="自动选择 Java" aria-checked={autoJava}
              disabled={disabled} onClick={() => patch({ java_mode: autoJava ? "custom" : "auto" })}><span>ON</span><span>OFF</span></button>
          </div>
        </div>
        {op.error && <p className="notice bad" role="alert">{op.error}</p>}
        {match && <p className="notice">需要 Java {match.plan.required_major} ·
          {" "}{match.plan.existing_match?.path ?? "尚未找到适配的本机运行时"}
          {match.plan.requires_rosetta && (match.rosetta.state === "installed" ? " · Rosetta 2 已安装" : " · 需要 Rosetta 2")}</p>}
        {!autoJava && <>
          <div className="settingrow"><span>已发现运行时</span>
            <SwSelect disabled={disabled} label="本机运行时" value={runtime.java_path} options={options} alignRight
              onChange={(java_path) => patch({ java_path })} />
          </div>
          <div className="settingrow v-row-last"><label htmlFor="custom-java-path">Java 路径</label>
            <div className="host-path-row">
              <input id="custom-java-path" className="v-input-sm" value={runtime.java_path} disabled={disabled} placeholder="Java 可执行文件完整路径"
                onChange={(event) => patch({ java_path: event.target.value })} />
              <HostPathButton kind="java_executable" disabled={disabled}
                onPicked={({ path }) => patch({ java_path: path })}>浏览…</HostPathButton>
            </div>
          </div>
        </>}
      </div>
      <div className="v-params-col">
        <div className="settingrow"><div>全屏启动<small>开启后忽略下方窗口分辨率</small></div>
          <button type="button" role="switch" className="toggle" aria-label="全屏启动" aria-checked={runtime.fullscreen}
            disabled={disabled} onClick={() => patch({ fullscreen: !runtime.fullscreen })}><span>ON</span><span>OFF</span></button>
        </div>
        <div className="settingrow"><span>窗口分辨率</span>
          <div className="v-pair">{(["window_width", "window_height"] as const).map((key) => <input
            key={key} type="number" min={1} max={4294967295}
            aria-label={key === "window_width" ? "窗口宽度" : "窗口高度"} disabled={disabled || runtime.fullscreen}
            value={runtime[key] || ""} onChange={(event) => patch({ [key]: Number(event.target.value) })} />)}</div>
        </div>
        <label className="settingrow">窗口标题<input className="v-input-sm" value={runtime.window_title} disabled={disabled}
          placeholder="跟随游戏" onChange={(event) => patch({ window_title: event.target.value })} /></label>
        <div className="settingrow v-row-last"><span>游戏启动后</span>
          <SwSelect label="启动器窗口行为" disabled={disabled} value={runtime.after_launch ?? runtime.launcher_behavior ?? "global"} alignRight
            options={[
              ...(!runtime.after_launch && !runtime.launcher_behavior ? [{ value: "global" as const, label: "跟随全局" }] : []),
              { value: "keep", label: "保留窗口" }, { value: "minimize", label: "最小化" }, { value: "hide", label: "隐藏" },
            ]}
            onChange={(launcher_behavior) => { if (launcher_behavior !== "global") {
                patch({ launcher_behavior, ...(runtime.after_launch && { after_launch: launcher_behavior }) });
              } }} />
        </div>
      </div>
    </div></div>}
  </div>;
}
