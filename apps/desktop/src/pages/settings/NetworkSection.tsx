//! 两栏下载网络设置：左侧镜像源、CurseForge 加密密钥与并发，右侧 DoH、代理模式与加密账密（对齐锁定稿 stNetwork）。
import { memo, useCallback, useState, type FormEvent } from "react";
import { dmcCall } from "@/api/dmc";
import type { AppConfig, NetworkConfigPatch, NetworkSettings } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import {
  invalidateDownloadContentCaches, invalidateDownloadMirrorCaches,
} from "@/pages/downloads/query";
import { curseforgeKeyStatusKey, setCached, useCachedQuery } from "@/state/dataCache";
import { useAppActions, useAppSelector } from "@/state/store";
import { callWithConfirmation, useSettingsAction, useSettingsConfirmation } from "./settingsActions";

const proxyModes = [["direct", "直连"], ["system", "系统代理"], ["http", "HTTP"], ["socks5", "SOCKS5"]] as const;

export default memo(function NetworkSection() {
  const config = useAppSelector((s) => s.config);
  const { refreshAll } = useAppActions();
  const { busy, run, status } = useSettingsAction();
  const confirmation = useSettingsConfirmation();
  if (!config) return <p className="blank">正在读取网络设置…</p>;

  const bmcl = config.mirrors.bmclapi.enabled;
  const mojang = config.mirrors.mojang.enabled;
  const label = bmcl && mojang ? "BMCLAPI · Mojang" : bmcl ? "仅 BMCLAPI" : mojang ? "仅 Mojang 官方" : "已暂停";

  async function toggleMirror(mirror_id: "bmclapi" | "mojang", enabled: boolean) {
    await dmcCall("config.set_mirror_enabled", { mirror_id, enabled });
    invalidateDownloadMirrorCaches();
    await refreshAll();
  }

  return <>
    {!bmcl && !mojang && <div className="st-alert" role="alert">
      <strong>PAUSED_NO_MIRROR</strong>　所有下载源已关闭，安装队列已暂停。
    </div>}
    {confirmation.summary && <div className="notice amber st-panel-note" role="group" aria-label="确认网络修改">
      <strong>{confirmation.summary}</strong>
      <div className="st-actions"><button type="button" className="btn" autoFocus onClick={() => confirmation.answer(false)}>取消</button>
        <button type="button" className="cta" onClick={() => confirmation.answer(true)}>确认修改</button></div>
    </div>}
    <div className="st-columns">
      <section>
        <div className="st-lead"><h2>下载源</h2><span>{label}</span></div>
        <div className="st-line">
          <div><strong>BMCLAPI</strong><small>镜像加速 · 关闭后立即中断连接并切回官方源</small></div>
          <button type="button" className="toggle" role="switch" aria-label="BMCLAPI" aria-checked={bmcl}
            disabled={busy} onClick={() => void run(() => toggleMirror("bmclapi", !bmcl))}><span>ON</span><span>OFF</span></button>
        </div>
        <div className="st-line">
          <div><strong>Mojang</strong><small>官方源 · 回退通道</small></div>
          <button type="button" className="toggle" role="switch" aria-label="Mojang" aria-checked={mojang}
            disabled={busy} onClick={() => void run(() => toggleMirror("mojang", !mojang))}><span>ON</span><span>OFF</span></button>
        </div>
        <CurseForgeKeyRow busy={busy} run={run} />
        <NetworkSpeedForm network={config.network} busy={busy} run={run} refreshAll={refreshAll} ask={confirmation.ask} />
      </section>
      <section>
        <NetworkProxyColumn network={config.network} busy={busy} run={run} refreshAll={refreshAll} ask={confirmation.ask} />
      </section>
    </div>
    {(busy || status) && <p role="status" className="st-status">{busy ? "正在更新…" : status}</p>}
  </>;
});

function CurseForgeKeyRow({ busy, run }: {
  busy: boolean;
  run: ReturnType<typeof useSettingsAction>["run"];
}) {
  const loadKeyStatus = useCallback(() => dmcCall<{ has_api_key: boolean }>("content.curseforge_key_status"), []);
  const keyStatusQuery = useCachedQuery<{ has_api_key: boolean }>(curseforgeKeyStatusKey(), loadKeyStatus);
  const hasKey = keyStatusQuery.data?.has_api_key ?? null;
  const [inputKey, setInputKey] = useState("");

  function saveKey(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const trimmed = inputKey.trim();
    if (!trimmed) return;
    setInputKey("");
    void run(async () => {
      const res = await dmcCall<{ has_api_key: boolean }>("content.set_curseforge_api_key", { api_key: trimmed });
      setCached(curseforgeKeyStatusKey(), res);
      invalidateDownloadContentCaches();
      return "CurseForge API Key 已加密写入凭据库。";
    });
  }

  function clearKey() {
    setInputKey("");
    void run(async () => {
      const res = await dmcCall<{ has_api_key: boolean }>("content.set_curseforge_api_key", { api_key: null });
      setCached(curseforgeKeyStatusKey(), res);
      invalidateDownloadContentCaches();
      return res.has_api_key
        ? "已清除本地凭据库密钥（当前仍检测到环境变量 DMC_CURSEFORGE_API_KEY）。"
        : "CurseForge API Key 已清除。";
    });
  }

  const badgeText = hasKey === null ? "未配置" : hasKey ? "已配置" : "未配置";

  return <div className="st-panel-note">
    <div className="st-line">
      <div>
        <strong>CurseForge API Key</strong>
        <small>加密存于 credentials.enc · 启用后可在下载页检索与安装 CurseForge 资源</small>
      </div>
      <span className={`compat-tag ${hasKey ? "ok" : "info"}`}>{badgeText}</span>
    </div>
    <form className="st-inline" onSubmit={saveKey} style={{ marginTop: 10 }}>
      <label className="st-field">
        API 密钥
        <input
          type="password"
          name="curseforgeApiKey"
          autoComplete="new-password"
          value={inputKey}
          onChange={(e) => setInputKey(e.target.value)}
          placeholder={hasKey ? "已加密保存 · 输入新密钥以替换" : "粘贴 CurseForge v1 API Key"}
          disabled={busy}
        />
      </label>
      <button type="submit" className="cta" disabled={busy || !inputKey.trim()}>保存</button>
      <button type="button" className="btn" disabled={busy || !hasKey} onClick={clearKey}>清除</button>
    </form>
  </div>;
}

interface NetFormProps {
  network: NetworkSettings;
  busy: boolean;
  run: ReturnType<typeof useSettingsAction>["run"];
  refreshAll: () => Promise<void>;
  ask: (summary: string) => Promise<boolean>;
}

const MB = 1024 * 1024;
const SPEED_PRESETS = [[0, "不限"], [5, "5 MB/s"], [20, "20 MB/s"], [50, "50 MB/s"]] as const;

function NetworkSpeedForm({ network, busy, run, refreshAll, ask }: NetFormProps) {
  const [concurrencyDraft, setConcurrency] = useState<string>();
  const [limitDraft, setLimitMb] = useState<string>();
  const concurrency = concurrencyDraft ?? String(network.max_concurrency);
  const limitMb = limitDraft ?? String((network.speed_limit_bytes_per_sec ?? 0) / MB);
  const currentLimitLabel = network.speed_limit_bytes_per_sec
    ? `限速 ${(network.speed_limit_bytes_per_sec / MB).toFixed(1).replace(/\.0$/, "")} MB/s`
    : "不限速";

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const max_concurrency = Math.max(1, Math.min(128, Math.round(Number(concurrency) || 16)));
    const mbVal = Number(limitMb);
    const speed_limit_bytes_per_sec = Number.isFinite(mbVal) && mbVal > 0 ? Math.round(mbVal * MB) : null;
    const patch = {
      ...(concurrencyDraft !== undefined && { max_concurrency }),
      ...(limitDraft !== undefined && { speed_limit_bytes_per_sec }),
    };
    if (!Object.keys(patch).length) return;
    void run(async () => {
      await callWithConfirmation<AppConfig>("config.update", { network: patch }, ask);
      await refreshAll();
      setConcurrency(undefined);
      setLimitMb(undefined);
      return "传输并发与限速已保存。";
    });
  }
  return <details className="st-panel-note">
    <summary>并发数与下载限速（当前 {network.max_concurrency} 并发 · {currentLimitLabel}）</summary>
    <form onSubmit={submit}>
      <div className="st-fields">
        <label className="st-field">下载并发数
          <input type="number" min={1} max={128} disabled={busy} value={concurrency} onChange={(e) => setConcurrency(e.currentTarget.value)} required />
        </label>
        <label className="st-field">下载限速（MB/s，0 为不限）
          <input type="number" min={0} max={2000} step="any" disabled={busy} value={limitMb} onChange={(e) => setLimitMb(e.currentTarget.value)} />
        </label>
      </div>
      <div className="st-pill-row" style={{ marginBottom: 10 }}>
        {SPEED_PRESETS.map(([mb, label]) => (
          <button key={mb} type="button" className="btn st-copy-sm" disabled={busy} onClick={() => setLimitMb(String(mb))}>{label}</button>
        ))}
      </div>
      <button type="submit" className="btn" disabled={busy}>保存传输参数</button>
    </form>
  </details>;
}

function proxyCredentialKey(kind: NetworkSettings["proxy_kind"], host: string, port: number) {
  if (kind !== "http" && kind !== "socks5") return undefined;
  const bare = host.trim();
  if (!bare || /[\s/?#@\\]/.test(bare) || !Number.isInteger(port) || port < 1 || port > 65535) return undefined;
  const authority = bare.includes(":") && !bare.startsWith("[") ? `[${bare}]` : bare;
  try {
    const hostname = new URL(`http://${authority}:${port}`).hostname;
    // Hex preserves IPv6 and DNS names in the vault's ASCII proxy:<id> namespace.
    const encoded = Array.from(hostname, (char) => char.charCodeAt(0).toString(16).padStart(2, "0")).join("");
    return `proxy:${kind}.${encoded}.${port}`;
  } catch { return undefined; }
}

function NetworkProxyColumn({ network, busy, run, refreshAll, ask }: NetFormProps) {
  const [kindDraft, setKind] = useState<NetworkSettings["proxy_kind"]>();
  const [hostDraft, setHost] = useState<string>();
  const [portDraft, setPort] = useState<string>();
  const [dohDraft, setDoh] = useState<string>();
  const kind = kindDraft ?? network.proxy_kind;
  const host = hostDraft ?? network.proxy_host ?? "";
  const port = portDraft ?? String(network.proxy_port ?? 7890);
  const manual = kind === "http" || kind === "socks5";
  const credKey = proxyCredentialKey(kind, host, Number(port));
  const savedKey = proxyCredentialKey(network.proxy_kind, network.proxy_host ?? "", network.proxy_port ?? 0);
  const canSaveCredentials = Boolean(credKey) && credKey === savedKey;
  const configured = canSaveCredentials && network.proxy_cred_key;
  const preview = kind === "direct" ? "直连" : kind === "system" ? "跟随系统代理"
    : `${kind}://${configured ? "<REDACTED:PROXY_PASS>@" : ""}${host.trim() || "…"}:${port || "…"}`;

  async function save(patch: NetworkConfigPatch) {
    await callWithConfirmation<AppConfig>("config.update", { network: patch }, ask);
    invalidateDownloadMirrorCaches();
    await refreshAll();
  }

  function saveProxy(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const text = (name: string) => String(fields.get(name) ?? "").trim();
    const patch: NetworkConfigPatch = {
      ...(dohDraft !== undefined && { doh_url: text("dohUrl") || null }),
      ...(kindDraft !== undefined && { proxy_kind: kind }),
      ...(manual && (hostDraft !== undefined || kindDraft !== undefined) && { proxy_host: text("host") }),
      ...(manual && (portDraft !== undefined || kindDraft !== undefined) && { proxy_port: Number(text("port")) }),
    };
    if (credKey !== savedKey && (patch.proxy_kind || patch.proxy_host || patch.proxy_port)) patch.proxy_cred_key = null;
    if (!Object.keys(patch).length) return;
    void run(async () => {
      await save(patch);
      setKind(undefined);
      setHost(undefined);
      setPort(undefined);
      setDoh(undefined);
      return "解析与代理设置已保存。";
    });
  }

  function saveCredentials(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!credKey || !canSaveCredentials || busy) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    form.reset();
    void run(async () => {
      const result = await callWithConfirmation<{ cred_key: string }>("config.set_proxy_credentials", {
        cred_key: credKey, username: String(fields.get("username") ?? "").trim(), password: String(fields.get("password") ?? ""),
      }, ask);
      if (network.proxy_cred_key !== result.cred_key) await save({ proxy_cred_key: result.cred_key });
      else await refreshAll();
      return "代理账密已加密写入凭据库。";
    });
  }

  return <>
    <div className="st-lead"><h2>解析与代理</h2></div>
    <div className="st-line">
      <div><strong>DoH 加密解析</strong><small>DNS over HTTPS</small></div>
      <button type="button" className="toggle" role="switch" aria-label="DoH 加密解析" aria-checked={network.doh_enabled}
        disabled={busy} onClick={() => void run(() => save({ doh_enabled: !network.doh_enabled }))}><span>ON</span><span>OFF</span></button>
    </div>
    <form onSubmit={saveProxy}>
      <div className="st-line">
        <strong>代理模式</strong>
        <SwSelect label="代理模式" value={kind} variant="inline" alignRight disabled={busy}
          options={proxyModes.map(([value, label]) => ({ value, label }))} onChange={setKind} />
      </div>
      {manual && <div className="st-fields">
        <label className="st-field">主机<input name="host" value={host} disabled={busy} onChange={(e) => setHost(e.currentTarget.value)} placeholder="127.0.0.1" required /></label>
        <label className="st-field">端口<input name="port" type="number" min={1} max={65_535} value={port} disabled={busy} onChange={(e) => setPort(e.currentTarget.value)} required /></label>
      </div>}
      <div className="st-line"><strong>脱敏预览</strong><code>{preview}</code></div>
      <details className="st-panel-note">
        <summary>自定义 DoH 服务地址</summary>
        <label className="st-field">DoH URL<input type="url" name="dohUrl" value={dohDraft ?? network.doh_url ?? ""} disabled={busy}
          onChange={(e) => setDoh(e.currentTarget.value)} placeholder="留空使用默认解析服务" /></label>
      </details>
      <div className="st-actions"><button type="submit" className="btn" disabled={busy}>保存代理设置</button></div>
    </form>
    {manual && <details className="st-panel-note">
      <summary>代理身份认证（{configured ? "已加密配置" : "可选"}）</summary>
      <form key={credKey} onSubmit={saveCredentials}>
        <div className="st-fields">
          <label className="st-field">用户名<input name="username" required autoComplete="off" /></label>
          <label className="st-field">密码<input type="password" name="password" required autoComplete="new-password" /></label>
        </div>
        {!canSaveCredentials && <p role="status">请先保存新的代理地址，再保存该代理的账号密码。</p>}
        <button type="submit" className="btn" disabled={busy || !canSaveCredentials}>加密保存账密</button>
      </form>
    </details>}
  </>;
}
