//! 可跳过的两步启动引导，确认 DataRoot 后可选添加游戏账号。
import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { cancelDmcCall, dmcCall, toDmcError } from "@/api/dmc";
import { HostPathButton } from "@/components/HostPathButton";
import type { AccountKind, DiskSpace, DmcError } from "@/api/types";
import { diskSpaceKey, fetchCached } from "@/state/dataCache";
import { useAppActions, useAppSelector } from "@/state/store";
import { useDataRootDraft } from "@/state/useDataRootDraft";
import { formatGiB } from "@/utils/format";
import { parseAvailableProfiles } from "./accountHelpers";
import { SwSelect, type SwOption } from "./SwSelect";

const accountOptions: SwOption<AccountKind>[] = [
  { value: "offline", label: "离线账号" },
  { value: "microsoft", label: "Microsoft 正版" },
  { value: "yggdrasil", label: "外置皮肤站" },
];

const loginCommands: Record<AccountKind, string> = {
  offline: "auth.create_offline",
  microsoft: "auth.login_microsoft_browser",
  yggdrasil: "auth.login_yggdrasil",
};

export function FirstRunWizard({ onClose, inert }: { onClose: () => void; inert: boolean }) {
  const dataRoot = useAppSelector((s) => s.config?.data_root);
  const { refreshAll } = useAppActions();
  const [step, setStep] = useState(1);
  const [disks, setDisks] = useState<DiskSpace>();
  const root = useDataRootDraft();
  const [kind, setKind] = useState<AccountKind>("offline");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<DmcError>();
  const [origin, setOrigin] = useState("");
  const [profiles, setProfiles] = useState<SwOption<string>[]>([]);
  const [profile, setProfile] = useState("");
  const dialog = useRef<HTMLElement>(null);
  const accountCallId = useRef<string | null>(null);

  function cancelAccount() {
    const id = accountCallId.current;
    accountCallId.current = null;
    if (id) void cancelDmcCall(id).catch(() => false);
  }

  function skipAccount() {
    cancelAccount();
    onClose();
  }

  useEffect(() => cancelAccount, []);

  useEffect(() => {
    let active = true;
    void fetchCached(diskSpaceKey(), () => dmcCall<DiskSpace>("system.disk_space")).then(
      (space) => { if (active) setDisks(space); },
      (failure: unknown) => { if (active) setError(toDmcError(failure)); },
    );
    return () => { active = false; };
  }, []);

  useEffect(() => {
    if (!inert) dialog.current?.focus();
  }, [inert, step]);

  function handleKeys(event: KeyboardEvent<HTMLElement>) {
    if (event.key === "Escape" && !busy) onClose();
    if (event.key !== "Tab") return;
    const items = [...event.currentTarget.querySelectorAll<HTMLElement>("button, input")]
      .filter((item) => item.tabIndex >= 0 && !item.matches(":disabled") && !item.closest("[hidden]"));
    const destination = event.shiftKey ? items.at(-1) : items[0];
    const boundary = event.shiftKey ? items[0] : items.at(-1);
    if (document.activeElement === boundary || (document.activeElement === dialog.current && event.shiftKey)) {
      event.preventDefault();
      destination?.focus();
    }
  }

  async function next(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setBusy(true);
    setError(undefined);
    const nextPath = root.path.trim();
    try {
      if (root.hasTicket || (nextPath && nextPath !== disks?.data_root && nextPath !== dataRoot)) {
        await root.save();
        await refreshAll();
      }
      setStep(2);
    } catch (failure) {
      setError(toDmcError(failure));
    } finally {
      setBusy(false);
    }
  }

  async function addAccount(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (accountCallId.current) return;
    const form = event.currentTarget;
    const fields = new FormData(form);
    const params: Record<string, unknown> = { set_as_default: true };
    if (kind !== "microsoft") params.username = String(fields.get("username") ?? "").trim();
    if (kind === "yggdrasil") {
      params.server_url = String(fields.get("server") ?? "").trim();
      params.password = fields.get("password");
      if (origin && fields.has("confirmedOrigin")) params.confirmed_api_origin = origin;
      if (profile) params.profile_id = profile;
    }
    const callId = `onboarding_auth_${crypto.randomUUID()}`;
    accountCallId.current = callId;
    setBusy(true);
    setError(undefined);
    try {
      await dmcCall(loginCommands[kind], params, undefined, callId);
      if (accountCallId.current !== callId) return;
      form.reset();
      await refreshAll();
      if (accountCallId.current === callId) onClose();
    } catch (failure) {
      if (accountCallId.current !== callId) return;
      const reason = toDmcError(failure);
      const hint = reason.hint ?? "";
      const nextProfiles = parseAvailableProfiles(hint).map(({ id, name }) => ({ value: id, label: name }));
      if (nextProfiles.length) {
        setProfiles(nextProfiles);
        setProfile(nextProfiles[0].value);
      }
      if (hint.startsWith("resolved_origin=")) setOrigin(hint.slice("resolved_origin=".length));
      setError(reason);
    } finally {
      if (accountCallId.current === callId) {
        accountCallId.current = null;
        setBusy(false);
      }
    }
  }

  function clearDiscovery() {
    setOrigin("");
    setProfiles([]);
    setProfile("");
  }

  return (
    <div className="wizard-layer" inert={inert}>
      <section className="wizard-panel" ref={dialog} tabIndex={-1} role="dialog" aria-modal={!inert}
        aria-labelledby="wizard-title" onKeyDown={handleKeys}>
        <header className="bar"><h2 id="wizard-title">{step === 1 ? "游戏数据目录" : "添加游戏账号"}</h2>
          <span className="mono">0{step} / 02</span>
        </header>
        {step === 1 ? (
          <form onSubmit={(event) => void next(event)}>
            <p>当前目录 <code>{disks?.data_root ?? dataRoot ?? "系统默认位置"}</code></p>
            {disks?.disks.length ? (
              <div className="wizard-disks">
                {disks.disks.map((disk) => (
                  <div className="bar" key={disk.mount_point}>
                    <span>{disk.name || disk.mount_point}</span>
                    <span className="mono">{formatGiB(disk.available_bytes, { precision: 1 })} 可用</span>
                  </div>
                ))}
              </div>
            ) : null}
            <div className="wizard-field"><label htmlFor="wizard-root">自定义目录（可选）</label>
              <div className="host-path-row">
                <input id="wizard-root" value={root.path} onChange={(event) => root.edit(event.currentTarget.value)}
                  spellCheck={false} placeholder="填写绝对路径" disabled={busy} />
                <HostPathButton kind="directory" disabled={busy} onPicked={root.select}>选择目录…</HostPathButton>
              </div>
            </div>
            <footer><button type="button" className="btn" onClick={onClose} disabled={busy}>跳过引导</button>
              <button type="submit" className="btn pri" disabled={busy}>
                {busy && root.hasTicket ? "等待目录变更确认…" : busy ? "正在保存" : "继续"}
              </button></footer>
          </form>
        ) : (
          <form onSubmit={(event) => void addAccount(event)}>
            <SwSelect label="登录方式" options={accountOptions} value={kind} disabled={busy}
              onChange={(value) => { setKind(value); setError(undefined); clearDiscovery(); }} />
            {kind === "microsoft" && <p>登录将在系统浏览器中继续。</p>}
            {kind === "yggdrasil" && (
              <label className="wizard-field">皮肤站地址
                <input name="server" required disabled={busy} onChange={clearDiscovery} spellCheck={false} />
              </label>
            )}
            {kind !== "microsoft" && (
              <label className="wizard-field">{kind === "offline" ? "玩家名称" : "皮肤站账号"}
                <input key={kind} name="username" required disabled={busy} onChange={clearDiscovery} />
              </label>
            )}
            {kind === "yggdrasil" && (
              <label className="wizard-field">密码
                <input type="password" name="password" required disabled={busy} autoComplete="current-password" />
              </label>
            )}
            {kind === "yggdrasil" && origin && (
              <label className="wizard-consent">
                <input key={origin} type="checkbox" name="confirmedOrigin" required disabled={busy} />
                <span>确认向 <code>{origin}</code> 发送登录凭据</span>
              </label>
            )}
            {kind === "yggdrasil" && profiles.length > 0 && (
              <SwSelect label="皮肤站角色" options={profiles} value={profile} onChange={setProfile} disabled={busy} />
            )}
            <footer>
              <button type="button" className="btn" onClick={() => { setStep(1); setError(undefined); }} disabled={busy}>返回</button>
              <button type="button" className="btn" onClick={skipAccount}>跳过账号</button>
              <button type="submit" className="btn pri" disabled={busy}>{busy ? "正在登录" : kind === "offline" ? "创建账号" : "登录"}</button>
            </footer>
          </form>
        )}
        {error && (
          <div className="notice bad" role="alert">
            <code>{error.code}</code><p>{error.message}</p>
            {error.hint && !profiles.length && !origin && <p>{error.hint}</p>}
          </div>
        )}
      </section>
    </div>
  );
}
