//! On-demand offline diagnostics for one saved version, with a bounded report viewport.
import { mcHarness } from "@/api/dmc";
import { invalidatePrefix, preflightKey, useCachedQuery } from "@/state/dataCache";
import type { PreflightReport } from "./preflightTypes";

const severity = { error: "错误", warning: "警告", advisory: "提示" };
const rank = { error: 0, warning: 1, advisory: 2 };
const checkNames: Record<string, string> = {
  java_probe: "Java 运行环境", version_manifest: "版本清单", loader_patch: "加载器 JVM 参数",
  log_window: "完整日志窗口", physical_memory: "主机内存", target_changed: "检查期间版本已变更",
  java_argfile: "Java 参数文件", inherited_java_options: "继承的 Java 参数", rosetta: "Rosetta 状态",
};
const mib = (value: number | null) => value === null ? "未知" : value + " MiB";

function Report({ report }: { report: PreflightReport }) {
  const { java, heap, coverage, log_groups } = report;
  const findings = [...report.findings].sort((a, b) => rank[a.severity] - rank[b.severity]);
  return <div className="pf-results scroll" aria-label="体检报告">
    <dl className="pf-telemetry">
      <div><dt>Java</dt><dd>{java.selected_major ?? "未核实"} {java.selected_arch}</dd>
        <small>需要 {java.required_major ?? "未知"}</small></div>
      <div><dt>堆内存</dt><dd>{mib(heap.xmx_mib)}</dd>
        <small>初始 {mib(heap.xms_mib)} · 主机 {mib(heap.host_mib)}</small></div>
      <div><dt>GC</dt><dd>{heap.active_collectors.join(" / ") || "未显式指定"}</dd></div>
    </dl>
    <h4>检查结果 <span>{findings.length}</span></h4>
    {findings.length === 0 && <p>已检查的项目中未发现异常。</p>}
    {findings.map((item, i) => <article className="pf-finding" key={item.code + i}>
      <div><b data-severity={item.severity}>{severity[item.severity]}</b> <code>{item.code}</code></div>
      <p>{item.action_hint_zh}</p>
      {item.subjects.length > 0 && <small>{item.subjects.join(" · ")}</small>}
    </article>)}
    <h4>日志分组 <span>{log_groups.length}</span></h4>
    {log_groups.length === 0 && <p>当前证据中没有可归并的诊断日志。</p>}
    {log_groups.map((g) => <article className="pf-group" key={g.kind + g.signature}>
      <div><strong>{g.kind}</strong> <b>×{g.count}</b></div>
      <p>{g.sample}</p><small>{g.sources.join(" · ")} · 第 {g.first_line}–{g.last_line} 行</small>
    </article>)}
    {coverage.partial && <aside className="pf-coverage">
      <strong>部分检查未覆盖</strong>
      {coverage.skipped_checks.map((check) => <div key={check}>{checkNames[check] ?? check}</div>)}
      {coverage.omitted_group_count > 0 && <div>另有 {coverage.omitted_group_count} 个日志组未列出。</div>}
    </aside>}
  </div>;
}

export function PreflightPanel({ instanceId, onClose }: { instanceId: string; onClose: () => void }) {
  const key = preflightKey(instanceId);
  const { data: report, error, fetching: busy } = useCachedQuery(
    key, () => mcHarness.preflight({ instance_id: instanceId }),
  );

  return <section className="pf-panel" aria-label="运行前体检">
    <div className="section-bar"><div><h3>运行前体检</h3><span className="micro">离线检查已保存的版本配置与本地日志</span></div>
      <div className="tools">
        <button className="btn" disabled={busy} onClick={() => invalidatePrefix(key)}>重新体检</button>
        <button className="btn" onClick={onClose}>返回设置</button>
      </div>
    </div>
    {busy && <p role="status">正在检查 Java、模组与日志…</p>}
    {error && <p role="alert" className="notice bad">{error}</p>}
    {report && !error && <Report report={report} />}
  </section>;
}
