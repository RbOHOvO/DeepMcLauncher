/** 紧凑 Java 运行时清单、一键受管安装与重新检测（去除冗余调试表单）。 */
import { dmcCall } from "@/api/dmc";
import type { JavaRuntime } from "@/api/types";
import { useAppStore } from "@/state/store";
import { useSettingsAction } from "./settingsActions";

const majors = [8, 17, 21, 25];

export function JavaSection() {
  const { state, refreshAll } = useAppStore();
  const { run, busy, status } = useSettingsAction();
  const list = state.java;

  function rescan() {
    void run(async () => {
      const found = await dmcCall<JavaRuntime[]>("java.scan");
      await refreshAll();
      return `检测完成，共发现 ${found.length} 项可用 Java 运行时。`;
    });
  }

  function installJava(major_version: number) {
    void run(async () => {
      await dmcCall("java.install", { major_version });
      await refreshAll();
      return `Java ${major_version}（Adoptium Temurin）已安装。`;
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
    <div className="st-lead"><h2>下载安装 Java</h2><span>来源：Eclipse Adoptium（Temurin）</span></div>
    <div className="st-pill-row">
      {majors.map((major) => <button type="button" className="btn" key={major} disabled={busy}
        onClick={() => installJava(major)}>安装 Java {major}</button>)}
    </div>
    <div className="st-bottom">
      <small role="status">{busy ? "正在处理…" : status || "启动游戏时会自动选择合适的 Java 版本"}</small>
      <button type="button" className="cta" disabled={busy} onClick={rescan}>重新检测</button>
    </div>
  </>;
}
