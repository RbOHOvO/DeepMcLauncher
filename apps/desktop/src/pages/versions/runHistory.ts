/** 记录从桌面启动的运行编号，供退出后重新读取历史日志。 */
import { dmcCall } from "@/api/dmc";
import type { LaunchHandle } from "@/api/types";

const key = (id: string) => `deepminecraft.runs.v1.${id}`;

export function recentRunIds(instanceId: string): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(key(instanceId)) ?? "[]");
    return Array.isArray(value) ? value.filter((id): id is string => typeof id === "string").slice(0, 32) : [];
  } catch {
    return [];
  }
}

export async function launchGame(instanceId: string): Promise<void> {
  const { run_id } = await dmcCall<LaunchHandle>("mc.launch", { instance_id: instanceId });
  try {
    const ids = [run_id, ...recentRunIds(instanceId).filter((id) => id !== run_id)];
    localStorage.setItem(key(instanceId), JSON.stringify(ids.slice(0, 32)));
  } catch { /* 本地历史索引写入失败时游戏仍已启动。 */ }
}
