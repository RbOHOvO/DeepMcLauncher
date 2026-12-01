/** 管理首页账号切换、版本账号绑定与登录渠道。 */
import { memo, useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";
import type { AccountKind, AccountRecord, DmcError, InstanceRecord } from "@/api/types";
import { useAppActions, useAppSelector } from "@/state/store";
import { accountKindZh, openSettingsSection, resolveActiveAccount } from "./accountHelpers";
import { clearCapturedBinding, snapshotBinding, type AuthTargetSnapshot } from "./accountBinding";
import { AccountRoster } from "./AccountRoster";
import { SwSelect } from "./SwSelect";
import { useMicrosoftAuthFlow } from "./useMicrosoftAuthFlow";
import { useAccountLoginForm } from "./useAccountLoginForm";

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

export const AccountPopover = memo(function AccountPopover({ instance, open, inert, panelRef, onClose }: Props) {
  useLayoutEffect(() => {
    if (open) panelRef.current?.focus({ preventScroll: true });
  }, [open, panelRef]);
  const accountList = useAppSelector((s) => s.accounts);
  const instances = useAppSelector((s) => s.instances);
  const { navigate, pushToast, refreshAll } = useAppActions();
  const { accounts, default_account_id, microsoft_auth } = accountList;
  const resolved = resolveActiveAccount(accounts, default_account_id, instance);
  const msConfigured = microsoft_auth?.configured !== false;

  const [addOpen, setAddOpen] = useState(false);
  const [kind, setKind] = useState<AccountKind>("offline");
  const [busy, setBusy] = useState(false);
  const [busyLabel, setBusyLabel] = useState("");
  const [error, setError] = useState<DmcError>();
  const aliveRef = useRef(true);
  const selectTimerRef = useRef<number | null>(null);
  const busyRef = useRef(false);
  const instancesRef = useRef(instances);
  instancesRef.current = instances;
  const openRef = useRef(open);
  openRef.current = open;

  function captureAuthTarget() {
    return snapshotBinding(instance);
  }

  async function restoreDefault() {
    const target = captureAuthTarget();
    if (!target || isBusy || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(undefined);
    try {
      await clearCapturedBinding(target, instancesRef.current);
      await refreshAll();
      pushToast({ tone: "success", message: "当前版本已恢复使用全局默认账号" });
    } catch (failure) {
      setError(toDmcError(failure));
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }

  async function finishAccountSwitch(account: AccountRecord, verb: string, target: AuthTargetSnapshot | null) {
    if (target && target.overrideAccountId.trim() !== account.id) {
      try {
        await clearCapturedBinding(target, instancesRef.current);
      } catch (failure) {
        // 全局账号已经写入；单独报告版本解绑失败，保留面板以便重试。
        await refreshAll();
        setError(toDmcError(failure));
        pushToast({ tone: "info", message: `全局默认已切换，版本「${target.instanceName}」的绑定未更新。` });
        return;
      }
    }
    await refreshAll();
    if (openRef.current) onClose();
    pushToast({ tone: "success", message: `${verb}：${account.username}（${accountKindZh(account.kind)}）` });
  }

  const onLoginSuccess = (account: AccountRecord, target: AuthTargetSnapshot | null) =>
    finishAccountSwitch(account, "已添加并切换账号", target);
  const onLoginCancel = () => pushToast({ tone: "info", message: "已取消登录" });
  const login = useAccountLoginForm({
    kind, captureTarget: captureAuthTarget, onSuccess: onLoginSuccess, onCancel: onLoginCancel, onError: setError,
  });
  const msAuth = useMicrosoftAuthFlow<AuthTargetSnapshot | null>({
    disabled: busy || Boolean(login.busyLabel),
    captureContext: captureAuthTarget,
    onSuccess: onLoginSuccess,
    onCancel: onLoginCancel,
    onError: setError,
    pushToast,
  });

  const isBusy = busy || Boolean(login.busyLabel) || msAuth.busy;
  const activeBusyLabel = msAuth.busyLabel || login.busyLabel || busyLabel;

  useEffect(() => {
    if (!open) return;
    setAddOpen(accounts.length === 0);
    setError(undefined);
  }, [open, accounts.length]);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (selectTimerRef.current !== null) {
        window.clearTimeout(selectTimerRef.current);
        selectTimerRef.current = null;
      }
    };
  }, []);

  function openSettingsAccounts() {
    openSettingsSection("account");
    onClose();
    navigate("settings");
  }

  async function selectAccount(entry: AccountRecord) {
    if (isBusy || busyRef.current) return;
    if (entry.id === resolved.active?.id && entry.id === default_account_id) {
      onClose();
      return;
    }
    const capturedTarget = captureAuthTarget();
    busyRef.current = true;
    setError(undefined);
    // 快速切换直接关闭面板，慢操作才显示忙碌提示，避免按钮闪动。
    selectTimerRef.current = window.setTimeout(() => {
      selectTimerRef.current = null;
      if (aliveRef.current && busyRef.current) {
        setBusy(true);
        setBusyLabel("正在切换账号…");
      }
    }, 180);
    try {
      await dmcCall("auth.set_default", { account_id: entry.id });
      if (aliveRef.current) await finishAccountSwitch(entry, "已切换账号", capturedTarget);
    } catch (failure) {
      if (aliveRef.current) setError(toDmcError(failure));
    } finally {
      if (selectTimerRef.current !== null) {
        window.clearTimeout(selectTimerRef.current);
        selectTimerRef.current = null;
      }
      busyRef.current = false;
      if (aliveRef.current) {
        setBusy(false);
        setBusyLabel("");
      }
    }
  }

  return (
    <section className="pop" id="panel" data-panel="account" role="dialog" aria-labelledby="panel-title"
      inert={inert} hidden={!open} ref={panelRef} tabIndex={-1}
      onKeyDown={(event) => { if (event.key === "Escape") onClose(); }}>
      <header>
        <h2 id="panel-title">账号切换（{accounts.length}）</h2>
        <button type="button" className="close" aria-label="关闭账号列表" onClick={onClose}>×</button>
      </header>

      <AccountRoster accounts={accounts} resolved={resolved} instanceName={instance?.name} busy={isBusy}
        onSelect={(entry) => void selectAccount(entry)} onRestore={() => void restoreDefault()} />

      {addOpen ? <div className="acc-add-box">
        <div className="acc-kind-tabs" role="tablist" aria-label="登录渠道">
          {CHANNELS.map(([item, label]) => <button key={item} type="button" role="tab"
            aria-selected={kind === item} className={kind === item ? "sel" : ""} disabled={isBusy}
            onClick={() => { setKind(item); setError(undefined); msAuth.cancel(); login.clearDiscovery(); }}>
            {label}
          </button>)}
        </div>

        {kind === "microsoft" ? <div className="acc-ms-box">
          {!msConfigured && <div className="notice amber acc-ms-notice" role="status">
            <div>
              <strong>未配置微软 Client ID</strong>
              <p className="micro">请先前往「设置 → 账号管理」填写已过审的 Client ID 后再发起正版登录。</p>
            </div>
            <button type="button" className="btn acc-mini-btn" onClick={openSettingsAccounts}>前往配置 →</button>
          </div>}
          <div className="acc-ms-actions">
            <button type="button" className="cta acc-mini-cta" disabled={isBusy}
              onClick={() => { setError(undefined); void msAuth.startBrowser(); }}>浏览器授权登录</button>
            <button type="button" className="btn acc-mini-btn" disabled={isBusy}
              onClick={() => { setError(undefined); void msAuth.startDevice(); }}>8 位设备码</button>
          </div>
          {msAuth.device && <div className="acc-device-box">
            <strong className="acc-device-code st-device-code">{msAuth.device.user_code}</strong>
            <small className="micro muted">
              {msAuth.deviceCopied ? "已复制设备码" : "请复制上方设备码"}，完成网页授权后将自动登录
              （有效期 {Math.ceil(msAuth.device.expires_in_secs / 60)} 分钟）
            </small>
            <div className="acc-ms-actions">
              <button type="button" className="cta acc-mini-cta"
                onClick={() => void msAuth.copyAndOpenDeviceLink()}>复制并打开授权页</button>
              <button type="button" className="btn danger acc-mini-btn"
                onClick={msAuth.cancel}>取消等待</button>
            </div>
          </div>}
          <div className="acc-add-foot">
            <button type="button" className="btn acc-mini-btn" onClick={openSettingsAccounts}>高级设置 →</button>
            {msAuth.busy && !msAuth.device
              ? <button type="button" className="btn danger acc-mini-btn" onClick={msAuth.cancel}>取消等待</button>
              : !isBusy && accounts.length > 0 && (
                <button type="button" className="btn acc-mini-btn" onClick={() => setAddOpen(false)}>收起</button>
              )}
          </div>
        </div> : <form className="acc-form" onSubmit={(event) => {
          event.preventDefault();
          if (!isBusy) void login.submit(event.currentTarget);
        }}>
          {kind === "yggdrasil" && <>
            {login.presets.length > 0 && <div className="acc-presets">
              {login.presets.map((preset) => <button key={preset.api_url} type="button"
                className={`acc-preset-chip${login.server === preset.api_url ? " sel" : ""}`} disabled={isBusy}
                onClick={() => login.changeServer(preset.api_url)}>{preset.name}</button>)}
            </div>}
            <input type="url" required disabled={isBusy} value={login.server} spellCheck={false}
              placeholder="皮肤站 HTTPS 地址（如 https://littleskin.cn/api/yggdrasil）"
              onChange={(event) => login.changeServer(event.currentTarget.value)} />
          </>}
          <input name="username" required disabled={isBusy} autoComplete="username" onChange={login.clearRoles}
            placeholder={kind === "offline" ? "输入离线玩家名称（回车立即添加）" : "输入皮肤站邮箱或角色名"} />
          {kind === "yggdrasil" && <>
            <input name="password" type="password" required disabled={isBusy} autoComplete="current-password"
              placeholder="输入皮肤站登录密码" />
            {login.origin && <label className="st-check acc-consent">
              <input type="checkbox" name="confirmedOrigin" required disabled={isBusy} />
              <span>确认向 <code>{login.origin}</code> 发送凭据</span>
            </label>}
            {login.profiles.length > 0 && <SwSelect label="选择皮肤站角色" value={login.profileId} disabled={isBusy}
              options={login.profiles.map(({ id, name }) => ({ value: id, label: name }))} onChange={login.setProfileId} />}
          </>}
          <div className="acc-add-foot">
            <button type="button" className="btn acc-mini-btn" disabled={isBusy}
              onClick={openSettingsAccounts}>管理全部 →</button>
            <div className="acc-foot-right">
              {accounts.length > 0 && <button type="button" className="btn acc-mini-btn" disabled={isBusy}
                onClick={() => { setAddOpen(false); setError(undefined); }}>取消</button>}
              <button type="submit" className="cta acc-mini-cta" disabled={isBusy}>
                {isBusy ? activeBusyLabel || "处理中…" : kind === "offline" ? "添加并切换" : "登录并切换"}
              </button>
            </div>
          </div>
        </form>}
      </div> : <div className="acc-pop-footer">
        <button type="button" className="btn acc-mini-btn" disabled={isBusy}
          onClick={() => { setAddOpen(true); setError(undefined); }}>＋ 添加账号</button>
        <button type="button" className="btn acc-mini-btn" disabled={isBusy}
          onClick={openSettingsAccounts}>管理全部 →</button>
      </div>}

      {isBusy && activeBusyLabel && <p className="micro acc-busy-line" role="status">{activeBusyLabel}</p>}
      {error && <div className="notice bad acc-error" role="alert">
        <div>
          <strong>{error.message}</strong>
          {error.hint && !login.profiles.length && !login.origin && <p className="micro">{error.hint}</p>}
        </div>
      </div>}
    </section>
  );
});
