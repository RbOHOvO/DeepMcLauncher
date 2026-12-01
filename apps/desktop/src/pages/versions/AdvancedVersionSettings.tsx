/** 展示低频启动字段；折叠时仍从真实草稿生成摘要，便于保存前核对分组、直连服和钩子。 */
import { useState } from "react";
import type { InstanceRecord } from "@/api/types";

interface DraftFields {
  draft: InstanceRecord;
  locked: boolean;
  patch: (change: Partial<InstanceRecord>) => void;
}

export function AdvancedVersionSettings({ draft, locked, patch }: DraftFields) {
  const [advOpen, setAdvOpen] = useState(false);
  const { runtime } = draft;
  const advSummary = [
    draft.group || "默认分组",
    draft.starred ? "已收藏" : null,
    runtime.quick_play_server ? `直连 ${runtime.quick_play_server}` : "未设直连服",
    draft.hooks.pre_launch || draft.hooks.post_exit ? "Hooks 已配置" : "Hooks 未配置",
  ].filter(Boolean).join(" · ");

  return (
    <div className={`v-fold${advOpen ? " open" : ""}`}>
      <button type="button" className="v-fold-head" aria-expanded={advOpen} onClick={() => setAdvOpen(!advOpen)}>
        <span className="v-fold-title">
          <svg className="v-fold-chev" viewBox="0 0 10 10" aria-hidden="true">
            <path fill="currentColor" d="M2 1 8 5 2 9Z" />
          </svg>
          高级启动参数、联机直连与分组
        </span>
        <span className="v-fold-summary">{advSummary}</span>
      </button>
      {advOpen && <div className="v-fold-body"><div className="v-params-grid">
        <div className="v-params-col">
          <label className="settingrow"><div>版本分组<small>用于版本列表归类与检索</small></div>
            <input className="v-input-sm" disabled={locked} value={draft.group} placeholder="默认分组"
              onChange={(event) => patch({ group: event.target.value })} /></label>
          <div className="settingrow"><div>收藏置顶<small>收藏后排在版本列表最上方</small></div>
            <button type="button" role="switch" className="toggle" aria-label="收藏此版本" aria-checked={draft.starred}
              disabled={locked} onClick={() => patch({ starred: !draft.starred })}><span>ON</span><span>OFF</span></button>
          </div>
          <label className="settingrow v-row-last"><div>自动加入服务器<small>填写 IP[:端口] 后进游戏自动直连</small></div>
            <input className="v-input-sm" disabled={locked} value={runtime.quick_play_server} placeholder="可留空"
              onChange={(event) => patch({ runtime: { ...runtime, quick_play_server: event.target.value } })} /></label>
        </div>
        <div className="v-params-col">
          <div className="v-jvm-row">
            <label htmlFor="v-extra-jvm">额外 JVM 参数<small>每行一个参数</small></label>
            <textarea id="v-extra-jvm" className="codebox" rows={2} disabled={locked}
              value={runtime.extra_jvm_args.join("\n")}
              onChange={(event) => {
                const args = event.target.value ? event.target.value.split("\n") : [];
                patch({ runtime: { ...runtime, extra_jvm_args: args } });
              }}
            />
          </div>
          <div className="v-hook-grid">
            {(["pre_launch", "post_exit"] as const).map((key) => <label key={key}>
              <span>{key === "pre_launch" ? "启动前钩子" : "退出后钩子"}</span>
              <input disabled={locked} value={draft.hooks[key]} placeholder="可留空"
                onChange={(event) => patch({ hooks: { ...draft.hooks, [key]: event.target.value } })} />
            </label>)}
          </div>
        </div>
      </div></div>}
    </div>
  );
}
