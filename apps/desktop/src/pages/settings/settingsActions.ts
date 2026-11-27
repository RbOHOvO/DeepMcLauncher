/** 为设置命令提供表单状态、错误提示与参数绑定的 L2 确认。 */
import { useCallback, useEffect, useRef, useState } from "react";
import { dmcCall, toDmcError } from "@/api/dmc";

export function useSettingsAction() {
  const running = useRef(false);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");
  const run = useCallback(async (operation: () => Promise<string | void>) => {
    if (running.current) return;
    running.current = true;
    // 180ms 内完成的本地设置操作不切 disabled 态，彻底避免整页按钮闪烁。
    const timer = window.setTimeout(() => { if (running.current) setBusy(true); }, 180);
    try {
      const next = await operation();
      setStatus(next ?? "");
    } catch (failure) {
      const error = toDmcError(failure);
      setStatus(error.hint ? `${error.message} ${error.hint}` : error.message);
    } finally {
      window.clearTimeout(timer);
      running.current = false;
      setBusy(false);
    }
  }, []);
  return { busy, status, run };
}

export function useSettingsConfirmation() {
  const [summary, setSummary] = useState("");
  const resolve = useRef<(answer: boolean) => void>(undefined);
  useEffect(() => () => resolve.current?.(false), []);
  return {
    summary,
    ask(message: string) {
      return new Promise<boolean>((answer) => { resolve.current = answer; setSummary(message); });
    },
    answer(approved: boolean) {
      resolve.current?.(approved);
      resolve.current = undefined;
      setSummary("");
    },
  };
}

export async function callWithConfirmation<T>(
  command: string, params: Record<string, unknown>, ask: (summary: string) => Promise<boolean>,
): Promise<T> {
  try { return await dmcCall<T>(command, params); }
  catch (failure) {
    const error = toDmcError(failure);
    const token = error.hint?.match(/confirm_token=([a-f0-9]{32})\b/i)?.[1];
    if (error.code !== "CONFIRMATION_REQUIRED" || !token) throw failure;
    if (!await ask(error.message)) {
      throw { code: "APPROVAL_DENIED", message: "已取消修改。", retryable: false };
    }
    return await dmcCall<T>(command, params, token);
  }
}
