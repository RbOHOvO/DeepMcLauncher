/** 显示全局状态提示及结构化后端错误码和纠偏建议。 */
import { useEffect } from "react";
import { useAppStore } from "@/state/store";

export function ToastBar() {
  const { state: { toasts }, dismissToast } = useAppStore();
  const toast = toasts[0];

  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => dismissToast(toast.id), toast.tone === "error" ? 9_000 : 4_000);
    return () => clearTimeout(timer);
  }, [dismissToast, toast]);

  return (
    <div id="feedback" className={toast?.tone === "error" ? "bad" : toast?.tone === "success" ? "good" : undefined}
      role={toast?.tone === "error" ? "alert" : "status"} hidden={!toast}>
      {toast && (
        <>
          <button className="close" type="button" aria-label="关闭提示" onClick={() => dismissToast(toast.id)}>×</button>
          <b>{toast.message}</b>
          {toast.error && (
            <div className="toast-details">
              <code>{toast.error.code}</code>
              <p>{toast.error.message}</p>
              {toast.error.hint && <p>{toast.error.hint}</p>}
            </div>
          )}
        </>
      )}
    </div>
  );
}
