/** 首页多账号快速切换与内联三渠道登录弹层（对标 v26 网页端与 PCL）。 */
import { useCallback, useEffect, useRef, useState, type FormEvent, type RefObject } from "react";
import { cancelDmcCall, dmcCall, openExternalUrl, toDmcError } from "@/api/dmc";
import type { AccountKind, AccountRecord, DmcError, InstanceRecord } from "@/api/types";
import { STATIC_TTL_MS, useCachedQuery, yggPresetsKey } from "@/state/dataCache";
import { useAppStore } from "@/state/store";
import {
  accountChannelSub, accountKindZh, openSettingsSection, parseAvailableProfiles,
  resolveActiveAccount, type DeviceCodeState, type SkinProfileOption,
} from "./accountHelpers";
import { PixelFace } from "./PixelFace";
import { SwSelect } from "./SwSelect";

interface SkinPreset { name: string; api_url: string }
interface Props {
  instance?: InstanceRecord;
  open: boolean;
  inert: boolean;
  panelRef: RefObject<HTMLElement | null>;
  onClose: () => void;
}

const CHANNELS: readonly [AccountKind, string][] = [
  ["microsoft", "微软正版"],
  ["yggdrasil", "外置皮肤站"],
  ["offline", "离线登录"],
];

export function AccountPopover({ instance, open, inert, panelRef, onClose }: Props) {
  const { state, navigate, pushToast, refreshAll } = useAppStore();
  const { accounts, default_account_id } = state.accounts;
  const { active, overrideAccount } = resolveActiveAccount(accounts, default_account_id, instance);

  const [addOpen, setAddOpen] = useState(false);
  const [kind, setKind] = useState<AccountKind>("offline");
  const [busy, setBusy] = useState(false);
  const [busyLabel, setBusyLabel] = useState("");
  const [error, setError] = useState<DmcError>();
  const [device, setDevice] = useState<DeviceCodeState>();
  const loadPresets = useCallback(() => dmcCall<SkinPreset[]>("auth.yggdrasil_presets"), []);
  const presetsQuery = useCachedQuery<SkinPreset[]>(yggPresetsKey(), loadPresets, { ttlMs: STATIC_TTL_MS });
  const presets = presetsQuery.data ?? [];
  const [server, setServer] = useState("");
  const [origin, setOrigin] = useState("");
  const [profiles, setProfiles] = useState<SkinProfileOption[]>([]);
  const [profileId, setProfileId] = useState("");
  const callIdRef = useRef<string | null>(null);
  const busyRef = useRef(false);

  useEffect(() => {
    if (!open) return;
    setAddOpen(accounts.length === 0);
    setError(undefined);
    setDevice(undefined);
  }, [open, accounts.length]);

  useEffect(() => {
    if (kind === "yggdrasil" && !server && presets[0]?.api_url) {
      setServer(presets[0].api_url);
    }
  }, [kind, server, presets]);

  function clearYggDiscovery() {
    setOrigin("");
    setProfiles([]);
    setProfileId("");
  }

  function cancelPending() {
    const id = callIdRef.current;
    if (id) void cancelDmcCall(id).catch(() => false);
  }

  function openSettingsAccounts() {
    openSettingsSection("account");
    onClose();
    navigate("settings");
  }

  async function clearInstanceOverrideIfNeeded(nextId: string) {
    if (!instance || !overrideAccount || overrideAccount.id === nextId) return;
    try {
      await dmcCall("instance.update", { instance_id: instance.id, account: { override_account_id: "" } });
    } catch {
      pushToast({ tone: "info", message: `全局默认已切换，版本「${instance.name}」当前仍保留专属绑定账号。` });
    }
  }

  async function finishAccountSwitch(account: AccountRecord, verb: string) {
    await clearInstanceOverrideIfNeeded(account.id);
    await refreshAll();
    onClose();
    pushToast({ tone: "success", message: `${verb}：${account.username}（${accountKindZh(account.kind)}）` });
  }

  async function selectAccount(entry: AccountRecord) {
    if (busy || busyRef.current) return;
    if (entry.id === active?.id && entry.id === default_account_id) {
      onClose();
      return;
    }
    busyRef.current = true;
    setError(undefined);
    const timer = window.setTimeout(() => {
      if (busyRef.current) { setBusy(true); setBusyLabel("正在切换账号…"); }
    }, 180);
    try {
      await dmcCall("auth.set_default", { account_id: entry.id });
      await finishAccountSwitch(entry, "已切换账号");
    } catch (failure) {
      setError(toDmcError(failure));
    } finally {
      window.clearTimeout(timer);
      busyRef.current = false;
      setBusy(false);
      setBusyLabel("");
    }
  }

  async function runAuthCall<T>(label: string, command: string, params: Record<string, unknown>): Promise<T | undefined> {
    const callId = `auth_${crypto.randomUUID()}`;
    callIdRef.current = callId;
    setBusy(true);
    setBusyLabel(label);
    setError(undefined);
    try {
      return await dmcCall<T>(command, params, undefined, callId);
    } catch (failure) {
      const reason = toDmcError(failure);
      if (reason.code === "CANCELLED") {
        pushToast({ tone: "info", message: "已取消登录" });
      } else {
        const available = parseAvailableProfiles(reason.hint);
        if (available.length) {
          setProfiles(available);
          setProfileId(available[0].id);
        }
        if (reason.hint?.startsWith("resolved_origin=")) {
          setOrigin(reason.hint.slice("resolved_origin=".length));
        }
        setError(reason);
      }
      return undefined;
    } finally {
      callIdRef.current = null;
      setBusy(false);
      setBusyLabel("");
    }
  }

  async function startMicrosoftBrowser() {
    if (busy) return;
    const added = await runAuthCall<AccountRecord>("等待浏览器授权…", "auth.login_microsoft_browser", { set_as_default: true });
    if (added) await finishAccountSwitch(added, "已添加并切换账号");
  }

  async function startMicrosoftDevice() {
    if (busy) return;
    setDevice(undefined);
    const result = await runAuthCall<DeviceCodeState>("正在申请设备码…", "auth.start_microsoft_device", {});
    if (result) setDevice(result);
  }

  async function pollMicrosoftDevice() {
    if (busy || !device) return;
    const added = await runAuthCall<AccountRecord>("等待微软授权完成…", "auth.poll_microsoft_device", {
      device_handle_id: device.device_handle_id, set_as_default: true,
    });
    if (added) {
      setDevice(undefined);
      await finishAccountSwitch(added, "已添加并切换账号");
    }
  }

  async function copyAndOpenDeviceLink() {
    if (!device) return;
    try { await navigator.clipboard.writeText(device.user_code); } catch { /* 系统未授权剪贴板时仍打开网页。 */ }
    pushToast({ tone: "info", message: `验证码 ${device.user_code} 已复制，正在打开微软授权页` });
    void openExternalUrl(device.verification_uri).catch((failure) => {
      pushToast({ tone: "error", message: "打开授权页面失败", error: toDmcError(failure) });
    });
  }

  async function submitForm(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    const pwInput = form.elements.namedItem("password");
    if (pwInput instanceof HTMLInputElement) pwInput.value = "";
    const username = String(fields.get("username") ?? "").trim();
    if (!username) {
      setError({ code: "INVALID_PARAMS", message: "请输入角色名或账号。", retryable: false });
      return;
    }
    if (kind === "offline") {
      const added = await runAuthCall<AccountRecord>("正在创建离线账号…", "auth.create_offline", {
        username, set_as_default: true,
      });
      if (added) { form.reset(); await finishAccountSwitch(added, "已添加并切换账号"); }
      return;
    }
    const added = await runAuthCall<AccountRecord>("正在登录皮肤站…", "auth.login_yggdrasil", {
      server_url: server.trim(),
      username,
      password: String(fields.get("password") ?? ""),
      set_as_default: true,
      profile_id: profiles.some(({ id }) => id === profileId) ? profileId : profiles[0]?.id ?? null,
      confirmed_api_origin: origin && fields.has("confirmedOrigin") ? origin : null,
    });
    if (added) { form.reset(); clearYggDiscovery(); await finishAccountSwitch(added, "已添加并切换账号"); }
  }

  return (
    <section className="pop" id="panel" data-panel="account" role="dialog" aria-labelledby="panel-title"
      inert={inert} hidden={!open} ref={panelRef} tabIndex={-1}
      onKeyDown={(event) => { if (event.key === "Escape") onClose(); }}>
      <header>
        <h2 id="panel-title">账号切换（{accounts.length}）</h2>
        <button type="button" className="close" aria-label="关闭账号列表" onClick={onClose}>×</button>
      </header>

      {overrideAccount && instance && <p className="acc-override-note">
        当前版本「{instance.name}」绑定了专属账号 <b>{overrideAccount.username}</b>，在此切换将同步解除绑定。
      </p>}

      {accounts.length > 0 ? <div className="acc-list">
        {accounts.map((entry) => {
          const selected = entry.id === active?.id;
          return <button type="button" key={entry.id} disabled={busy}
            className={`acc-item${selected ? " sel" : ""}`} aria-pressed={selected}
            onClick={() => void selectAccount(entry)}>
            <PixelFace identity={entry.uuid} skinUrl={entry.skin_url} />
            <span className="acc-item-meta">
              <b>{entry.username}</b>
              <small>{accountChannelSub(entry)}</small>
            </span>
            <span className="acc-tag">{accountKindZh(entry.kind)}</span>
          </button>;
        })}
      </div> : <p className="acc-empty-tip">尚未添加游戏账号，请在下方快速登录或创建离线角色。</p>}

      {addOpen ? <div className="acc-add-box">
        <div className="acc-kind-tabs" role="tablist" aria-label="登录渠道">
          {CHANNELS.map(([item, label]) => <button key={item} type="button" role="tab"
            aria-selected={kind === item} className={kind === item ? "sel" : ""} disabled={busy}
            onClick={() => { setKind(item); setError(undefined); setDevice(undefined); clearYggDiscovery(); }}>
            {label}
          </button>)}
        </div>

        {kind === "microsoft" ? <div className="acc-ms-box">
          <div className="acc-ms-actions">
            <button type="button" className="cta acc-mini-cta" disabled={busy}
              onClick={() => void startMicrosoftBrowser()}>浏览器授权登录</button>
            <button type="button" className="btn acc-mini-btn" disabled={busy}
              onClick={() => void startMicrosoftDevice()}>8 位设备码</button>
          </div>
          {device && <div className="acc-device-box">
            <strong className="acc-device-code st-device-code">{device.user_code}</strong>
            <div className="acc-ms-actions">
              <button type="button" className="btn acc-mini-btn" disabled={busy}
                onClick={() => void copyAndOpenDeviceLink()}>复制并打开授权页</button>
              <button type="button" className="cta acc-mini-cta" disabled={busy}
                onClick={() => void pollMicrosoftDevice()}>已完成授权</button>
            </div>
          </div>}
          <div className="acc-add-foot">
            <button type="button" className="btn acc-mini-btn" onClick={openSettingsAccounts}>高级设置 →</button>
            {busy ? <button type="button" className="btn danger acc-mini-btn" onClick={cancelPending}>取消等待</button>
              : accounts.length > 0 && <button type="button" className="btn acc-mini-btn" onClick={() => setAddOpen(false)}>收起</button>}
          </div>
        </div> : <form className="acc-form" onSubmit={(event) => void submitForm(event)}>
          {kind === "yggdrasil" && <>
            {presets.length > 0 && <div className="acc-presets">
              {presets.map((preset) => <button key={preset.api_url} type="button"
                className={`acc-preset-chip${server === preset.api_url ? " sel" : ""}`} disabled={busy}
                onClick={() => { setServer(preset.api_url); clearYggDiscovery(); }}>{preset.name}</button>)}
            </div>}
            <input type="url" required disabled={busy} value={server} spellCheck={false}
              placeholder="皮肤站 HTTPS 地址（如 https://littleskin.cn/api/yggdrasil）"
              onChange={(event) => { setServer(event.currentTarget.value); clearYggDiscovery(); }} />
          </>}
          <input name="username" required disabled={busy} autoComplete="username"
            placeholder={kind === "offline" ? "输入离线玩家名称（回车立即添加）" : "输入皮肤站邮箱或角色名"} />
          {kind === "yggdrasil" && <>
            <input name="password" type="password" required disabled={busy} autoComplete="current-password"
              placeholder="输入皮肤站登录密码" />
            {origin && <label className="st-check acc-consent">
              <input type="checkbox" name="confirmedOrigin" required disabled={busy} />
              <span>确认向 <code>{origin}</code> 发送凭据</span>
            </label>}
            {profiles.length > 0 && <SwSelect label="选择皮肤站角色" value={profileId} disabled={busy}
              options={profiles.map(({ id, name }) => ({ value: id, label: name }))} onChange={setProfileId} />}
          </>}
          <div className="acc-add-foot">
            <button type="button" className="btn acc-mini-btn" disabled={busy}
              onClick={openSettingsAccounts}>管理全部 →</button>
            <div className="acc-foot-right">
              {accounts.length > 0 && <button type="button" className="btn acc-mini-btn" disabled={busy}
                onClick={() => { setAddOpen(false); setError(undefined); }}>取消</button>}
              <button type="submit" className="cta acc-mini-cta" disabled={busy}>
                {busy ? busyLabel || "处理中…" : kind === "offline" ? "添加并切换" : "登录并切换"}
              </button>
            </div>
          </div>
        </form>}
      </div> : <div className="acc-pop-footer">
        <button type="button" className="btn acc-mini-btn" disabled={busy}
          onClick={() => { setAddOpen(true); setError(undefined); }}>＋ 添加账号</button>
        <button type="button" className="btn acc-mini-btn" disabled={busy}
          onClick={openSettingsAccounts}>管理全部 →</button>
      </div>}

      {busy && busyLabel && <p className="micro acc-busy-line" role="status">{busyLabel}</p>}
      {error && <div className="notice bad acc-error" role="alert">
        <div>
          <strong>{error.message}</strong>
          {error.hint && !profiles.length && !origin && <p className="micro">{error.hint}</p>}
        </div>
      </div>}
    </section>
  );
}
