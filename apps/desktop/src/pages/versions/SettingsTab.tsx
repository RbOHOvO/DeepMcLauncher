/** 编辑版本配置（名称/图标/内存/账号/快捷目录/高级折叠项），严格对齐锁定稿控件与排版。 */
import { useState, type ChangeEvent } from "react";
import { dmcCall, openInstanceSubdir, toDmcError } from "@/api/dmc";
import type { InstanceRecord, InstanceSubdirKind } from "@/api/types";
import { accountKindZh, resolveActiveAccount } from "@/components/accountHelpers";
import { SwSelect } from "@/components/SwSelect";
import { useAppStore } from "@/state/store";
import { useOperation } from "./operations";
import SettingRuntime from "./SettingRuntime";
import { VersionIcon } from "./VersionIcon";

const DIR_TILES: readonly [InstanceSubdirKind, string, string][] = [
  ["mods", "模组", '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M2 2h7v7H2ZM11 2h7v7h-7ZM2 11h7v7H2ZM12.5 11H18v7h-5.5v-2H11v-3h1.5Z"/></svg>'],
  ["saves", "世界存档", '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M10 2 18 6 10 10 2 6ZM2 8.2 9.2 11.8V18L2 14.4ZM18 8.2V14.4L10.8 18V11.8Z"/></svg>'],
  ["screenshots", "游戏截图", '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" fill-rule="evenodd" d="M2 4h16v12H2ZM4 6v8h12V6Z"/><circle cx="7.2" cy="8.8" r="1.4" fill="currentColor"/><path fill="currentColor" d="M5.2 13.2 8.5 9.8 11 12.1 13.2 9.5 15 13.2Z"/></svg>'],
  ["shader_packs", "光影包", '<svg viewBox="0 0 20 20" aria-hidden="true"><circle cx="10" cy="10" r="3.6" fill="currentColor"/><path fill="currentColor" d="M9.1 1.5h1.8v3.2H9.1ZM9.1 15.3h1.8v3.2H9.1ZM1.5 9.1h3.2v1.8H1.5ZM15.3 9.1h3.2v1.8h-3.2ZM3.4 4.7l1.3-1.3 2.2 2.2-1.3 1.3ZM13.1 14.4l1.3-1.3 2.2 2.2-1.3 1.3ZM15.3 3.4l1.3 1.3-2.2 2.2-1.3-1.3ZM5.6 13.1l1.3 1.3-2.2 2.2-1.3-1.3Z"/></svg>'],
  ["resource_packs", "资源包", '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M2 2h7.2v7.2H2ZM10.8 2H18v7.2h-7.2ZM2 10.8h7.2V18H2Z"/><rect x="11.6" y="11.6" width="5.6" height="5.6" fill="none" stroke="currentColor" stroke-width="1.8"/></svg>'],
  ["logs", "运行日志", '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" fill-rule="evenodd" d="M2 3h16v14H2ZM4 5v10h12V5Z"/><path fill="currentColor" d="M6 7.5h8v1.6H6ZM6 10.5h6v1.6H6ZM6 13.3h4v1.4H6Z"/></svg>'],
  ["config", "配置文件", '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" d="M2 5.2h4.2V3.5h3.2v1.7H18v1.6H9.4v1.7H6.2V6.8H2ZM2 13.2h8.6v-1.7h3.2v1.7H18v1.6h-4.2v1.7h-3.2v-1.7H2Z"/></svg>'],
  ["crash_reports", "崩溃报告", '<svg viewBox="0 0 20 20" aria-hidden="true"><path fill="currentColor" fill-rule="evenodd" d="M10 2 18.5 17H1.5ZM10 5.4 4.4 15.2h11.2Z"/><path fill="currentColor" d="M9.1 8.5h1.8v3.6H9.1ZM9.1 13h1.8v1.6H9.1Z"/></svg>'],
];

const G1GC_FLAGS = ["-XX:+UseG1GC", "-XX:+UnlockExperimentalVMOptions"] as const;
const MAX_ICON_BYTES = 128 * 1024;

function patchFor(draft: InstanceRecord, saved: InstanceRecord) {
  const changed = <K extends keyof InstanceRecord>(key: K) =>
    JSON.stringify(draft[key]) !== JSON.stringify(saved[key]);
  return {
    instance_id: draft.id, mutation_rev: draft.mutation_rev,
    ...(changed("name") && { name: draft.name.trim() }),
    ...(changed("icon") && { icon: draft.icon }),
    ...(changed("group") && { group: draft.group }),
    ...(changed("starred") && { starred: draft.starred }),
    ...(changed("runtime") && { runtime: draft.runtime }),
    ...(changed("account") && { account: draft.account }),
    ...(changed("hooks") && { hooks: draft.hooks }),
  };
}

export default function SettingsTab({ instance }: { instance: InstanceRecord }) {
  const { state, refreshAll, pushToast } = useAppStore();
  const op = useOperation();
  const [edited, setEdited] = useState<InstanceRecord | null>(null);
  const [confirmedConfig, setConfirmedConfig] = useState<InstanceRecord | null>(null);
  const [confirmation, setConfirmation] = useState<{ token: string; params: ReturnType<typeof patchFor> } | null>(null);
  const [script, setScript] = useState("");
  const [advOpen, setAdvOpen] = useState(false);

  const saved = confirmedConfig && confirmedConfig.mutation_rev > instance.mutation_rev ? confirmedConfig : instance;
  const draft = edited ?? saved;
  const { runtime } = draft;
  const validSize = (value: number) => Number.isInteger(value) && value > 0 && value <= 4294967295;
  const changes = patchFor(draft, saved);
  const masked = /<USER_HOME>|<REDACTED:/.test(JSON.stringify(changes));
  const valid = !masked && !!draft.name.trim() && (runtime.java_mode === "auto" || !!runtime.java_path.trim())
    && validSize(runtime.window_width) && validSize(runtime.window_height);
  const locked = !!op.busy || !!confirmation;
  const dirty = Object.keys(changes).length > 2;
  const conflict = draft.mutation_rev !== saved.mutation_rev;
  const memOpt = runtime.extra_jvm_args.includes("-XX:+UseG1GC");

  const { defaultAccount } = resolveActiveAccount(state.accounts.accounts, state.accounts.default_account_id);
  const accounts = [
    { value: "", label: defaultAccount ? `跟随全局（${defaultAccount.username}）` : "跟随全局账号" },
    ...state.accounts.accounts.map((item) => ({ value: item.id, label: `独立 · ${item.username}（${accountKindZh(item.kind)}）` })),
  ];
  const accountId = draft.account.override_account_id;
  if (accountId && !accounts.some((item) => item.value === accountId)) {
    accounts.push({ value: accountId, label: `账号已移除 · ${accountId}` });
  }

  function patch(change: Partial<InstanceRecord>) {
    setEdited({ ...draft, ...change });
    setScript("");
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
      if (typeof reader.result === "string") patch({ icon: reader.result });
    };
    reader.readAsDataURL(file);
  }

  function save() {
    const params = confirmation?.params ?? changes;
    const token = confirmation?.token;
    setConfirmation(null);
    void op.run("正在保存版本设置…", async () => {
      try {
        const updated = await dmcCall<InstanceRecord>("instance.update", params, token);
        setConfirmedConfig(updated);
        setEdited(null);
        setScript("");
        pushToast({ message: "版本设置已保存", tone: "success" });
        await refreshAll();
      } catch (failure) {
        const error = toDmcError(failure);
        const challenge = error.code === "CONFIRMATION_REQUIRED" && error.hint?.match(/confirm_token=([0-9a-f]{32})\b/i);
        if (challenge) { setConfirmation({ token: challenge[1], params }); return; }
        if (error.code === "CLONE_BASE_CONFLICT") await refreshAll();
        throw failure;
      }
    });
  }

  function open(kind: InstanceSubdirKind) {
    void op.run("正在打开文件夹…", async () => { await openInstanceSubdir(instance.id, kind); });
  }

  const advSummary = [
    draft.group || "默认分组",
    draft.starred ? "已收藏" : null,
    runtime.quick_play_server ? `直连 ${runtime.quick_play_server}` : "未设直连服",
    draft.hooks.pre_launch || draft.hooks.post_exit ? "Hooks 已配置" : "Hooks 未配置",
  ].filter(Boolean).join(" · ");

  return <>
    <div className="section-bar">
      <div><h3>版本设置</h3>
        <span className="micro">修改后点击右侧「保存设置」生效</span></div>
      <div className="tools">
        {(dirty || conflict) && <button type="button" className="btn" disabled={locked} onClick={() => setEdited(null)}>舍弃修改</button>}
        <button type="button" className={`btn${dirty && valid ? " pri" : ""}`} disabled={!dirty || !valid || locked || conflict}
          onClick={save}>保存设置</button>
      </div>
    </div>
    {op.busy && <div className="notice" role="status">{op.busy}</div>}
    {op.error && <div className="notice bad" role="alert">{op.error}</div>}
    {masked && <p className="notice amber">当前修改的配置段含脱敏占位符，请重新填写完整路径或参数后保存。</p>}
    {conflict && <div className="notice amber">版本配置已更新，舍弃修改后可载入最新修订。</div>}
    {confirmation && <section className="notice amber" aria-label="启动钩子确认">
      <div><b>确认修改启动钩子</b><p>这些命令会在本机运行。</p>
        <p className="mono">启动前 · {confirmation.params.hooks?.pre_launch || "无"}</p>
        <p className="mono">退出后 · {confirmation.params.hooks?.post_exit || "无"}</p></div>
      <div className="tools"><button type="button" className="btn" onClick={() => setConfirmation(null)}>返回编辑</button>
        <button type="button" className="btn danger" disabled={!!op.busy || conflict} onClick={save}>确认并保存</button></div>
    </section>}
    <div className="scroll">
      <div className="v-params-grid">
        <div className="v-params-col">
          <div className="v-params-kicker">常用基础设置</div>
          <label className="settingrow"><div>版本名称<small>修改后首页大字与版本列表同步更新</small></div>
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
                <small>{runtime.memory_mode === "auto" ? "自动配置 · 按本机物理内存动态分配" : "手动指定 · 拖动滑块设定堆内存上限"}</small></div>
              <div className="v-mem-modes" role="group" aria-label="内存分配方式">
                {(["auto", "fixed"] as const).map((mode) => <button type="button" key={mode} disabled={locked}
                  aria-pressed={runtime.memory_mode === mode} className={runtime.memory_mode === mode ? "sel" : ""}
                  onClick={() => patch({ runtime: { ...runtime, memory_mode: mode } })}>{mode === "auto" ? "自动配置" : "手动"}</button>)}
              </div>
            </div>
            <div className="v-mem-slider"><input id="v-memory" type="range" min={Math.min(512, runtime.max_memory_mb)}
              max={Math.max(32768, runtime.max_memory_mb)} step={128} disabled={locked || runtime.memory_mode === "auto"}
              value={runtime.max_memory_mb} onChange={(event) => patch({ runtime: { ...runtime, max_memory_mb: Number(event.target.value) } })} />
              <output htmlFor="v-memory" id="v-ram-label" className="mono">{runtime.memory_mode === "auto" ? "自动" : `${(runtime.max_memory_mb / 1024).toFixed(1)} GB`}</output>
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
        <div className="v-params-col">
          <div className="v-params-kicker">快捷打开文件夹与日常维护</div>
          <div className="v-dir-block">
            <div className="bar"><span>快捷打开文件夹</span><small className="micro">当前版本目录</small></div>
            <div className="v-dir-grid">
              {DIR_TILES.map(([kind, label, svg]) => <button type="button" className="v-dir-tile" key={kind}
                disabled={locked} onClick={() => open(kind)}>
                <span dangerouslySetInnerHTML={{ __html: svg }} /><span>{label}</span>
              </button>)}
            </div>
          </div>
          <div className="settingrow"><div>启动脚本<small>生成当前版本的命令行预览</small></div>
            <button type="button" className="btn" disabled={locked || dirty} title={dirty ? "保存设置后可预览" : undefined}
              onClick={() => void op.run("正在生成启动脚本…", async () => {
                const result = await dmcCall<{ script: string }>("mc.export_script", { instance_id: instance.id });
                setScript(result.script);
              })}>预览启动脚本</button>
          </div>
          <div className="settingrow v-row-last"><div>删除此版本<small>移除该版本目录与配置（需二次确认）</small></div>
            <button type="button" className="btn danger" disabled={locked} onClick={() => void op.run("等待桌面 L3 审批…", async () => {
              await dmcCall("instance.delete", { instance_id: instance.id });
              pushToast({ message: `已删除版本「${instance.name}」`, tone: "success" });
              await refreshAll();
            })}>删除此版本</button>
          </div>
        </div>
      </div>
      {script && <section><div className="section-bar"><h3>启动脚本预览</h3><button type="button" className="btn"
        onClick={() => setScript("")}>收起</button></div><pre className="codebox">{script}</pre></section>}
      <div className="v-fold-wrap">
        <SettingRuntime runtime={runtime} mcVersion={instance.game.mc_version} disabled={locked}
          patch={(change) => patch({ runtime: { ...runtime, ...change } })} />
        <div className={`v-fold${advOpen ? " open" : ""}`}>
          <button type="button" className="v-fold-head" aria-expanded={advOpen} onClick={() => setAdvOpen(!advOpen)}>
            <span className="v-fold-title">
              <svg className="v-fold-chev" viewBox="0 0 10 10" aria-hidden="true"><path fill="currentColor" d="M2 1 8 5 2 9Z" /></svg>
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
                  onChange={(event) => patch({ runtime: { ...runtime, extra_jvm_args: event.target.value ? event.target.value.split("\n") : [] } })} />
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
      </div>
    </div>
  </>;
}
