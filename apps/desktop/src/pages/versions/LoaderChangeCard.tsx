/** 已装版本原地更改/补装加载器面板（支持原版补装、加载器升级、切换加载器与自动快照回滚）。 */
import { useEffect, useRef, useState } from "react";
import { cancelDmcCall, dmcCall, toDmcError } from "@/api/dmc";
import type { InstanceRecord, LoaderKind } from "@/api/types";
import { SwSelect } from "@/components/SwSelect";
import { LOADER_LIST } from "@/pages/downloads/dlMeta";
import { useDownloadQuery } from "@/pages/downloads/query";
import { LoaderTile } from "@/pages/downloads/Tiles";
import { syncAfterInstanceMutation } from "@/state/dataCache";
import { useAppActions } from "@/state/store";

interface LoaderVersionEntry {
  version: string;
  mc_version: string;
  stable: boolean;
}

interface ChangeLoaderResult {
  instance: InstanceRecord;
  downloaded_files: number;
  downloaded_bytes: number;
  required_java_major?: number | null;
}

interface Props {
  instance: InstanceRecord;
  disabled?: boolean;
  onClose: () => void;
  onChanged: (updated: InstanceRecord) => void;
}

const LOADER_LABEL: Record<LoaderKind, string> = {
  vanilla: "原版 Vanilla",
  fabric: "Fabric",
  neoforge: "NeoForge",
  forge: "Forge",
  quilt: "Quilt",
};

export default function LoaderChangeCard({ instance, disabled, onClose, onChanged }: Props) {
  const { refreshAll, pushToast } = useAppActions();
  const [loader, setLoader] = useState<LoaderKind>(instance.game.loader);
  const [chosenVersion, setChosenVersion] = useState<string>(instance.game.loader_version);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [error, setError] = useState("");
  const callIdRef = useRef<string | null>(null);
  const aliveRef = useRef(true);

  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  const mcVersion = instance.game.mc_version;
  const loaderQuery = useDownloadQuery<LoaderVersionEntry[]>(
    "mc.list_loader_versions",
    loader !== "vanilla" ? { mc_version: mcVersion, loader } : null,
    0,
    false,
    true,
  );
  const versions = loaderQuery.data ?? [];
  const effectiveVersion = loader === "vanilla"
    ? ""
    : (versions.find((v) => v.version === chosenVersion)
      ?? versions.find((v) => v.stable)
      ?? versions[0])?.version ?? "";

  const isSame = loader === instance.game.loader && effectiveVersion === instance.game.loader_version;
  const switchingType = instance.game.loader !== "vanilla" && loader !== instance.game.loader;
  const addingToVanilla = instance.game.loader === "vanilla" && loader !== "vanilla";
  const canApply = !disabled && !busy && !isSame && (loader === "vanilla" || Boolean(effectiveVersion));

  async function handleApply() {
    if (!canApply || callIdRef.current) return;
    const callId = `change_loader_${crypto.randomUUID()}`;
    callIdRef.current = callId;
    setBusy(true);
    setCancelling(false);
    setError("");
    try {
      const res = await dmcCall<ChangeLoaderResult>(
        "mc.change_loader",
        {
          instance_id: instance.id,
          loader,
          loader_version: effectiveVersion,
          install_core: true,
        },
        undefined,
        callId,
      );
      if (aliveRef.current) onChanged(res.instance);
      const targetText = loader === "vanilla" ? "原版 Vanilla" : `${LOADER_LABEL[loader]} ${effectiveVersion}`;
      pushToast({
        tone: "success",
        message: `已将「${instance.name}」切换为 ${targetText}（补齐 ${res.downloaded_files} 个文件）`,
      });
      if (aliveRef.current) onClose();
    } catch (failure) {
      const err = toDmcError(failure);
      const cancelled = err.code === "CANCELLED";
      const rollback = err.rolled_back === true ? "已保留原配置。"
        : err.rolled_back === false ? "回滚未完成，请在「配置快照」中检查并恢复。" : "";
      const message = [cancelled ? "已取消加载器变更。" : (err.message.replaceAll("实例", "版本") || "变更加载器失败。"), rollback]
        .filter(Boolean).join(" ");
      if (aliveRef.current && (!cancelled || err.rolled_back === false)) setError(message);
      pushToast({ tone: cancelled && err.rolled_back !== false ? "info" : "error", message });
    } finally {
      syncAfterInstanceMutation(instance.id, { snapshots: true });
      await refreshAll().catch(() => {
        pushToast({ tone: "error", message: "无法刷新版本信息，请重新读取版本与配置快照。" });
      });
      callIdRef.current = null;
      if (aliveRef.current) {
        setBusy(false);
        setCancelling(false);
      }
    }
  }

  function handleCancel() {
    const id = callIdRef.current;
    if (!id || cancelling) return;
    setCancelling(true);
    void cancelDmcCall(id).catch(() => false);
  }

  return (
    <section className="v-action-panel" aria-label="更改或补装加载器">
      <div className="v-action-head">
        <div>
          <h4>更改 / 补装模组加载器</h4>
          <span className="micro mono">
            当前核心：{mcVersion} · {LOADER_LABEL[instance.game.loader]}
            {instance.game.loader_version ? ` ${instance.game.loader_version}` : ""}
          </span>
        </div>
        <button type="button" className="btn" disabled={busy} onClick={onClose}>收起</button>
      </div>

      <div className="v-loader-grid" role="radiogroup" aria-label="目标模组加载器">
        {LOADER_LIST.map((item) => {
          const active = loader === item.id;
          return (
            <button
              type="button"
              key={item.id}
              role="radio"
              aria-checked={active}
              disabled={busy || disabled}
              className={`v-loader-pill${active ? " sel" : ""}`}
              onClick={() => {
                setLoader(item.id);
                setError("");
                if (item.id === instance.game.loader) setChosenVersion(instance.game.loader_version);
                else setChosenVersion("");
              }}
            >
              <LoaderTile loader={item.id} size={20} />
              <span>{item.label}</span>
            </button>
          );
        })}
      </div>

      {loader !== "vanilla" && (
        <div className="v-action-row">
          <div className="v-action-label">
            <span>{LOADER_LABEL[loader]} 版本</span>
            <small>
              {loaderQuery.loading
                ? `正在获取适用于 ${mcVersion} 的 ${LOADER_LABEL[loader]} 版本列表…`
                : loaderQuery.error
                  ? `拉取版本列表失败：${loaderQuery.error}`
                  : versions.length === 0
                    ? `${LOADER_LABEL[loader]} 暂不支持 Minecraft ${mcVersion}`
                    : `共 ${versions.length} 个兼容版本，变更前将自动拍摄配置快照`}
            </small>
          </div>
          <SwSelect
            label={`${LOADER_LABEL[loader]} 版本`}
            disabled={busy || disabled || loaderQuery.loading || versions.length === 0}
            value={effectiveVersion}
            alignRight
            options={versions.slice(0, 60).map((entry, idx) => ({
              value: entry.version,
              label: `${entry.version}${idx === 0 || entry.stable ? " · 推荐" : ""}`,
            }))}
            onChange={setChosenVersion}
          />
        </div>
      )}

      {addingToVanilla && (
        <p className="v-action-hint">
          将为原版 {mcVersion} 补装 {LOADER_LABEL[loader]} 并自动下载所需加载器依赖，现有世界存档与配置保持不变。
        </p>
      )}
      {switchingType && (
        <p className="v-action-hint warn">
          跨加载器切换不会自动清空现有 mods 目录，请留意模组兼容性；如需恢复，请使用「配置快照」。
        </p>
      )}
      {error && <div className="notice bad" role="alert">{error}</div>}

      <div className="v-action-foot">
        <span className="micro">安装进度会实时同步至右上角全局任务中心</span>
        <div className="tools">
          {busy && (
            <button type="button" className="btn danger" disabled={cancelling} onClick={handleCancel}>
              {cancelling ? "正在取消…" : "取消变更"}
            </button>
          )}
          <button
            type="button"
            className={`btn${canApply ? " pri" : ""}`}
            disabled={!canApply}
            onClick={() => void handleApply()}
          >
            {busy ? "正在应用加载器…" : isSame ? "与当前版本一致" : "应用并补齐依赖"}
          </button>
        </div>
      </div>
    </section>
  );
}
