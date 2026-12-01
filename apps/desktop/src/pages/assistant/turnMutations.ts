/** 根据本轮增量与已落盘快照刷新被工具改动的版本缓存。 */
import { aiWorkspaceFilesPrefix, invalidatePrefix, syncAfterInstanceMutation } from "@/state/dataCache";
import type { TurnJob } from "./turnStream";

const READ_ONLY_TOOLS = new Set([
  "artifact.read", "artifact_read",
  "log.read", "log_read",
  "crash.analyze", "crash_analyze",
  "mc.preflight", "mc__preflight",
  "jar.inspect", "jar_inspect",
  "workspace.list", "workspace_list",
  "workspace.read", "workspace_read",
  "instance.list", "instance_list",
  "mod.list", "mod_list",
  "mod.plan_updates", "mod_plan_updates",
  "mod.plan_missing_deps", "mod_plan_missing_deps",
  "saves.list", "saves_list",
  "snapshot.list", "snapshot_list",
  "java.list", "java_list",
  "auth.list", "auth_list",
  "content.search", "content_search",
  "clone.diff", "clone_diff",
  "system.disk_space", "system_disk_space",
  "web.search", "web_search",
  "web.fetch", "web_fetch",
]);

export function refreshMutatedVersions(job: TurnJob): boolean {
  const { base } = job;
  const { scope } = base;
  const mutatedIds = new Set<string>();
  for (const ref of job.outcome?.turn_snapshot_refs ?? []) mutatedIds.add(ref.instance_id);
  for (const ev of job.events) {
    if (ev.kind === "turn_snapshot_ref") mutatedIds.add(ev.turn_snapshot_ref.instance_id);
  }
  const newDiaryEvents = job.settled && job.settled.events.length > base.events.length
    ? job.settled.events.slice(base.events.length)
    : [];
  for (const ev of newDiaryEvents) {
    if (ev.type === "turn_snapshot_ref") mutatedIds.add(ev.instance_id);
  }
  const ranMutatingTool = job.events.some(
    (ev) => ev.kind === "tool_result" && ev.status === "OK" && !READ_ONLY_TOOLS.has(ev.tool_name),
  ) || newDiaryEvents.some(
    (ev) => ev.type === "tool_call" && !READ_ONLY_TOOLS.has(ev.tool_name),
  );
  if (ranMutatingTool && scope.kind === "instance") mutatedIds.add(scope.instance_id);
  if (mutatedIds.size === 0 && !ranMutatingTool) return false;

  for (const id of mutatedIds) {
    syncAfterInstanceMutation(id, {
      mods: true, packs: true, snapshots: true, saves: true, shots: true, trash: true,
    });
  }
  invalidatePrefix(aiWorkspaceFilesPrefix());
  return true;
}
