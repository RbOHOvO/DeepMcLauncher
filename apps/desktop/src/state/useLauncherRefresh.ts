/** 并行读取启动快照，协调写后刷新，并使已变更版本的工作区缓存失效。 */
import { useCallback, useRef, type RefObject } from "react";
import { dmcCall } from "@/api/dmc";
import type { AccountList, AppCapabilitiesEvent, AppConfig, InstanceRecord, JavaRuntime } from "@/api/types";
import { aiWorkspaceFilesPrefix, invalidatePrefix, syncAfterInstanceMutation } from "./dataCache";
import type { Action } from "./reducer";

function syncInstanceRevisions(instances: InstanceRecord[], previous: Map<string, number>) {
  const revisions = new Map<string, number>();
  for (const { id, mutation_rev } of instances) {
    revisions.set(id, mutation_rev);
    const oldRevision = previous.get(id);
    if (oldRevision === undefined || oldRevision === mutation_rev) continue;
    syncAfterInstanceMutation(id, { mods: true, packs: true, snapshots: true, saves: true, trash: true });
    invalidatePrefix(aiWorkspaceFilesPrefix());
  }
  return revisions;
}

export function useLauncherRefresh(
  dispatch: (action: Action) => void,
  active: RefObject<boolean>,
  report: (message: string, failure: unknown) => void,
) {
  const configRevision = useRef(0);
  const capabilitiesRevision = useRef(0);
  const inventoryRevision = useRef(0);
  const instanceRevs = useRef(new Map<string, number>());
  const activePass = useRef<Promise<void> | null>(null);
  const queuedPass = useRef<Promise<void> | null>(null);

  const runRefreshPass = useCallback((): Promise<void> => {
    const configVersion = configRevision.current;
    const capabilitiesVersion = capabilitiesRevision.current;
    const inventoryVersion = inventoryRevision.current;
    const load = <T,>(request: Promise<T>, label: string): Promise<T | undefined> =>
      request.catch((failure: unknown) => {
        if (active.current) report(label, failure);
        return undefined;
      });

    // 并行拉取全部启动快照后单次原子提交，消除首页在 00/空目录/版本/Java/账号之间的多帧文字闪烁。
    return Promise.all([
      load(dmcCall<AppCapabilitiesEvent>("app.status"), "读取功能状态失败"),
      load(dmcCall<AppConfig>("config.get"), "读取设置失败"),
      load(dmcCall<AccountList>("auth.list"), "读取账号失败"),
      load(dmcCall<InstanceRecord[]>("instance.list"), "读取版本失败"),
      load(dmcCall<JavaRuntime[]>("java.list"), "读取 Java 失败"),
    ]).then(([capabilities, nextConfig, accounts, instances, java]) => {
      if (!active.current) return;
      const inventory = inventoryRevision.current === inventoryVersion ? instances : undefined;
      if (inventory) instanceRevs.current = syncInstanceRevisions(inventory, instanceRevs.current);
      dispatch({
        type: "hydrate",
        capabilities: capabilities && capabilitiesRevision.current === capabilitiesVersion ? capabilities : undefined,
        config: nextConfig && configRevision.current === configVersion ? nextConfig : undefined,
        accounts,
        instances: inventory,
        java,
      });
    });
  }, [active, dispatch, report]);

  const refreshAll = useCallback((): Promise<void> => {
    const startPass = () => {
      const pass = runRefreshPass().finally(() => { activePass.current = null; });
      activePass.current = pass;
      return pass;
    };
    // 写操作可能在上一轮读取后完成；共享一次后续刷新，确保调用者等到写后的快照。
    if (queuedPass.current) return queuedPass.current;
    if (!activePass.current) return startPass();
    const startQueuedPass = () => {
      queuedPass.current = null;
      if (active.current) return startPass();
    };
    queuedPass.current = activePass.current.then(startQueuedPass, startQueuedPass);
    return queuedPass.current;
  }, [active, runRefreshPass]);

  const refreshInventory = useCallback(async () => {
    const version = ++inventoryRevision.current;
    try {
      const instances = await dmcCall<InstanceRecord[]>("instance.list");
      if (!active.current || version !== inventoryRevision.current) return;
      instanceRevs.current = syncInstanceRevisions(instances, instanceRevs.current);
      dispatch({ type: "instances", instances });
    } catch (failure) {
      if (active.current && version === inventoryRevision.current) report("读取版本失败", failure);
    }
  }, [active, dispatch, report]);

  const refreshConfig = useCallback(async () => {
    const version = ++configRevision.current;
    try {
      const config = await dmcCall<AppConfig>("config.get");
      if (active.current && version === configRevision.current) dispatch({ type: "config", config });
    } catch (failure) {
      if (active.current && version === configRevision.current) report("读取设置失败", failure);
    }
  }, [active, dispatch, report]);

  return { refreshAll, refreshInventory, refreshConfig, configRevision, capabilitiesRevision };
}
