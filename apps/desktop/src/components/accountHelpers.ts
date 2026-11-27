/** 账号显示标签、皮肤站来源格式化、当前生效账号解析与 Yggdrasil 角色提示解析。 */
import type { AccountKind, AccountRecord, InstanceRecord } from "@/api/types";

export const ACCOUNT_KIND_ZH: Record<AccountKind, string> = {
  microsoft: "微软正版",
  yggdrasil: "外置皮肤站",
  offline: "离线",
};

export interface SkinProfileOption {
  id: string;
  name: string;
}

export interface DeviceCodeState {
  device_handle_id: string;
  user_code: string;
  verification_uri: string;
  expires_in_secs: number;
  interval_secs: number;
  message: string;
}

export function accountKindZh(kind: AccountKind): string {
  return ACCOUNT_KIND_ZH[kind];
}

export function accountChannelSub(account?: AccountRecord): string {
  if (!account) return "ACCOUNT";
  if (account.kind === "microsoft") return "MICROSOFT";
  if (account.kind === "offline") return "OFFLINE";
  const raw = account.yggdrasil_api_url?.trim();
  if (raw) {
    try {
      const host = new URL(raw).hostname.replace(/^www\./i, "");
      if (host) return host.toUpperCase();
    } catch { /* 回退通用外置标签。 */ }
  }
  return "AUTHLIB";
}

export interface ResolvedAccounts {
  active?: AccountRecord;
  defaultAccount?: AccountRecord;
  overrideAccount?: AccountRecord;
}

export function resolveActiveAccount(
  accounts: readonly AccountRecord[],
  defaultAccountId: string | null,
  instance?: InstanceRecord,
): ResolvedAccounts {
  const defaultAccount = accounts.find(({ id }) => id === defaultAccountId) ?? accounts[0];
  const overrideId = instance?.account.override_account_id?.trim();
  const overrideAccount = overrideId ? accounts.find(({ id }) => id === overrideId) : undefined;
  return {
    active: overrideAccount ?? defaultAccount,
    defaultAccount,
    overrideAccount,
  };
}

export function parseAvailableProfiles(hint?: string): SkinProfileOption[] {
  const prefix = "available_profiles=";
  if (!hint?.startsWith(prefix)) return [];
  try {
    const parsed: unknown = JSON.parse(hint.slice(prefix.length));
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((entry: unknown): entry is SkinProfileOption =>
      typeof entry === "object" && entry !== null
      && "id" in entry && typeof entry.id === "string"
      && "name" in entry && typeof entry.name === "string");
  } catch { return []; }
}

export function openSettingsSection(section: "account" | "ai" | "network") {
  try { sessionStorage.setItem("dmc.settings.section", section); } catch { /* 仍可切入设置页。 */ }
}
