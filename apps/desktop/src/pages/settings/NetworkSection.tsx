/** 两栏下载网络设置：左侧镜像源与并发，右侧 DoH、代理模式与加密账密（对齐锁定稿 stNetwork）。 */
import { useState, type FormEvent } from "react";
import { dmcCall } from "@/api/dmc";
import type { AppConfig, NetworkSettings } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { invalidateDownloadMirrorCaches } from "@/pages/downloads/query";
import { useAppStore } from "@/state/store";
import { callWithConfirmation, useSettingsAction, useSettingsConfirmation } from "./settingsActions";

const proxyModes = [["direct", "直连"], ["system", "系统代理"], ["http", "HTTP"], ["socks5", "SOCKS5"]] as const;

export function NetworkSection() {
  const { state, refreshAll } = useAppStore();
  const { busy, run, status } = useSettingsAction();
  const config = state.config;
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
        <NetworkSpeedForm network={config.network} busy={busy} run={run} refreshAll={refreshAll} ask={confirmation.ask} />
      </section>
      <section>
        <NetworkProxyColumn network={config.network} busy={busy} run={run} refreshAll={refreshAll} ask={confirmation.ask} />
      </section>
    </div>
    {(busy || status) && <p role="status" className="st-status">{busy ? "正在更新…" : status}</p>}
  </>;
}

interface NetFormProps {
  network: NetworkSettings;
  busy: boolean;
  run: ReturnType<typeof useSettingsAction>["run"];
  refreshAll: () => Promise<void>;
  ask: (summary: string) => Promise<boolean>;
}

function NetworkSpeedForm({ network, busy, run, refreshAll, ask }: NetFormProps) {
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const max_concurrency = Number(fields.get("concurrency"));
    const speed_limit_bytes_per_sec = Number(fields.get("limit")) || undefined;
    void run(async () => {
      await callWithConfirmation<AppConfig>("config.update", {
        network: { ...network, max_concurrency, speed_limit_bytes_per_sec },
      }, ask);
      await refreshAll();
      return "传输并发与限速已保存。";
    });
  }
  return <details className="st-panel-note">
    <summary>并发数与下载限速（当前 {network.max_concurrency} 并发）</summary>
    <form onSubmit={submit}>
      <div className="st-fields">
        <label className="st-field">下载并发数<input name="concurrency" type="number" min={1} max={128} defaultValue={network.max_concurrency} required /></label>
        <label className="st-field">限速（B/s，0 为不限）<input name="limit" type="number" min={0} max={Number.MAX_SAFE_INTEGER}
          defaultValue={network.speed_limit_bytes_per_sec ?? 0} /></label>
      </div>
      <button type="submit" className="btn" disabled={busy}>保存传输参数</button>
    </form>
  </details>;
}

function NetworkProxyColumn({ network, busy, run, refreshAll, ask }: NetFormProps) {
  const [kind, setKind] = useState(network.proxy_kind);
  const manual = kind === "http" || kind === "socks5";
  const credKey = network.proxy_cred_key ?? "proxy:default";
  const preview = kind === "direct" ? "直连" : kind === "system" ? "跟随系统代理"
    : `${kind}://${network.proxy_cred_key ? "<REDACTED:PROXY_PASS>@" : ""}${network.proxy_host || "127.0.0.1"}:${network.proxy_port || 7890}`;

  async function save(patch: Partial<NetworkSettings>) {
    await callWithConfirmation<AppConfig>("config.update", { network: { ...network, ...patch } }, ask);
    invalidateDownloadMirrorCaches();
    await refreshAll();
  }

  function saveProxy(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const text = (name: string) => String(fields.get(name) ?? "").trim();
    void run(async () => {
      await save({
        proxy_kind: kind,
        proxy_host: manual ? text("host") : network.proxy_host,
        proxy_port: manual ? Number(text("port")) : network.proxy_port,
        doh_url: text("dohUrl") || undefined,
      });
      return "解析与代理设置已保存。";
    });
  }

  function saveCredentials(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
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
        <label className="st-field">主机<input name="host" defaultValue={network.proxy_host ?? ""} placeholder="127.0.0.1" required /></label>
        <label className="st-field">端口<input name="port" type="number" min={1} max={65_535} defaultValue={network.proxy_port ?? 7890} required /></label>
      </div>}
      <div className="st-line"><strong>脱敏预览</strong><code>{preview}</code></div>
      <details className="st-panel-note">
        <summary>自定义 DoH 服务地址</summary>
        <label className="st-field">DoH URL<input type="url" name="dohUrl" defaultValue={network.doh_url ?? ""} placeholder="留空使用默认解析服务" /></label>
      </details>
      <div className="st-actions"><button type="submit" className="btn" disabled={busy}>保存代理设置</button></div>
    </form>
    {manual && <details className="st-panel-note">
      <summary>代理身份认证（{network.proxy_cred_key ? "已加密配置" : "可选"}）</summary>
      <form onSubmit={saveCredentials}>
        <div className="st-fields">
          <label className="st-field">用户名<input name="username" required autoComplete="off" /></label>
          <label className="st-field">密码<input type="password" name="password" required autoComplete="new-password" /></label>
        </div>
        <button type="submit" className="btn" disabled={busy}>加密保存账密</button>
      </form>
    </details>}
  </>;
}
