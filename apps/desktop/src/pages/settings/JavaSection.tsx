//! 检测本机 Java，选择目标架构安装受管运行时并展示实际下载来源。
import { memo, useEffect, useState } from "react";
import { SwSelect } from "@/components/SwSelect";
import { matchJava } from "@/pages/downloads/installPlan";
import { dmcCall } from "@/api/dmc";
import type { JavaRuntime } from "@/api/types";
import { useAppActions, useAppSelector } from "@/state/store";
import { useSettingsAction } from "./settingsActions";

const majors = [8, 17, 21, 25];

export default memo(function JavaSection() {
  const list = useAppSelector((s) => s.java);
  const { refreshAll } = useAppActions();
  const { run, busy, status } = useSettingsAction();
  const [arch, setArch] = useState<"auto" | JavaRuntime["arch"]>("auto");
  const [nativeArch, setNativeArch] = useState<JavaRuntime["arch"]>();
  // 现代正式版使用宿主原生架构，在尚未安装任何 Java 的 Apple Silicon 上也能正确识别。
  useEffect(() => {
    let current = true;
    void matchJava("1.21.1").then((result) => {
      if (current) setNativeArch(result.plan.target_arch);
    }, () => { /* 未能探测宿主时仍可使用后端自动架构和已检测运行时。 */ });
    return () => { current = false; };
  }, []);
  const multiArch = nativeArch === "arm64" || list.some((runtime) => runtime.arch === "arm64");

  function rescan() {
    void run(async () => {
      const found = await dmcCall<JavaRuntime[]>("java.scan");
      await refreshAll();
      return `检测完成，共发现 ${found.length} 项可用 Java 运行时。`;
    });
  }

  function installJava(major_version: number) {
    void run(async () => {
      const result = await dmcCall<{ major_version: number; arch: JavaRuntime["arch"]; source: string }>(
        "java.install", { major_version, arch: arch === "auto" ? nativeArch : arch },
      );
      await refreshAll();
      const source = result.source === "mojang_runtime" ? "Mojang"
        : result.source === "adoptium_temurin" ? "Adoptium Temurin" : result.source;
      return `Java ${result.major_version} (${result.arch.toUpperCase()}) 已安装${source ? ` · ${source}` : ""}。`;
    });
  }

  return <>
    <div className="st-lead"><h2>已检测运行时</h2><span>{list.length} 项可用</span></div>
    <div className="st-javalist">
      {!list.length && <p className="muted">未检测到可用 Java，可在下方直接安装或重新扫描。</p>}
      {list.map((runtime) => <div className="st-java-row" key={runtime.path}>
        <strong>Java {runtime.major_version}</strong>
        <code>{runtime.arch.toUpperCase()}</code>
        <span>{runtime.vendor} · {runtime.full_version}</span>
        <code className="st-path">{runtime.path}</code>
        <span className={`st-chip ${runtime.managed_by_dmc ? "st-active" : ""}`}>{runtime.managed_by_dmc ? "内置" : "系统"}</span>
      </div>)}
    </div>
    <div className="st-lead"><h2>下载安装 Java</h2>{multiArch && <SwSelect label="安装架构" variant="inline" alignRight value={arch} disabled={busy} onChange={setArch}
      options={[
        { value: "auto", label: "自动（本机架构）" }, { value: "arm64", label: "ARM64" },
        { value: "x86_64", label: "X86_64（兼容旧版 MC / Rosetta）" },
      ]} />}</div>
    <div className="st-pill-row">
      {majors.map((major) => <button type="button" className="btn" key={major} disabled={busy}
        onClick={() => installJava(major)}>安装 Java {major}</button>)}
    </div>
    <div className="st-bottom">
      <small role="status">{busy ? "正在处理…" : status || "启动游戏时会自动选择合适的 Java 版本"}</small>
      <button type="button" className="cta" disabled={busy} onClick={rescan}>重新检测</button>
    </div>
  </>;
});
