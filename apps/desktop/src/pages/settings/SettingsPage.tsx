/** 承载七个锁定稿设置分区（外观画风至插件管理）与直达入口。 */
import { useEffect, useState, type JSX } from "react";
import SettingsAppearance from "@/components/SettingsAppearance";
import { useAppStore } from "@/state/store";
import { AccountSection } from "./AccountSection";
import { AiModelsSection } from "./AiModelsSection";
import { JavaSection } from "./JavaSection";
import { NetworkSection } from "./NetworkSection";
import { PluginsSection } from "./PluginsSection";
import { StorageSection } from "./StorageSection";
import "./settings.css";

const sections = ["外观画风", "账号管理", "存储通用", "Java 运行时", "下载网络", "助手模型", "插件管理"] as const;
type Section = typeof sections[number];

function consumeRequestedSection(): Section | null {
  try {
    const requested = sessionStorage.getItem("dmc.settings.section");
    if (!requested) return null;
    sessionStorage.removeItem("dmc.settings.section");
    if (requested === "ai") return "助手模型";
    if (requested === "account") return "账号管理";
    if (requested === "network") return "下载网络";
  } catch { /* 仍可从设置导轨切换。 */ }
  return null;
}

export default function SettingsPage(): JSX.Element {
  const { state } = useAppStore();
  const [section, setSection] = useState<Section>(() => consumeRequestedSection() ?? "外观画风");
  useEffect(() => {
    if (state.page !== "settings") return;
    const requested = consumeRequestedSection();
    if (requested) setSection(requested);
  }, [state.page]);
  return <div className="st-shell settings-workspace">
    <nav className="st-tabs" aria-label="设置分区">
      {sections.map((name) => <button type="button" key={name} aria-pressed={section === name}
        onClick={() => setSection(name)}>{name}</button>)}
    </nav>
    <div className="st-canvas" key={section} tabIndex={0} aria-label={section}>
      {section === "外观画风" && <SettingsAppearance />}
      {section === "账号管理" && <AccountSection />}
      {section === "存储通用" && <StorageSection />}
      {section === "Java 运行时" && <JavaSection />}
      {section === "下载网络" && <NetworkSection />}
      {section === "助手模型" && <AiModelsSection />}
      {section === "插件管理" && <PluginsSection />}
    </div>
    <footer className="st-footer mono"><span>设置保存在 config.toml，修改即时生效</span></footer>
  </div>;
}
