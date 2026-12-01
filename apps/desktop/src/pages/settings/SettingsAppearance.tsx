/** 使用锁定稿的主题海报和切换器展示外观画风设置（无多余引导入口）。 */
import { memo, useMemo } from "react";
import type { UiSettings } from "@/api/types";
import { toDmcError } from "@/api/dmc";
import { themePrint } from "@/assets/themeEmblems";
import { THEMES, themeFamily, type ThemeFamily } from "@/assets/wallpapers";
import { useAppActions, useAppSelector } from "@/state/store";
import { isOled } from "@/state/types";

const familyKeys = Object.keys(THEMES) as ThemeFamily[];

function SettingsAppearance() {
  const ui = useAppSelector((s) => s.config?.ui);
  const { updateUi, pushToast } = useAppActions();
  const family = themeFamily(ui?.accent);
  const oled = isOled(ui?.theme);
  const prints = useMemo(() => familyKeys.map((key) => ({ __html: themePrint(key, oled) })), [oled]);
  const switches = [
    {
      label: "深色模式（OLED 纯黑）",
      desc: "切换浅色与纯黑背景",
      value: oled, patch: { theme: oled ? "light" : "oled" },
    },
    {
      label: "纸张纹理",
      desc: oled ? "深色模式下自动关闭" : "浅色背景显示细微纹理",
      value: ui?.paper_grain ?? true, patch: { paper_grain: !ui?.paper_grain },
    },
    {
      label: "状态颜文字",
      desc: "仅用于日常状态",
      value: ui?.fun_kaomoji ?? true, patch: { fun_kaomoji: !ui?.fun_kaomoji },
    },
    {
      label: "减少动效",
      desc: "关闭页面过渡与背景动画",
      value: ui?.reduce_motion ?? false, patch: { reduce_motion: !ui?.reduce_motion },
    },
  ];

  function update(patch: Partial<UiSettings>) {
    void updateUi(patch).catch((failure: unknown) => {
      pushToast({ tone: "error", message: "保存外观失败", error: toDmcError(failure) });
    });
  }

  return <>
    <div className="st-lead"><h2>主题风格</h2><span>{THEMES[family].name}{"\u2009·\u2009"}{oled ? "深色" : "浅色"}</span></div>
    <div className="st-options">
      {familyKeys.map((key, index) => (
        <button type="button" className="st-choice st-palette" key={key} disabled={!ui}
          onClick={() => update({ accent: key })} aria-pressed={key === family}>
          <span className="st-print-host" dangerouslySetInnerHTML={prints[index]} />
          <span className="palette-caption"><b>{THEMES[key].name}</b><small>{THEMES[key][oled ? "oled" : "paper"][2]}</small></span>
        </button>
      ))}
    </div>
    <div className="st-lead"><h2>界面细节</h2></div>
    <div className="st-third">
      {switches.map(({ label, desc, value, patch }) => (
        <div className="st-line" key={label}>
          <div><strong>{label}</strong><small>{desc}</small></div>
          <button type="button" role="switch" className="toggle" aria-label={label} aria-checked={value}
            disabled={!ui} onClick={() => update(patch)}><span>ON</span><span>OFF</span></button>
        </div>
      ))}
    </div>
  </>;
}

export default memo(SettingsAppearance);
