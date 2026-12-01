//! 启动器自更新卡片：检查新版本、展示更新日志与 SHA-256、兼容运行中延迟提示及自定义发布站地址。
import { useEffect, useState } from "react";
import { dmcCall, openExternalUrl, toDmcError } from "@/api/dmc";
import type { AppUpdateCheckResult } from "@/api/types";
import { copyToClipboard } from "@/pages/assistant/assistantMenus";
import { useAppActions, useAppSelector } from "@/state/store";

const FALLBACK_VERSION = "1.0.0";

function safeOrigin(url: string): string | undefined {
  try {
    const parsed = new URL(url.trim());
    return parsed.protocol === "https:" ? parsed.origin : undefined;
  } catch { return undefined; }
}

export function UpdateCard() {
  const updateFeed = useAppSelector((s) => s.config?.update_feed_url);
  const { refreshAll, pushToast } = useAppActions();
  const savedFeed = updateFeed ?? "";
  const [feedInput, setFeedInput] = useState(savedFeed);
  const [checking, setChecking] = useState(false);
  const [savingFeed, setSavingFeed] = useState(false);
  const [result, setResult] = useState<AppUpdateCheckResult | null>(null);
  const [error, setError] = useState("");

  useEffect(() => { setFeedInput(savedFeed); }, [savedFeed]);

  async function checkUpdate() {
    if (checking) return;
    setChecking(true);
    setError("");
    try {
      const feed = feedInput.trim();
      const res = await dmcCall<AppUpdateCheckResult>("app.check_update", feed ? { feed_url: feed } : {});
      setResult(res);
      pushToast({
        tone: res.update_available ? "info" : "success",
        message: res.update_available ? `发现新版本 v${res.latest_version}` : `当前已是最新版本 v${res.current_version}`,
      });
    } catch (failure) {
      const err = toDmcError(failure);
      setError(err.hint ? `${err.message} ${err.hint}` : err.message);
    } finally { setChecking(false); }
  }

  async function saveFeed(nextValue: string | null) {
    if (savingFeed) return;
    setSavingFeed(true);
    setError("");
    try {
      await dmcCall("config.update", { update_feed_url: nextValue });
      await refreshAll();
      if (nextValue === null) setFeedInput("");
      pushToast({ tone: "success", message: nextValue ? "已保存自定义发布站地址" : "已恢复默认官方发布源" });
    } catch (failure) {
      const err = toDmcError(failure);
      setError(err.hint ? `${err.message} ${err.hint}` : err.message);
    } finally { setSavingFeed(false); }
  }

  async function openRelease(res: AppUpdateCheckResult) {
    const targetUrl = (res.download_url || res.release_page_url || "").trim();
    if (!targetUrl) return;
    try {
      await openExternalUrl(targetUrl, { allowOrigin: safeOrigin(feedInput || savedFeed) });
    } catch (failure) {
      const copied = await copyToClipboard(targetUrl);
      pushToast({
        tone: copied ? "info" : "error",
        message: copied ? "无法直接打开外部链接，已复制下载地址到剪贴板" : "打开下载链接失败",
        error: copied ? undefined : toDmcError(failure),
      });
    }
  }

  const currentVersion = result?.current_version ?? FALLBACK_VERSION;
  const trimmedFeed = feedInput.trim();
  const targetReleaseUrl = (result?.download_url || result?.release_page_url || "").trim();

  return (
    <div className="st-update-card">
      <div className="st-lead st-section-gap">
        <h2>启动器更新</h2>
        <span className="mono">v{currentVersion}</span>
      </div>
      <div className="st-line">
        <div>
          <strong>版本检查与发布渠道</strong>
          <small>{savedFeed ? `自定义发布站 · ${savedFeed}` : "默认检查官方发布源，支持无打扰检测"}</small>
        </div>
        <button type="button" className="btn" disabled={checking || savingFeed} onClick={() => void checkUpdate()}>
          {checking ? "检查中…" : "检查更新"}
        </button>
      </div>

      <details className="st-panel-note st-update-feed">
        <summary className="st-ms-summary">
          <span>自定义发布站地址</span>
          <span className={`st-chip ${savedFeed ? "st-active" : ""}`}>{savedFeed ? "已配置" : "默认源"}</span>
        </summary>
        <label className="st-field">
          HTTPS 发布清单地址（可选）
          <input value={feedInput} disabled={savingFeed || checking} spellCheck={false}
            placeholder="https://releases.example.com/latest.json（留空使用官方源）"
            onChange={(e) => setFeedInput(e.target.value)} />
        </label>
        <div className="st-actions">
          <button type="button" className="btn"
            disabled={savingFeed || checking || !trimmedFeed || trimmedFeed === savedFeed}
            onClick={() => void saveFeed(trimmedFeed)}>保存地址</button>
          <button type="button" className="btn"
            disabled={savingFeed || checking || (!savedFeed && !trimmedFeed)}
            onClick={() => void saveFeed(null)}>恢复默认</button>
        </div>
      </details>

      {error && <p className="notice bad st-update-box" role="alert">{error}</p>}

      {result && !result.update_available && (
        <div className="notice good st-update-box" role="status">
          <span>当前已是最新版本 v{result.current_version}（来源：{result.source}）</span>
        </div>
      )}

      {result && result.update_available && (
        <div className="st-update-result">
          <div className="st-update-head">
            <strong>发现新版本 v{result.latest_version}</strong>
            <span className="mono muted">
              v{result.current_version} → v{result.latest_version}
              {result.published_at ? ` · ${new Date(result.published_at).toLocaleDateString()}` : ""}
            </span>
          </div>
          {result.deferred_by_running_game && (
            <p className="notice amber st-update-defer" role="status">游戏运行中，退出游戏后可手动下载更新</p>
          )}
          {result.changelog && <pre className="st-update-log">{result.changelog}</pre>}
          {result.sha256 && (
            <div className="st-update-hash">
              <code className="st-path">SHA-256: {result.sha256}</code>
              <button type="button" className="btn st-copy-sm" onClick={async () => {
                if (result.sha256 && await copyToClipboard(result.sha256)) {
                  pushToast({ tone: "info", message: "已复制更新包 SHA-256 校验值" });
                }
              }}>复制校验</button>
            </div>
          )}
          <div className="st-actions">
            <button
              type="button"
              className="cta st-update-cta"
              disabled={!targetReleaseUrl}
              onClick={() => void openRelease(result)}
            >
              {targetReleaseUrl ? "前往下载更新 ↗" : "暂无当前平台下载链接"}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
