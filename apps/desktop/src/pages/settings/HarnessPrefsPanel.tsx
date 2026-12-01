//! 助手工作台精简偏好：默认权限模式、发送快捷键与思考过程折叠。
import { SwSelect } from "@/components/SwSelect";
import type { HarnessMode } from "@/pages/assistant/sessionTypes";
import {
  resetWorkbenchPrefs, updateLauncherPrefs, useLauncherPrefs, type SendKeyMode,
} from "@/state/launcherPrefs";

const MODE_OPTIONS: { value: HarnessMode; label: string }[] = [
  { value: "default", label: "标准审批" },
  { value: "plan", label: "规划只读" },
  { value: "auto_edit", label: "自动写入" },
];
const SEND_KEY_OPTIONS: { value: SendKeyMode; label: string }[] = [
  { value: "enter", label: "Enter 发送" },
  { value: "mod_enter", label: "⌘/Ctrl+Enter 发送" },
];

export function HarnessPrefsPanel() {
  const prefs = useLauncherPrefs();

  return <section className="st-section-gap">
    <div className="st-lead">
      <h2>工作台偏好</h2>
      <button type="button" className="btn" onClick={resetWorkbenchPrefs}>恢复默认</button>
    </div>
    <div className="st-line">
      <div><strong>默认权限模式</strong><small>打开助手时默认使用的审批级别</small></div>
      <SwSelect label="默认权限模式" value={prefs.defaultMode} variant="inline" alignRight
        options={MODE_OPTIONS} onChange={(defaultMode) => updateLauncherPrefs({ defaultMode })} />
    </div>
    <div className="st-line">
      <div><strong>发送快捷键</strong><small>输入消息时的发送方式</small></div>
      <SwSelect label="发送快捷键" value={prefs.sendKey} variant="inline" alignRight
        options={SEND_KEY_OPTIONS} onChange={(sendKey) => updateLauncherPrefs({ sendKey })} />
    </div>
    <div className="st-line">
      <div><strong>默认展开思考与工具</strong><small>关闭时思考与工具过程默认折叠</small></div>
      <button type="button" role="switch" className="toggle" aria-label="默认展开思考与工具"
        aria-checked={prefs.expandThinking}
        onClick={() => updateLauncherPrefs({ expandThinking: !prefs.expandThinking })}>
        <span>ON</span><span>OFF</span>
      </button>
    </div>
  </section>;
}
