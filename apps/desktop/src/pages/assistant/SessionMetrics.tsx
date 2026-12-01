/** 展示会话费用、提示词缓存命中率与上下文容量。 */
import { updateLauncherPrefs, useLauncherPrefs } from "@/state/launcherPrefs";
import type { SessionTelemetry } from "./chatRecords";
import { formatContextWindow, formatTokens } from "./humanFormat";

const TICKS = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9] as const;

function MeterTicks({ pct, tone }: { pct: number; tone: "sig" | "warn" | "bad" }) {
  const filled = pct <= 0 ? 0 : Math.max(1, Math.round(pct / 10));
  return <div className="a-ticks" aria-hidden="true">
    {TICKS.map((idx) => (
      <span key={idx} className={`a-tick${idx < filled ? ` on ${tone}` : ""}`} />
    ))}
  </div>;
}

interface SessionMetricsProps {
  telemetry: SessionTelemetry;
  onConfigure: () => void;
}

export function SessionMetrics({ telemetry, onConfigure }: SessionMetricsProps) {
  const { devTelemetry } = useLauncherPrefs();
  return <footer className="a-metrics-dock" aria-label="会话统计">
    {devTelemetry && <div className="a-metrics-detail">
      <div className="a-meter-block" title={telemetry.promptTokens > 0
        ? `提示词缓存命中 ${formatTokens(telemetry.cacheHitTokens)} / 未命中 ${formatTokens(telemetry.cacheMissTokens)}${telemetry.savedCostLabel ? ` · ${telemetry.savedCostLabel}` : ""}`
        : "尚无提示词缓存数据"}>
        <div className="a-meter-row">
          <span className="micro">缓存命中</span>
          <strong className="mono">{telemetry.cachePct !== null ? `${telemetry.cachePct}%` : "—"}</strong>
        </div>
        <MeterTicks pct={telemetry.cachePct ?? 0} tone="sig" />
      </div>

      <div className="a-meter-block" title={telemetry.ctxUsedTokens > 0
        ? `当前上下文 ${telemetry.ctxUsedTokens} / ${telemetry.ctxWindow} tokens（${telemetry.ctxPct ?? 0}%）`
        : `上下文窗口 ${formatContextWindow(telemetry.ctxWindow)}`}>
        <div className="a-meter-row">
          <span className="micro">上下文容量</span>
          <strong className="mono">
            {telemetry.ctxUsedTokens > 0
              ? `${formatTokens(telemetry.ctxUsedTokens)} / ${formatContextWindow(telemetry.ctxWindow)}`
              : `0 / ${formatContextWindow(telemetry.ctxWindow)}`}
          </strong>
        </div>
        <MeterTicks
          pct={telemetry.ctxPct ?? 0}
          tone={(telemetry.ctxPct ?? 0) >= 90 ? "bad" : (telemetry.ctxPct ?? 0) >= 75 ? "warn" : "sig"}
        />
      </div>
    </div>}

    <div className="a-cost-row">
      <div className="a-cost-stat" title={devTelemetry ? telemetry.costDetail : "当前会话的费用估算"}>
        <span className="micro">累计费用</span>
        <strong className="mono">{telemetry.costLabel}</strong>
      </div>
      <div className="a-cost-actions">
        <button type="button" className="btn a-cfg-btn a-telemetry-toggle" aria-label="开发者遥测"
          aria-pressed={devTelemetry} title="切换显示提示词缓存与上下文工程遥测"
          onClick={() => updateLauncherPrefs({ devTelemetry: !devTelemetry })}>开发者遥测</button>
        <button type="button" className="btn a-cfg-btn" onClick={onConfigure}>模型设置</button>
      </div>
    </div>
  </footer>;
}
