/** 按版本合并后台图标请求，将结果补入最新的模组列表。 */
import { dmcCall } from "@/api/dmc";
import { cacheGeneration, modListKey, patchCached, peekCached } from "@/state/dataCache";
import type { InstalledMod } from "./modFiles";

interface ResolvedModIcon {
  icon_url?: string;
  modrinth_url?: string;
}

interface ResolveModIconsResponse {
  resolved: Record<string, ResolvedModIcon>;
  resolved_count: number;
}

const iconResolves = new WeakMap<InstalledMod[], Promise<void>>();
const resolvedLists = new WeakSet<InstalledMod[]>();

function mergeResolvedIcons(current: InstalledMod[], resolved: Record<string, ResolvedModIcon>) {
  let changed = false;
  const next = current.map((mod) => {
    const match = resolved[mod.file_name];
    if (!match) return mod;
    const iconUrl = mod.icon_url ?? match.icon_url;
    const modrinthUrl = mod.modrinth_url ?? match.modrinth_url;
    if (iconUrl === mod.icon_url && modrinthUrl === mod.modrinth_url) return mod;
    changed = true;
    return { ...mod, icon_url: iconUrl, modrinth_url: modrinthUrl };
  });
  return changed ? next : current;
}

export function resolveMissingModIcons(instanceId: string, mods?: InstalledMod[]): Promise<void> {
  const key = modListKey(instanceId);
  const list = mods ?? peekCached<InstalledMod[]>(key);
  if (!list?.some((mod) => !mod.icon_data_url && !mod.icon_url)
    || resolvedLists.has(list) || peekCached(key) !== list) return Promise.resolve();
  const generation = cacheGeneration(key);
  const inflight = iconResolves.get(list);
  if (inflight) return inflight;

  const task = dmcCall<ResolveModIconsResponse>("mod.resolve_icons", { instance_id: instanceId })
    .then((response) => {
      patchCached(key, generation, list, (current) => {
        const next = response?.resolved_count ? mergeResolvedIcons(current, response.resolved) : current;
        resolvedLists.add(next);
        return next;
      });
    })
    .catch(() => undefined)
    .finally(() => {
      iconResolves.delete(list);
    });
  iconResolves.set(list, task);
  return task;
}
