/** 管理离线与皮肤站登录表单，以及服务端要求用户确认的角色和凭据接收地址。 */
import { useEffect, useRef, useState } from "react";
import { cancelDmcCall, dmcCall, toDmcError } from "@/api/dmc";
import type { AccountKind, AccountRecord, DmcError } from "@/api/types";
import { STATIC_TTL_MS, useCachedQuery, yggPresetsKey } from "@/state/dataCache";
import type { AuthTargetSnapshot } from "./accountBinding";
import { useYggdrasilRoles } from "./useYggdrasilRoles";
import { parseAvailableProfiles } from "./accountHelpers";

interface SkinPreset { name: string; api_url: string }

function loadPresets() {
  return dmcCall<SkinPreset[]>("auth.yggdrasil_presets");
}

interface LoginOptions {
  kind: AccountKind;
  captureTarget: () => AuthTargetSnapshot | null;
  onSuccess: (account: AccountRecord, target: AuthTargetSnapshot | null) => Promise<void>;
  onError: (error?: DmcError) => void;
  onCancel: () => void;
}

export function useAccountLoginForm({ kind, captureTarget, onSuccess, onError, onCancel }: LoginOptions) {
  const presetsQuery = useCachedQuery(yggPresetsKey(), loadPresets, { ttlMs: STATIC_TTL_MS });
  const presets = presetsQuery.data ?? [];
  const [server, setServer] = useState("");
  const [origin, setOrigin] = useState("");
  const roles = useYggdrasilRoles();
  const [busyLabel, setBusyLabel] = useState("");
  const callIdRef = useRef<string | null>(null);

  useEffect(() => () => {
    const id = callIdRef.current;
    callIdRef.current = null;
    if (id) void cancelDmcCall(id).catch(() => false);
  }, []);

  const defaultServer = presets[0]?.api_url;
  useEffect(() => {
    if (kind === "yggdrasil" && !server && defaultServer) setServer(defaultServer);
  }, [kind, server, defaultServer]);

  function clearDiscovery() {
    setOrigin("");
    roles.clear();
  }

  function changeServer(url: string) {
    setServer(url);
    // 用户确认的接收地址和角色只对原来的皮肤站有效。
    clearDiscovery();
  }

  function handleFailure(failure: unknown, username: string) {
    const reason = toDmcError(failure);
    if (reason.code === "CANCELLED") {
      onCancel();
      return;
    }
    const available = parseAvailableProfiles(reason.hint);
    if (available.length) {
      roles.record(server, username, available);
    }
    if (reason.hint?.startsWith("resolved_origin=")) {
      setOrigin(reason.hint.slice("resolved_origin=".length));
    }
    onError(reason);
  }

  async function submit(form: HTMLFormElement) {
    if (callIdRef.current || kind === "microsoft") return;
    const fields = new FormData(form);
    const passwordInput = form.elements.namedItem("password");
    if (passwordInput instanceof HTMLInputElement) passwordInput.value = "";
    const username = String(fields.get("username") ?? "").trim();
    if (!username) {
      onError({ code: "INVALID_PARAMS", message: "请输入角色名或账号。", retryable: false });
      return;
    }

    const target = captureTarget();
    const callId = `auth_${crypto.randomUUID()}`;
    callIdRef.current = callId;
    setBusyLabel(kind === "offline" ? "正在创建离线账号…" : "正在登录皮肤站…");
    onError(undefined);
    let added: AccountRecord;
    try {
      if (kind === "offline") {
        added = await dmcCall("auth.create_offline", { username, set_as_default: true }, undefined, callId);
      } else {
        added = await dmcCall("auth.login_yggdrasil", {
          server_url: server.trim(),
          username,
          password: String(fields.get("password") ?? ""),
          set_as_default: true,
          profile_id: roles.selectFor(server, username),
          confirmed_api_origin: origin && fields.has("confirmedOrigin") ? origin : null,
        }, undefined, callId);
      }
      if (!added || callIdRef.current !== callId) return;
    } catch (failure) {
      if (callIdRef.current === callId) handleFailure(failure, username);
      return;
    } finally {
      if (callIdRef.current === callId) {
        callIdRef.current = null;
        setBusyLabel("");
      }
    }
    form.reset();
    if (kind === "yggdrasil") clearDiscovery();
    await onSuccess(added, target);
  }

  return {
    presets, server, changeServer, origin, profiles: roles.profiles, profileId: roles.selected, setProfileId: roles.select,
    busyLabel, clearDiscovery, clearRoles: roles.clear, submit,
  };
}
