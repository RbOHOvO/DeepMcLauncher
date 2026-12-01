//! 调用桌面原生选择框，只将成功选中的路径交给表单。
import { useState } from "react";
import { isTauriRuntime, pickHostPath, toDmcError } from "@/api/dmc";
import type { PickedPathResult, PickPathKind } from "@/api/types";
import { useAppActions } from "@/state/store";

interface Props {
  kind: PickPathKind;
  defaultName?: string;
  disabled?: boolean;
  children: string;
  onPicked: (picked: PickedPathResult) => void;
}

export function HostPathButton({ kind, defaultName, disabled, children, onPicked }: Props) {
  const { pushToast } = useAppActions();
  const [open, setOpen] = useState(false);
  const native = isTauriRuntime();
  async function browse() {
    setOpen(true);
    try {
      const picked = await pickHostPath(kind, defaultName);
      if (picked) onPicked(picked);
    } catch (failure) {
      pushToast({ tone: "error", message: "选择路径失败", error: toDmcError(failure) });
    } finally {
      setOpen(false);
    }
  }

  return <button type="button" className="btn" disabled={disabled || open || !native}
    title={native ? undefined : "桌面端可浏览本机路径"} onClick={() => void browse()}>{children}</button>;
}
