//! Preserve only the fields edited against the snapshot from which the draft was created.
import type { InstanceRecord } from "@/api/types";

export const sameSetting = (left: unknown, right: unknown) => JSON.stringify(left) === JSON.stringify(right);

const fields = ["name", "icon", "group", "starred", "runtime", "account", "hooks"] as const;
interface Draft {
  base: InstanceRecord;
  edited: InstanceRecord;
}
export const settingsDrafts = new Map<string, Draft>();

function rebaseField<T extends keyof InstanceRecord>(key: T, saved: InstanceRecord, draft: Draft): InstanceRecord[T] {
  const base = draft.base[key];
  const edited = draft.edited[key];
  const latest = saved[key];
  if (sameSetting(edited, base)) return latest;
  if (typeof edited === "object" && edited && typeof base === "object" && base && typeof latest === "object" && latest) {
    const changed = Object.entries(edited).filter(([name, value]) =>
      !sameSetting(value, base[name as keyof typeof base]));
    return { ...latest, ...Object.fromEntries(changed) };
  }
  return edited;
}

export function rebaseSettingsDraft(saved: InstanceRecord, draft?: Draft): InstanceRecord {
  if (!draft) return saved;
  return {
    ...saved,
    ...Object.fromEntries(fields.map((key) => [key, rebaseField(key, saved, draft)])),
  };
}
