/** 统一微软浏览器 PKCE 登录与 8 位设备码自动轮询状态机，内置发起快照捕获、剪贴板真实核验与卸载自动取消。 */
import { useCallback, useEffect, useRef, useState } from "react";
import { cancelDmcCall, dmcCall, openExternalUrl, toDmcError } from "@/api/dmc";
import type { AccountRecord, DmcError } from "@/api/types";
import type { ToastItem } from "@/state/types";
import type { DeviceCodeState } from "./accountHelpers";

export type MicrosoftAuthPhase = "browser" | "device-start" | "device-poll" | null;

export interface UseMicrosoftAuthFlowOptions<TContext = undefined> {
  /** 可选自定义微软 Client ID（调用前自动 trim，空串忽略）。 */
  clientId?: string;
  /** 外部操作进行中时阻止启动新微软登录流程。 */
  disabled?: boolean;
  /** 启动登录瞬间捕获的目标快照（防止等待期间界面切换目标导致误修改其他版本）。 */
  captureContext?: () => TContext;
  /** 微软授权并入库成功后的回调，携带启动时捕获的目标快照。 */
  onSuccess: (account: AccountRecord, context: TContext) => Promise<void> | void;
  /** 用户取消或后端返回 CANCELLED 时的回调。 */
  onCancel?: () => void;
  /** 发生非取消错误时的回调。 */
  onError?: (error: DmcError) => void;
  /** 全局提示推送函数。 */
  pushToast: (toast: Omit<ToastItem, "id">) => void;
}

export interface MicrosoftAuthFlow {
  phase: MicrosoftAuthPhase;
  busy: boolean;
  busyLabel: string;
  device: DeviceCodeState | undefined;
  deviceCopied: boolean;
  startBrowser: () => Promise<void>;
  startDevice: () => Promise<void>;
  copyAndOpenDeviceLink: () => Promise<void>;
  cancel: () => void;
}

function labelForPhase(phase: MicrosoftAuthPhase): string {
  switch (phase) {
    case "browser": return "等待浏览器授权…";
    case "device-start": return "正在申请设备码…";
    case "device-poll": return "正在后台等待微软授权完成…";
    default: return "";
  }
}

export function useMicrosoftAuthFlow<TContext = undefined>(
  options: UseMicrosoftAuthFlowOptions<TContext>,
): MicrosoftAuthFlow {
  const [phase, setPhase] = useState<MicrosoftAuthPhase>(null);
  const [device, setDevice] = useState<DeviceCodeState>();
  const [deviceCopied, setDeviceCopied] = useState(false);

  const aliveRef = useRef(true);
  const seqRef = useRef(0);
  const callIdRef = useRef<string | null>(null);
  const busyRef = useRef(false);
  const deviceRef = useRef<DeviceCodeState | undefined>(undefined);
  const optionsRef = useRef(options);
  optionsRef.current = options;

  const setDeviceSynced = useCallback((next: DeviceCodeState | undefined) => {
    deviceRef.current = next;
    setDevice(next);
    if (!next) setDeviceCopied(false);
  }, []);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      seqRef.current += 1;
      busyRef.current = false;
      const id = callIdRef.current;
      callIdRef.current = null;
      if (id) void cancelDmcCall(id).catch(() => false);
    };
  }, []);

  const cancel = useCallback(() => {
    const wasActive = busyRef.current || Boolean(callIdRef.current) || Boolean(deviceRef.current);
    seqRef.current += 1;
    busyRef.current = false;
    const id = callIdRef.current;
    callIdRef.current = null;
    if (id) void cancelDmcCall(id).catch(() => false);
    if (aliveRef.current) {
      setPhase(null);
      setDeviceSynced(undefined);
      if (wasActive) optionsRef.current.onCancel?.();
    }
  }, [setDeviceSynced]);

  const finishIfCurrent = useCallback((seq: number) => {
    if (seq !== seqRef.current) return;
    busyRef.current = false;
    callIdRef.current = null;
    if (aliveRef.current) {
      setPhase(null);
      setDeviceSynced(undefined);
    }
  }, [setDeviceSynced]);

  const handleFailure = useCallback((seq: number, failure: unknown) => {
    if (!aliveRef.current || seq !== seqRef.current) return;
    const reason = toDmcError(failure);
    if (reason.code === "CANCELLED") optionsRef.current.onCancel?.();
    else optionsRef.current.onError?.(reason);
  }, []);

  const startBrowser = useCallback(async () => {
    if (busyRef.current || optionsRef.current.disabled) return;
    const captured = optionsRef.current.captureContext?.() as TContext;
    const seq = ++seqRef.current;
    const callId = `auth_${crypto.randomUUID()}`;
    busyRef.current = true;
    callIdRef.current = callId;
    setDeviceSynced(undefined);
    setPhase("browser");
    const trimmedClientId = optionsRef.current.clientId?.trim() || undefined;
    try {
      const added = await dmcCall<AccountRecord>("auth.login_microsoft_browser", {
        ...(trimmedClientId ? { client_id: trimmedClientId } : {}),
        set_as_default: true,
      }, undefined, callId);
      if (!aliveRef.current || seq !== seqRef.current) return;
      await optionsRef.current.onSuccess(added, captured);
    } catch (failure) {
      handleFailure(seq, failure);
    } finally {
      finishIfCurrent(seq);
    }
  }, [finishIfCurrent, handleFailure, setDeviceSynced]);

  const startDevice = useCallback(async () => {
    if (busyRef.current || optionsRef.current.disabled) return;
    const captured = optionsRef.current.captureContext?.() as TContext;
    const seq = ++seqRef.current;
    const startCallId = `auth_${crypto.randomUUID()}`;
    busyRef.current = true;
    callIdRef.current = startCallId;
    setDeviceSynced(undefined);
    setPhase("device-start");
    const trimmedClientId = optionsRef.current.clientId?.trim() || undefined;
    try {
      const result = await dmcCall<DeviceCodeState>("auth.start_microsoft_device", {
        ...(trimmedClientId ? { client_id: trimmedClientId } : {}),
      }, undefined, startCallId);
      if (!aliveRef.current || seq !== seqRef.current) return;
      setDeviceSynced(result);
      setPhase("device-poll");

      let copied = false;
      try {
        await navigator.clipboard.writeText(result.user_code);
        copied = true;
      } catch {
        copied = false;
      }
      if (!aliveRef.current || seq !== seqRef.current) return;
      setDeviceCopied(copied);

      optionsRef.current.pushToast({
        tone: "info",
        message: copied
          ? `设备码 ${result.user_code} 已自动复制，正在后台等待微软授权…`
          : `已获取设备码 ${result.user_code}（请手动复制），正在后台等待微软授权…`,
      });

      const pollCallId = `auth_${crypto.randomUUID()}`;
      callIdRef.current = pollCallId;
      const added = await dmcCall<AccountRecord>("auth.poll_microsoft_device", {
        device_handle_id: result.device_handle_id,
        set_as_default: true,
      }, undefined, pollCallId);
      if (!aliveRef.current || seq !== seqRef.current) return;
      setDeviceSynced(undefined);
      await optionsRef.current.onSuccess(added, captured);
    } catch (failure) {
      handleFailure(seq, failure);
    } finally {
      finishIfCurrent(seq);
    }
  }, [finishIfCurrent, handleFailure, setDeviceSynced]);

  const copyAndOpenDeviceLink = useCallback(async () => {
    const current = deviceRef.current;
    const seq = seqRef.current;
    if (!current || !aliveRef.current) return;
    let copied = false;
    try {
      await navigator.clipboard.writeText(current.user_code);
      copied = true;
    } catch {
      copied = false;
    }
    if (!aliveRef.current || seq !== seqRef.current || deviceRef.current?.device_handle_id !== current.device_handle_id) {
      return;
    }
    if (copied) setDeviceCopied(true);
    optionsRef.current.pushToast({
      tone: "info",
      message: copied
        ? `已复制设备码 ${current.user_code}，正在打开微软授权页`
        : `未能写入剪贴板，请手动输入设备码 ${current.user_code}，正在打开微软授权页`,
    });
    void openExternalUrl(current.verification_uri).catch((failure) => {
      if (!aliveRef.current || seq !== seqRef.current) return;
      optionsRef.current.pushToast({
        tone: "error",
        message: "打开微软授权页面失败",
        error: toDmcError(failure),
      });
    });
  }, []);

  return {
    phase,
    busy: phase !== null,
    busyLabel: labelForPhase(phase),
    device,
    deviceCopied,
    startBrowser,
    startDevice,
    copyAndOpenDeviceLink,
    cancel,
  };
}
