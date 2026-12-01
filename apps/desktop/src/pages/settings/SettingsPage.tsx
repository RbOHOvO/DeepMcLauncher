//! 承载七个锁定稿设置分区（外观画风至插件管理）与直达入口。
import { preloadOnIntent } from "@/components/preloadable";
import { AccountSection, AiModelsSection, JavaSection, NetworkSection, PluginsSection, StorageSection } from "./chunks";
import { memo, startTransition, Suspense, useLayoutEffect, useState, type JSX } from "react";
import SettingsAppearance from "./SettingsAppearance";
import { useAppSelector } from "@/state/store";

const sections = {
  外观画风: { Component: SettingsAppearance, preload: undefined },
  账号管理: AccountSection,
  存储通用: StorageSection,
  "Java 运行时": JavaSection,
  下载网络: NetworkSection,
  助手模型: AiModelsSection,
  插件管理: PluginsSection,
};
type Section = keyof typeof sections;
const sectionNames = Object.keys(sections) as Section[];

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

function SettingsPage(): JSX.Element {
  const active = useAppSelector((s) => s.page === "settings");
  const [section, setSection] = useState<Section>("外观画风");
  // 常驻保活已访问过的设置分区，切签不再卸载重建 DOM，避免标题、磁盘容量与缓存读数闪烁。
  const [visited, setVisited] = useState<Section[]>(() => [section]);
  function openSection(next: Section) {
    startTransition(() => {
      setSection(next);
      setVisited((prev) => (prev.includes(next) ? prev : [...prev, next]));
    });
  }
  useLayoutEffect(() => {
    if (!active) return;
    const requested = consumeRequestedSection();
    if (requested) openSection(requested);
  }, [active]);
  return <div className="st-shell settings-workspace">
    <nav className="st-tabs" aria-label="设置分区">
      {sectionNames.map((name) => <button type="button" key={name} aria-pressed={section === name}
        {...preloadOnIntent(sections[name].preload)} onClick={() => openSection(name)}>{name}</button>)}
    </nav>
    <Suspense fallback={null}>
      {visited.map((item) => {
        const Panel = sections[item].Component;
        return (
          <div
            className="st-canvas"
            key={item}
            tabIndex={section === item ? 0 : -1}
            aria-label={item}
            hidden={section !== item}
            aria-hidden={section !== item}
            inert={section !== item}
          >
            <Panel />
          </div>
        );
      })}
    </Suspense>
    <footer className="st-footer mono"><span>设置保存在 config.toml，修改即时生效</span></footer>
  </div>;
}

export default memo(SettingsPage);
