/** 六种锁定主题的元数据、家族选择和原始壁纸。 */
import cobalt from "./cobalt";
import emerald from "./emerald";
import purple from "./purple";
import vermilion from "./vermilion";
import ochre from "./ochre";
import nailong from "./nailong";

export const THEMES = {
  cobalt:    { name:'钴蓝 · 深蓝领航', short:'钴蓝', motif:'深蓝领航', paper:['#F8F9FA','#151413','#0C4BD6'], oled:['#000000','#EFECE6','#2E5BFF'] },
  emerald:   { name:'翠绿 · 苦力怕',   short:'翠绿', motif:'苦力怕',   paper:['#F5FAF7','#141715','#0B7245'], oled:['#000000','#ECEFE9','#16B364'] },
  purple:    { name:'暗紫 · 潜影贝',   short:'暗紫', motif:'潜影贝',   paper:['#F8F6FC','#151318','#6D28D9'], oled:['#000000','#EFEBF5','#A855F7'] },
  vermilion: { name:'朱红 · 下界之门', short:'朱红', motif:'下界之门', paper:['#FCF5F4','#151413','#CC331A'], oled:['#000000','#F0ECE6','#E53E22'] },
  ochre:     { name:'赭金 · 烈焰人',   short:'赭金', motif:'烈焰人',   paper:['#FAF7EE','#171411','#9E5400'], oled:['#000000','#F2EDE5','#E5931A'] },
  nailong:   { name:'奶黄 · 奶龙',     short:'奶黄', motif:'奶龙',     paper:['#FBF7EE','#161411','#E69A00'], oled:['#000000','#F5EFE2','#F5AE18'] }
} as const;

export type ThemeFamily = keyof typeof THEMES;

export const HERO_WALLPAPERS: Record<ThemeFamily, string> = { cobalt, emerald, purple, vermilion, ochre, nailong };

export function themeFamily(accent?: string): ThemeFamily {
  return accent && Object.hasOwn(THEMES, accent) ? accent as ThemeFamily : "cobalt";
}
