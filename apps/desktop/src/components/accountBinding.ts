/** 在账号操作开始时记录目标版本，以修订号保护稍后完成的解绑写入。 */
import { dmcCall } from "@/api/dmc";
import type { InstanceRecord } from "@/api/types";

export interface AuthTargetSnapshot {
  instanceId: string;
  instanceName: string;
  overrideAccountId: string;
  mutationRev: number;
}

export function snapshotBinding(instance?: InstanceRecord): AuthTargetSnapshot | null {
  // 从版本配置取原始 ID：已从名册删除的账号同样需要解绑。
  if (!instance?.account.override_account_id?.trim()) return null;
  return {
    instanceId: instance.id,
    instanceName: instance.name,
    overrideAccountId: instance.account.override_account_id,
    mutationRev: instance.mutation_rev,
  };
}

export async function clearCapturedBinding(target: AuthTargetSnapshot, instances: readonly InstanceRecord[]) {
  // 登录期间玩家可能切走或改过设置；本地复核后仍携带修订号，让后端在锁内作最终校验。
  const latest = instances.find(({ id }) => id === target.instanceId);
  if (latest?.account.override_account_id !== target.overrideAccountId || latest.mutation_rev !== target.mutationRev) {
    throw new Error(`版本「${target.instanceName}」的设置已变更，请重新选择账号。`);
  }
  await dmcCall("instance.update", {
    instance_id: target.instanceId,
    mutation_rev: target.mutationRev,
    account: { override_account_id: "" },
  });
}
