//! 管理默认账号与三种登录方式，采用 v26 账号名册卡、内联移除确认与原生浏览器授权。
import { memo, useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AccountKind, AccountRecord, MicrosoftAuthStatus } from "@/api/types";
import {
  accountChannelSub, accountKindZh, parseAvailableProfiles, resolveActiveAccount,
} from "@/components/accountHelpers";
import { PixelFace } from "@/components/PixelFace";
import { SwSelect } from "@/components/SwSelect";
import { useYggdrasilRoles } from "@/components/useYggdrasilRoles";
import { useMicrosoftAuthFlow } from "@/components/useMicrosoftAuthFlow";
import { STATIC_TTL_MS, useCachedQuery, yggPresetsKey } from "@/state/dataCache";
import { useAppActions, useAppSelector } from "@/state/store";
import { OfflineSkinPicker } from "./OfflineSkinPicker";
import { useSettingsAction } from "./settingsActions";

const labels: Record<AccountKind, string> = { microsoft: "微软正版", yggdrasil: "外置皮肤站", offline: "离线账号" };
interface SkinPreset { name: string; api_url: string }
interface SkinProbe { api_url: string; resolved_origin: string; cross_origin_redirect: boolean }

function msStatusChip(auth: MicrosoftAuthStatus | undefined, savedClientId: string): { label: string; cls: string } {
  switch (auth?.source) {
    case "builtin": return { label: "已内置", cls: "st-chip st-active" };
    case "env": return { label: "环境变量", cls: "st-chip st-active" };
    case "config": return { label: "自定义已保存", cls: "st-chip st-active" };
    case "none": return { label: "未配置", cls: "st-chip st-pending" };
    default: return savedClientId
      ? { label: "自定义已保存", cls: "st-chip st-active" }
      : { label: "未配置", cls: "st-chip st-pending" };
  }
}

export default memo(function AccountSection() {
  const accountList = useAppSelector((s) => s.accounts);
  const configClientId = useAppSelector((s) => s.config?.ms_client_id);
  const { refreshAll, pushToast } = useAppActions();
  const { accounts, default_account_id, microsoft_auth } = accountList;
  const { defaultAccount: current } = resolveActiveAccount(accounts, default_account_id);
  const savedClientId = microsoft_auth?.custom_client_id ?? configClientId ?? "";
  const msConfigured = microsoft_auth ? microsoft_auth.configured : Boolean(savedClientId);
  const msChip = msStatusChip(microsoft_auth, savedClientId);
  const [kind, setKind] = useState<AccountKind>("microsoft");
  const [clientId, setClientId] = useState(savedClientId);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const loadPresets = useCallback(() => dmcCall<SkinPreset[]>("auth.yggdrasil_presets"), []);
  const presetsQuery = useCachedQuery<SkinPreset[]>(yggPresetsKey(), loadPresets, { ttlMs: STATIC_TTL_MS });
  const presets = presetsQuery.data ?? [];
  const [server, setServer] = useState("");
  const [probe, setProbe] = useState<SkinProbe>();
  const roles = useYggdrasilRoles();
  const [offlineSkinUrl, setOfflineSkinUrl] = useState("");
  const [confirmRemoveId, setConfirmRemoveId] = useState<string | null>(null);
  const { busy, run, status, setStatus } = useSettingsAction();
  const latestProbe = useRef(0);

  const msAuth = useMicrosoftAuthFlow({
    clientId,
    disabled: busy,
    onSuccess: async (added) => {
      await refreshAll();
      pushToast({ tone: "success", message: `已登录微软账号：${added.username}` });
      setStatus("微软账号已添加并设为默认。");
    },
    onCancel: () => setStatus("已取消微软登录。"),
    onError: (err) => setStatus(err.hint ? `${err.message} ${err.hint}` : err.message),
    pushToast,
  });

  const locked = busy || msAuth.busy;

  useEffect(() => { setClientId(savedClientId); }, [savedClientId]);
  useEffect(() => {
    if (microsoft_auth && !microsoft_auth.configured) setAdvancedOpen(true);
  }, [microsoft_auth]);

  function updateServer(value: string) {
    latestProbe.current++;
    setServer(value);
    setProbe(undefined);
    roles.clear();
  }

  function inspect(value: string, discover: boolean) {
    updateServer(value);
    const revision = latestProbe.current;
    if (!value.trim()) return;
    void run(async () => {
      const result = await dmcCall<SkinProbe>("auth.parse_yggdrasil_shortcut", { shortcut_url: value.trim(), discover });
      if (revision !== latestProbe.current) return;
      if (!discover) setServer(result.api_url);
      else setProbe(result);
      return discover ? "已检查皮肤站接口。" : "已解析皮肤站地址。";
    });
  }

  async function changeAccount(command: string, params: Record<string, unknown>) {
    await dmcCall(command, params);
    await refreshAll();
  }

  function setDefaultAccount(account: AccountRecord) {
    setConfirmRemoveId(null);
    void run(async () => {
      await changeAccount("auth.set_default", { account_id: account.id });
      pushToast({ tone: "success", message: `已切换全局默认账号：${account.username}` });
      return `已将「${account.username}」设为全局默认账号。`;
    });
  }

  function removeAccount(account: AccountRecord) {
    setConfirmRemoveId(null);
    void run(async () => {
      await changeAccount("auth.remove", { account_id: account.id });
      pushToast({ tone: "info", message: `已移除账号：${account.username}` });
      return `已移除账号「${account.username}」。`;
    });
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const fields = new FormData(form);
    const password = form.elements.namedItem("password");
    if (password instanceof HTMLInputElement) password.value = "";
    const username = String(fields.get("username") ?? "").trim();
    const set_as_default = fields.has("setDefault");
    void run(async () => {
      if (kind === "offline") {
        const custom_uuid = String(fields.get("uuid") ?? "").trim() || null;
        await changeAccount("auth.create_offline", {
          username, custom_uuid, skin_url: offlineSkinUrl || null, set_as_default,
        });
        form.reset();
        setOfflineSkinUrl("");
      } else {
        try {
          await changeAccount("auth.login_yggdrasil", {
            server_url: server.trim(), username, password: String(fields.get("password") ?? ""), set_as_default,
            profile_id: roles.selectFor(server, username),
            confirmed_api_origin: fields.has("origin") ? probe?.resolved_origin : null,
          });
          form.reset();
          roles.clear();
        } catch (failure) {
          const available = parseAvailableProfiles(toDmcError(failure).hint);
          if (!available.length) throw failure;
          roles.record(server, username, available);
          return "请选择要绑定的角色，重新输入密码后登录。";
        }
      }
      return "账号已添加。";
    });
  }

  function saveClientId() {
    const trimmed = clientId.trim();
    if (!trimmed) return;
    void run(async () => {
      await dmcCall("config.update", { ms_client_id: trimmed });
      await refreshAll();
      pushToast({ tone: "success", message: "已保存自定义微软 Client ID" });
      return "已保存自定义微软 Client ID。";
    });
  }

  function clearClientId() {
    void run(async () => {
      await dmcCall("config.update", { ms_client_id: null });
      setClientId("");
      await refreshAll();
      pushToast({ tone: "info", message: "已清除自定义微软 Client ID" });
      return "已清除自定义微软 Client ID。";
    });
  }

  const statusLine = msAuth.phase === "browser" ? "正在等待系统浏览器完成微软授权…"
    : msAuth.phase === "device-poll" ? "正在后台等待微软设备码授权完成…"
      : msAuth.phase === "device-start" ? "正在申请微软设备码…"
        : busy ? "正在处理…" : status;

  return <div className="st-columns">
    <section>
      <div className="st-lead"><h2>已添加账号</h2><span>{accounts.length} 个</span></div>
      {!accounts.length && <p className="muted">暂无账号，请在右侧选择登录方式添加。</p>}
      <div className="st-acc-roster">
        {accounts.map((account) => {
          const isCur = account.id === current?.id;
          const confirming = confirmRemoveId === account.id;
          return <div className={`st-acc-card${isCur ? " sel" : ""}`} key={account.id}>
            <PixelFace identity={account.uuid} skinUrl={account.skin_url} />
            <div className="st-acc-info">
              <b>{account.username}</b>
              <small className="mono muted">{accountKindZh(account.kind)} · {accountChannelSub(account)}</small>
            </div>
            <div className="st-acc-actions">
              {isCur ? <span className="st-chip st-active">全局默认</span>
                : <button className="btn" type="button" disabled={locked}
                  onClick={() => setDefaultAccount(account)}>设为默认</button>}
              {confirming ? <>
                <button className="btn danger" type="button" disabled={locked}
                  onClick={() => removeAccount(account)}>确认移除</button>
                <button className="btn" type="button" disabled={locked}
                  onClick={() => setConfirmRemoveId(null)}>取消</button>
              </> : <button className="btn danger" type="button" disabled={locked}
                onClick={() => setConfirmRemoveId(account.id)}>移除</button>}
            </div>
          </div>;
        })}
      </div>
    </section>
    <section>
      <div className="st-lead"><h2>添加账号</h2></div>
      <div className="st-pairs" aria-label="添加方式">
        {(Object.keys(labels) as AccountKind[]).map((item) => <button type="button" className="st-choice"
          key={item} aria-pressed={kind === item} disabled={locked} onClick={() => { if (kind !== item) roles.clear(); setKind(item); }}>{labels[item]}</button>)}
      </div>
      {kind === "microsoft" ? <>
        <details className="st-panel-note" open={advancedOpen}
          onToggle={(event) => setAdvancedOpen(event.currentTarget.open)}>
          <summary className="st-ms-summary">
            <span>微软登录高级设置</span>
            <span className={msChip.cls}>{msChip.label}</span>
          </summary>
          {!msConfigured && <p className="muted st-ms-hint">
            当前未检测到内置或环境变量 Client ID，请填写已通过 Mojang API 白名单审核的应用 Client ID 并保存。
          </p>}
          <label className="st-field">自定义 Client ID（可选，保存后自动生效）
            <input value={clientId} disabled={locked} spellCheck={false}
              onChange={(event) => setClientId(event.currentTarget.value)}
              placeholder="留空使用内置或环境变量 DMC_MS_CLIENT_ID" />
          </label>
          <div className="st-actions">
            <button className="btn" type="button"
              disabled={locked || !clientId.trim() || clientId.trim() === savedClientId}
              onClick={saveClientId}>保存 Client ID</button>
            <button className="btn" type="button"
              disabled={locked || (!savedClientId && !clientId.trim())}
              onClick={clearClientId}>清除</button>
          </div>
        </details>
        <div className="st-actions">
          <button className="cta" type="button" disabled={locked}
            onClick={() => { setStatus(""); void msAuth.startBrowser(); }}>浏览器授权</button>
          <button className="btn" type="button" disabled={locked}
            onClick={() => { setStatus(""); void msAuth.startDevice(); }}>获取 8 位设备码</button>
          {msAuth.phase === "browser" && <button className="btn danger" type="button"
            onClick={msAuth.cancel}>取消等待</button>}
        </div>
        {msAuth.device && <div className="st-panel-note acc-device-box">
          <strong className="st-device-code">{msAuth.device.user_code}</strong>
          <small className="muted">
            有效期 {Math.ceil(msAuth.device.expires_in_secs / 60)} 分钟 · {msAuth.deviceCopied ? "已复制设备码" : "请复制上方设备码"}，正在后台等待网页授权完成…
          </small>
          <div className="st-actions">
            <button className="cta" type="button"
              onClick={() => void msAuth.copyAndOpenDeviceLink()}>复制并打开授权页</button>
            <button className="btn danger" type="button"
              onClick={msAuth.cancel}>取消等待</button>
          </div>
        </div>}
      </> : <form key={kind} onSubmit={submit}>
        {kind === "yggdrasil" && <>
          <div className="st-actions">
            {presets.map(({ name, api_url }) => <button className="btn" type="button" key={api_url}
              disabled={locked} onClick={() => inspect(api_url, true)}>{name}</button>)}
          </div>
          <label className="st-field">皮肤站地址
            <input required disabled={locked} value={server} placeholder="HTTPS 地址或 authlib-injector 快捷链接"
              onChange={(event) => updateServer(event.currentTarget.value)}
              onPaste={(event) => {
                const value = event.clipboardData.getData("text/plain").trim();
                if (!value.startsWith("authlib-injector:") || locked) return;
                event.preventDefault();
                inspect(value, false);
              }}
              onDragOver={(event) => event.preventDefault()} onDrop={(event) => {
                event.preventDefault();
                if (!locked) inspect(event.dataTransfer.getData("text/uri-list").split(/\r?\n/)
                  .find((line) => line && !line.startsWith("#")) ?? event.dataTransfer.getData("text/plain"), false);
              }} />
          </label>
          <button type="button" className="btn" disabled={locked || !server.trim()}
            onClick={() => inspect(server, true)}>检查皮肤站接口</button>
          {probe?.cross_origin_redirect && <label className="st-check"><input name="origin" type="checkbox" required />
            同意向 {probe.resolved_origin} 提交登录凭据
          </label>}
        </>}
        <label className="st-field">{kind === "offline" ? "玩家名称" : "邮箱或角色名"}
          <input name="username" required disabled={locked} autoComplete="username" onChange={roles.clear} />
        </label>
        {kind === "offline" ? <>
          <label className="st-field">自定义 UUID（可选）<input name="uuid" /></label>
          <OfflineSkinPicker
            skinUrl={offlineSkinUrl}
            disabled={locked}
            onChange={setOfflineSkinUrl}
            onError={(message) => pushToast({ tone: "error", message })}
          />
        </> : <label className="st-field">密码<input name="password" type="password" disabled={locked} autoComplete="off" required /></label>}
        {kind === "yggdrasil" && roles.profiles.length > 0 && <div className="st-field"><span>绑定角色</span>
          <SwSelect label="绑定角色" value={roles.selected} options={roles.profiles.map(({ id, name }) => ({ value: id, label: name }))}
            onChange={roles.select} disabled={locked} />
        </div>}
        <label className="st-check"><input type="checkbox" name="setDefault" defaultChecked />设为默认账号</label>
        <button className="cta" type="submit" disabled={locked}>{kind === "offline" ? "创建账号" : "登录皮肤站"}</button>
      </form>}
      {statusLine && <p className="st-status" role="status">{statusLine}</p>}
    </section>
  </div>;
});
