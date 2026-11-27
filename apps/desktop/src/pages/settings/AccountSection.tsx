/** 管理默认账号与三种登录方式，采用 v26 账号名册卡、内联移除确认与原生浏览器授权。 */
import { useCallback, useRef, useState, type FormEvent } from "react";
import { dmcCall, openExternalUrl, toDmcError } from "@/api/dmc";
import type { AccountKind, AccountRecord } from "@/api/types";
import {
  accountChannelSub, accountKindZh, parseAvailableProfiles, resolveActiveAccount,
  type DeviceCodeState, type SkinProfileOption,
} from "@/components/accountHelpers";
import { PixelFace } from "@/components/PixelFace";
import { SwSelect } from "@/components/SwSelect";
import { STATIC_TTL_MS, useCachedQuery, yggPresetsKey } from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import { useSettingsAction } from "./settingsActions";

const labels: Record<AccountKind, string> = { microsoft: "微软正版", yggdrasil: "外置皮肤站", offline: "离线账号" };
interface SkinPreset { name: string; api_url: string }
interface SkinProbe { api_url: string; resolved_origin: string; cross_origin_redirect: boolean }

export function AccountSection() {
  const { state, refreshAll, pushToast } = useAppStore();
  const { accounts, default_account_id } = state.accounts;
  const { defaultAccount: current } = resolveActiveAccount(accounts, default_account_id);
  const [kind, setKind] = useState<AccountKind>("microsoft");
  const [device, setDevice] = useState<DeviceCodeState>();
  const [clientId, setClientId] = useState("");
  const loadPresets = useCallback(() => dmcCall<SkinPreset[]>("auth.yggdrasil_presets"), []);
  const presetsQuery = useCachedQuery<SkinPreset[]>(yggPresetsKey(), loadPresets, { ttlMs: STATIC_TTL_MS });
  const presets = presetsQuery.data ?? [];
  const [server, setServer] = useState("");
  const [probe, setProbe] = useState<SkinProbe>();
  const [profiles, setProfiles] = useState<SkinProfileOption[]>([]);
  const [profileId, setProfileId] = useState("");
  const [confirmRemoveId, setConfirmRemoveId] = useState<string | null>(null);
  const { busy, run, status } = useSettingsAction();
  const latestProbe = useRef(0);

  function updateServer(value: string) {
    latestProbe.current++;
    setServer(value);
    setProbe(undefined);
    setProfiles([]);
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
        await changeAccount("auth.create_offline", { username, custom_uuid, set_as_default });
        form.reset();
      } else {
        try {
          await changeAccount("auth.login_yggdrasil", {
            server_url: server.trim(), username, password: String(fields.get("password") ?? ""), set_as_default,
            profile_id: profiles.some(({ id }) => id === profileId) ? profileId : profiles[0]?.id ?? null,
            confirmed_api_origin: fields.has("origin") ? probe?.resolved_origin : null,
          });
          form.reset();
          setProfiles([]);
        } catch (failure) {
          const available = parseAvailableProfiles(toDmcError(failure).hint);
          if (!available.length) throw failure;
          setProfiles(available);
          setProfileId(available[0].id);
          return "请选择要绑定的角色，重新输入密码后登录。";
        }
      }
      return "账号已添加。";
    });
  }

  function microsoft(command: "auth.login_microsoft_browser" | "auth.poll_microsoft_device") {
    const handle = device?.device_handle_id;
    if (command === "auth.poll_microsoft_device" && !handle) return;
    void run(async () => {
      try {
        await changeAccount(command, command === "auth.poll_microsoft_device"
          ? { device_handle_id: handle, set_as_default: true }
          : { client_id: clientId.trim() || undefined, set_as_default: true });
        return "微软账号已添加并设为默认。";
      } finally {
        if (command === "auth.poll_microsoft_device") setDevice(undefined);
      }
    });
  }

  async function openDeviceVerification() {
    if (!device) return;
    try { await navigator.clipboard.writeText(device.user_code); } catch { /* 剪贴板不可用时仍打开页面。 */ }
    pushToast({ tone: "info", message: `已复制设备码 ${device.user_code}，正在打开微软授权页` });
    void openExternalUrl(device.verification_uri).catch((failure) => {
      pushToast({ tone: "error", message: "打开微软授权页面失败", error: toDmcError(failure) });
    });
  }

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
                : <button className="btn" type="button" disabled={busy}
                  onClick={() => setDefaultAccount(account)}>设为默认</button>}
              {confirming ? <>
                <button className="btn danger" type="button" disabled={busy}
                  onClick={() => removeAccount(account)}>确认移除</button>
                <button className="btn" type="button" disabled={busy}
                  onClick={() => setConfirmRemoveId(null)}>取消</button>
              </> : <button className="btn danger" type="button" disabled={busy}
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
          key={item} aria-pressed={kind === item} disabled={busy} onClick={() => setKind(item)}>{labels[item]}</button>)}
      </div>
      {kind === "microsoft" ? <>
        <details className="st-panel-note"><summary>微软登录高级设置</summary>
          <label className="st-field">Client ID（可选）
            <input value={clientId} disabled={busy} onChange={(event) => setClientId(event.currentTarget.value)}
              placeholder="留空使用启动器的默认 Client ID" />
          </label>
        </details>
        <div className="st-actions">
          <button className="cta" type="button" disabled={busy}
            onClick={() => microsoft("auth.login_microsoft_browser")}>浏览器授权</button>
          <button className="btn" type="button" disabled={busy} onClick={() => void run(async () => {
            setDevice(undefined);
            setDevice(await dmcCall<DeviceCodeState>("auth.start_microsoft_device", { client_id: clientId.trim() || undefined }));
          })}>获取 8 位设备码</button>
        </div>
        {device && <div className="st-panel-note acc-device-box">
          <strong className="st-device-code">{device.user_code}</strong>
          <small>有效期 {Math.ceil(device.expires_in_secs / 60)} 分钟</small>
          <div className="st-actions">
            <button className="btn" type="button" disabled={busy}
              onClick={() => void openDeviceVerification()}>复制并打开授权页</button>
            <button className="cta" type="button" disabled={busy}
              onClick={() => microsoft("auth.poll_microsoft_device")}>轮询授权结果</button>
          </div>
        </div>}
      </> : <form key={kind} onSubmit={submit}>
        {kind === "yggdrasil" && <>
          <div className="st-actions">
            {presets.map(({ name, api_url }) => <button className="btn" type="button" key={api_url}
              disabled={busy} onClick={() => inspect(api_url, true)}>{name}</button>)}
          </div>
          <label className="st-field">皮肤站地址
            <input required value={server} placeholder="HTTPS 地址或 authlib-injector 快捷链接"
              onChange={(event) => updateServer(event.currentTarget.value)}
              onPaste={(event) => {
                const value = event.clipboardData.getData("text/plain").trim();
                if (!value.startsWith("authlib-injector:") || busy) return;
                event.preventDefault();
                inspect(value, false);
              }}
              onDragOver={(event) => event.preventDefault()} onDrop={(event) => {
                event.preventDefault();
                if (!busy) inspect(event.dataTransfer.getData("text/uri-list").split(/\r?\n/)
                  .find((line) => line && !line.startsWith("#")) ?? event.dataTransfer.getData("text/plain"), false);
              }} />
          </label>
          <button type="button" className="btn" disabled={busy || !server.trim()}
            onClick={() => inspect(server, true)}>检查皮肤站接口</button>
          {probe?.cross_origin_redirect && <label className="st-check"><input name="origin" type="checkbox" required />
            同意向 {probe.resolved_origin} 提交登录凭据
          </label>}
        </>}
        <label className="st-field">{kind === "offline" ? "玩家名称" : "邮箱或角色名"}
          <input name="username" required autoComplete="username" />
        </label>
        {kind === "offline"
          ? <label className="st-field">自定义 UUID（可选）<input name="uuid" /></label>
          : <label className="st-field">密码<input name="password" type="password" autoComplete="off" required /></label>}
        {kind === "yggdrasil" && profiles.length > 0 && <div className="st-field"><span>绑定角色</span>
          <SwSelect label="绑定角色" value={profileId} options={profiles.map(({ id, name }) => ({ value: id, label: name }))}
            onChange={setProfileId} disabled={busy} />
        </div>}
        <label className="st-check"><input type="checkbox" name="setDefault" defaultChecked />设为默认账号</label>
        <button className="cta" type="submit" disabled={busy}>{kind === "offline" ? "创建账号" : "登录皮肤站"}</button>
      </form>}
      {(busy || status) && <p className="st-status" role="status">{busy ? "正在处理…" : status}</p>}
    </section>
  </div>;
}
