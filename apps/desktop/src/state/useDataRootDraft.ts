//! 绑定目录草稿与一次性原生票据，手工编辑后恢复常规审批。
import { useState } from "react";
import { applyPickedDataRoot, dmcCall, toDmcError } from "@/api/dmc";
import type { PickedPathResult } from "@/api/types";

export function useDataRootDraft(initialPath = "") {
  const [draft, setDraft] = useState<PickedPathResult>();
  const path = draft?.path ?? initialPath;
  const nextPath = path.trim();
  const ticket = draft?.ticket_id;

  function edit(value: string) {
    setDraft({ path: value });
  }

  async function save() {
    if (ticket) {
      try {
        await applyPickedDataRoot(ticket);
      } catch (failure) {
        // The native picker consumes the ticket before starting L3 approval.
        setDraft((current) => current?.ticket_id === ticket ? undefined : current);
        const error = toDmcError(failure);
        throw { ...error, hint: [error.hint, "如需重试，请重新选择目录。"].filter(Boolean).join(" ") };
      }
      setDraft((current) => current?.ticket_id === ticket ? { path } : current);
    } else {
      await dmcCall("config.update", { data_root: nextPath || null });
    }
  }

  return { path, hasTicket: Boolean(ticket), edit, select: setDraft, save, reset: () => setDraft(undefined) };
}
