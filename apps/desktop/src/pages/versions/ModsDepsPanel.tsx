//! 按需加载前置核验详情与玩家选择后的安装操作。
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { dmcCall } from "@/api/dmc";
import type {
  AmbiguousMissingDep, InspectionReport, InstanceRecord, MissingDepCandidate, MissingDepResolutionPlan, ResolvedMissingDep,
} from "@/api/types";
import { openContentMarket } from "@/pages/downloads/navigation";
import {
  diskSpaceKey, fetchCached, invalidatePrefix, jarInspectKey, modMissingDepsKey,
  snapshotListKey, syncAfterInstanceMutation, trashListKey, useCachedQuery,
} from "@/state/dataCache";
import { ignoreDep, normalizeDepId } from "@/state/ignoredDeps";
import { useAppActions } from "@/state/store";
import { formatModError, reloadModsFromDisk } from "./modActions";
import type { InstanceDepsState } from "./ModsDepsInline";

function findCandidateForChoice(
  ambiguous: AmbiguousMissingDep | undefined,
  choiceId: string,
): MissingDepCandidate | undefined {
  if (!ambiguous?.candidates?.length) return undefined;
  const target = normalizeDepId(choiceId);
  return ambiguous.candidates.find((c) =>
    normalizeDepId(c.slug) === target
    || c.mod_ids.some((id) => normalizeDepId(id) === target),
  );
}

/** 按需展开的内联前置核验抽屉：支持单前置 0-AI 安装、多选其一前置点选安装/市场直达以及单条忽略。 */
export default function ModsDepsPanel({
  instance,
  installingCore,
  deps,
  onClose,
}: {
  instance: InstanceRecord;
  installingCore: boolean;
  deps: InstanceDepsState;
  onClose: () => void;
}) {
  const { navigate, pushToast, refreshAll } = useAppActions();
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [applyError, setApplyError] = useState("");
  const aliveRef = useRef(true);
  const instanceIdRef = useRef(instance.id);
  instanceIdRef.current = instance.id;

  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  useEffect(() => {
    setApplyError("");
  }, [instance.id]);

  const planKey = deps.activeDeps.length > 0 ? modMissingDepsKey(instance.id, deps.signature) : null;
  const loadPlan = useCallback(
    () => dmcCall<MissingDepResolutionPlan>("mod.plan_missing_deps", { instance_id: instance.id }),
    [instance.id],
  );
  const planQuery = useCachedQuery<MissingDepResolutionPlan>(planKey, loadPlan);

  const activeReady = useMemo(() => {
    const activeIds = new Set(deps.activeDeps.map((d) => normalizeDepId(d.target_mod_id)));
    return (planQuery.data?.ready_to_install ?? []).filter((item) => activeIds.has(normalizeDepId(item.mod_id)));
  }, [deps.activeDeps, planQuery.data]);

  const readyById = useMemo(() => {
    const map = new Map<string, ResolvedMissingDep>();
    for (const item of activeReady) map.set(normalizeDepId(item.mod_id), item);
    return map;
  }, [activeReady]);

  const ambiguousById = useMemo(() => {
    const map = new Map<string, AmbiguousMissingDep>();
    for (const item of planQuery.data?.ambiguous_or_unverified ?? []) {
      map.set(normalizeDepId(item.mod_id), item);
    }
    return map;
  }, [planQuery.data]);

  async function syncAfterInstall(targetId: string) {
    syncAfterInstanceMutation(targetId, { mods: true, snapshots: true });
    invalidatePrefix(snapshotListKey(targetId));
    invalidatePrefix(trashListKey());
    invalidatePrefix(diskSpaceKey());
    await Promise.all([
      refreshAll(),
      reloadModsFromDisk(targetId).catch(() => undefined),
      fetchCached(
        jarInspectKey(targetId),
        () => dmcCall<InspectionReport>("jar.inspect", { instance_id: targetId }),
        { force: true },
      ).catch(() => undefined),
    ]);
  }

  async function installResolved(items: ResolvedMissingDep[], key: string) {
    if (!items.length || busyKey || installingCore) return;
    const targetId = instance.id;
    const callId = `missing_deps_${crypto.randomUUID()}`;
    setBusyKey(key);
    setApplyError("");
    try {
      await dmcCall(
        "mod.install_missing_deps",
        {
          instance_id: targetId,
          plan: {
            ready_to_install: items,
            ambiguous_or_unverified: [],
            skipped_virtual: [],
          },
        },
        undefined,
        callId,
      );
      await syncAfterInstall(targetId);
      const names = items.map((item) => item.mod_id).join("、");
      pushToast({ tone: "success", message: `已安装前置（${names}）` });
    } catch (failure) {
      if (aliveRef.current && instanceIdRef.current === targetId) {
        setApplyError(formatModError(failure));
      }
    } finally {
      if (aliveRef.current && instanceIdRef.current === targetId) setBusyKey(null);
    }
  }

  async function installAlternative(choiceId: string, candidate: MissingDepCandidate) {
    if (busyKey || installingCore) return;
    const targetId = instance.id;
    const callId = `content_install_${crypto.randomUUID()}`;
    setBusyKey(`alt:${choiceId}`);
    setApplyError("");
    try {
      await dmcCall(
        "mod.install",
        {
          instance_id: targetId,
          source: "modrinth",
          project_id_or_slug: candidate.slug || candidate.version.project_id,
          version_id: candidate.version.id,
        },
        undefined,
        callId,
      );
      await syncAfterInstall(targetId);
      pushToast({ tone: "success", message: `已安装可选前置「${candidate.slug}」` });
    } catch (failure) {
      if (aliveRef.current && instanceIdRef.current === targetId) {
        setApplyError(formatModError(failure));
      }
    } finally {
      if (aliveRef.current && instanceIdRef.current === targetId) setBusyKey(null);
    }
  }

  function jumpToMarket(query: string) {
    openContentMarket("mod", true, query);
    navigate("downloads");
  }

  if (deps.activeDeps.length === 0) return null;

  return (
    <section id="v-deps-panel" className="v-deps-panel" aria-label="模组前置核验">
      <header className="v-deps-head">
        <div className="v-deps-head-copy">
          <b>前置核验 · {deps.activeDeps.length} 项待确认</b>
          <span className="micro muted">
            部分前置可多选其一或在特定玩法下无需安装；不需要的项目可直接忽略
          </span>
        </div>
        <div className="tools">
          {activeReady.length > 1 && (
            <button
              type="button"
              className="btn pri sm"
              disabled={Boolean(busyKey) || installingCore || planQuery.fetching}
              onClick={() => void installResolved(activeReady, "all")}
            >
              {busyKey === "all" ? "正在安装…" : `一键补齐 (${activeReady.length})`}
            </button>
          )}
          <button
            type="button"
            className="btn sm"
            disabled={Boolean(busyKey) || planQuery.fetching}
            onClick={() => {
              setApplyError("");
              deps.retryInspect();
              planQuery.retry();
            }}
          >
            {planQuery.fetching ? "核验中…" : "重新核验"}
          </button>
          <button type="button" className="btn sm" onClick={onClose}>收起</button>
        </div>
      </header>

      {planQuery.error && (
        <p className="micro v-deps-err" role="alert">远端核验失败：{planQuery.error}（仍可手动前往市场检索或忽略）</p>
      )}
      {applyError && <p className="micro v-deps-err" role="alert">{applyError}</p>}

      <div className="v-deps-list">
        {deps.activeDeps.map((dep) => {
          const normKey = normalizeDepId(dep.target_mod_id);
          const ready = readyById.get(normKey);
          const ambiguous = ambiguousById.get(normKey);
          const rawAlts = [...(dep.alternatives ?? []), ...(ambiguous?.alternatives ?? [])];
          const choices: string[] = [dep.target_mod_id];
          for (const alt of rawAlts) {
            if (!choices.some((existing) => normalizeDepId(existing) === normalizeDepId(alt))) {
              choices.push(alt);
            }
          }
          const isMultiChoice = choices.length > 1;
          const requesters = dep.required_by.map((r) => r.mod_id).join("、");
          const ranges = dep.required_ranges.filter((r) => r && r !== "*").join(", ");

          return (
            <div key={dep.target_mod_id} className="v-dep-row">
              <div className="v-dep-info">
                <div className="v-dep-title">
                  <code className="mono v-dep-id">{dep.target_mod_id}</code>
                  {isMultiChoice ? (
                    <span className="v-dep-tag choice">多选其一</span>
                  ) : ready ? (
                    <span className="v-dep-tag ready mono">
                      已核实 · {ready.candidate.version.version_number}
                    </span>
                  ) : planQuery.loading ? (
                    <span className="v-dep-tag">核验中…</span>
                  ) : (
                    <span className="v-dep-tag">待手动确认</span>
                  )}
                </div>
                <span className="micro muted">
                  声明方：{requesters || "已安装模组"}{ranges ? ` (${ranges})` : ""}
                  {isMultiChoice
                    ? ` · 任装其一即可：${choices.join(" / ")}`
                    : ambiguous?.reason
                      ? ` · ${ambiguous.reason}`
                      : ""}
                </span>
              </div>

              <div className="v-dep-actions">
                {ready && !isMultiChoice && (
                  <button
                    type="button"
                    className="btn pri sm"
                    disabled={Boolean(busyKey) || installingCore}
                    onClick={() => void installResolved([ready], `one:${dep.target_mod_id}`)}
                  >
                    {busyKey === `one:${dep.target_mod_id}` ? "安装中…" : "安装前置"}
                  </button>
                )}
                {isMultiChoice && choices.slice(0, 3).map((choice) => {
                  const candidate = findCandidateForChoice(ambiguous, choice);
                  if (candidate) {
                    const busy = busyKey === `alt:${choice}`;
                    return (
                      <button
                        key={choice}
                        type="button"
                        className="btn sm"
                        disabled={Boolean(busyKey) || installingCore}
                        title={`直接安装 ${candidate.slug} (${candidate.version.version_number})`}
                        onClick={() => void installAlternative(choice, candidate)}
                      >
                        {busy ? "安装中…" : `装 ${choice}`}
                      </button>
                    );
                  }
                  return (
                    <button
                      key={choice}
                      type="button"
                      className="btn sm"
                      disabled={Boolean(busyKey)}
                      onClick={() => jumpToMarket(choice)}
                    >
                      搜 {choice}
                    </button>
                  );
                })}
                {!ready && !isMultiChoice && (
                  <button
                    type="button"
                    className="btn sm"
                    disabled={Boolean(busyKey)}
                    onClick={() => jumpToMarket(dep.target_mod_id)}
                  >
                    市场检索
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={Boolean(busyKey)}
                  title="忽略此前置提示（可随时在底部状态栏恢复）"
                  onClick={() => {
                    ignoreDep(instance.id, dep.target_mod_id);
                    pushToast({ tone: "info", message: `已忽略「${dep.target_mod_id}」的前置提示，可在列表底栏恢复` });
                  }}
                >
                  忽略
                </button>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
