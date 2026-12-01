/** 编辑版本名称、图标、内存及登录账号；更改汇入同一份草稿，统一由保存按钮提交。 */
import { useEffect, useRef, type ChangeEvent } from "react";
import type { InstanceRecord } from "@/api/types";
import { accountKindZh, resolveActiveAccount } from "@/components/accountHelpers";
import { SwSelect } from "@/components/SwSelect";
import { useLauncherPrefs } from "@/state/launcherPrefs";
import { useAppActions, useAppSelector } from "@/state/store";
import { formatMemory } from "@/utils/format";
import { VersionIcon } from "./VersionIcon";

const G1GC_FLAGS = ["-XX:+UseG1GC", "-XX:+UnlockExperimentalVMOptions"] as const;
const MAX_ICON_BYTES = 128 * 1024;

interface DraftFields {
  draft: InstanceRecord;
  locked: boolean;
  patch: (change: Partial<InstanceRecord>) => void;
}

export function BasicVersionSettings({ draft, locked, patch }: DraftFields) {
  const config = useAppSelector((s) => s.config);
  const accountList = useAppSelector((s) => s.accounts);
  const { pushToast } = useAppActions();
  const prefs = useLauncherPrefs();
  const { runtime } = draft;
  const aliveRef = useRef(true);
  useEffect(() => {
    aliveRef.current = true;
    return () => { aliveRef.current = false; };
  }, []);

  const globalMemMb = config?.default_memory_mb ?? prefs.defaultMemoryMb;
  const sliderMemMb = runtime.memory_mode === "global" && globalMemMb >= 512 ? globalMemMb : runtime.max_memory_mb;
  const memOpt = runtime.extra_jvm_args.includes("-XX:+UseG1GC");

  const { memory_mode: memoryMode, max_memory_mb: maxMemoryMb } = runtime;
  const modeLabels = { global: "跟随全局", auto: "自动配置", fixed: "手动" } as const;
  const memoryOutputs = {
    global: globalMemMb >= 512 ? `全局 ${formatMemory(globalMemMb)}` : "全局\u2009·\u2009自动",
    auto: "自动",
    fixed: formatMemory(maxMemoryMb),
  };
  const memoryHints = {
    global: globalMemMb >= 512
      ? `跟随全局\u2009·\u2009当前继承 ${formatMemory(globalMemMb)}（可在设置 → 存储通用统一调整）`
      : "跟随全局\u2009·\u2009当前继承自动按本机内存分配（可在设置 → 存储通用统一调整）",
    auto: "自动配置\u2009·\u2009按本机物理内存动态分配",
    fixed: "手动指定\u2009·\u2009拖动滑块设定堆内存上限",
  };

  const { defaultAccount } = resolveActiveAccount(accountList.accounts, accountList.default_account_id);
  const accounts = [
    { value: "", label: defaultAccount ? `跟随全局（${defaultAccount.username}）` : "跟随全局账号" },
    ...accountList.accounts.map((item) => ({
      value: item.id,
      label: `独立 · ${item.username}（${accountKindZh(item.kind)}）`,
    })),
  ];
  const accountId = draft.account.override_account_id;
  // 保留已移除账号的选项，避免编辑其他字段时悄悄改变版本绑定。
  if (accountId && !accounts.some((item) => item.value === accountId)) {
    accounts.push({ value: accountId, label: `账号已移除 · ${accountId}` });
  }

  function toggleMemOpt() {
    const rest = runtime.extra_jvm_args.filter((arg) => !G1GC_FLAGS.includes(arg as typeof G1GC_FLAGS[number]));
    patch({ runtime: { ...runtime, extra_jvm_args: memOpt ? rest : [...G1GC_FLAGS, ...rest] } });
  }

  function pickIcon(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    if (file.size > MAX_ICON_BYTES) {
      pushToast({ tone: "error", message: "版本图标文件请控制在 128 KiB 以内" });
      return;
    }
    const reader = new FileReader();
    reader.onload = () => {
      if (!aliveRef.current) return;
      const result = typeof reader.result === "string" ? reader.result : "";
      if (!result.startsWith("data:image/")) {
        pushToast({ tone: "error", message: "未能读取有效的图片图标文件" });
        return;
      }
      patch({ icon: result });
    };
    reader.onerror = () => {
      if (aliveRef.current) pushToast({ tone: "error", message: "读取本地图标文件失败" });
    };
    reader.readAsDataURL(file);
  }

  return (
    <div className="v-params-col">
      <div className="v-params-kicker">常用基础设置</div>
      <label className="settingrow"><div>版本名称<small>修改后首页与版本列表同步更新</small></div>
        <input className="v-input-sm" disabled={locked} value={draft.name}
          required onChange={(event) => patch({ name: event.target.value })} /></label>
      <div className="settingrow"><div>版本图标<small>显示在版本列表中，未设置时使用默认图标</small></div>
        <div className="v-icon-row">
          <VersionIcon instance={draft} size={36} />
          <label className="btn v-icon-pick"><input type="file" accept="image/png,image/webp,image/svg+xml,image/jpeg"
            hidden disabled={locked} onChange={pickIcon} />导入图标</label>
          {draft.icon && <button type="button" className="btn" disabled={locked}
            onClick={() => patch({ icon: "" })}>还原</button>}
        </div>
      </div>
      <div className="v-mem-row">
        <div className="v-mem-top">
          <div><label htmlFor="v-memory">分配内存大小</label>
            <small>{memoryHints[memoryMode]}</small>
          </div>
          <div className="v-mem-modes" role="group" aria-label="内存分配方式">
            {(["global", "auto", "fixed"] as const).map((mode) => <button type="button" key={mode} disabled={locked}
              aria-pressed={runtime.memory_mode === mode} className={runtime.memory_mode === mode ? "sel" : ""}
              onClick={() => patch({ runtime: { ...runtime, memory_mode: mode } })}>
              {modeLabels[mode]}
            </button>)}
          </div>
        </div>
        <div className="v-mem-slider">
          <input
            id="v-memory"
            type="range"
            min={Math.min(512, sliderMemMb)}
            max={Math.max(32768, sliderMemMb)}
            step={128}
            disabled={locked || memoryMode !== "fixed"}
            value={sliderMemMb}
            onChange={(event) => patch({ runtime: { ...runtime, max_memory_mb: Number(event.target.value) } })}
          />
          <output htmlFor="v-memory" id="v-ram-label" className="mono">
            {memoryOutputs[memoryMode]}
          </output>
        </div>
      </div>
      <div className="settingrow"><div>应用内存优化<small>{memOpt ? "已启用 G1GC 垃圾回收参数" : "仅使用基础堆内存参数"}</small></div>
        <button type="button" role="switch" className="toggle" aria-label="应用内存优化" aria-checked={memOpt}
          disabled={locked} onClick={toggleMemOpt}><span>ON</span><span>OFF</span></button>
      </div>
      <div className="settingrow v-row-last"><div><span>版本登录账号</span><small>可为当前版本单独指定登录账号</small></div>
        <SwSelect label="版本登录账号" disabled={locked} options={accounts} value={accountId} alignRight
          onChange={(override_account_id) => patch({ account: { override_account_id } })} />
      </div>
    </div>
  );
}
