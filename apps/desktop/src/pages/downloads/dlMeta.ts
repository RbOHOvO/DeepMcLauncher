//! 下载分区入口、游戏核心和模组加载器元数据。
import type { LoaderKind } from "@/api/types";
import type { Category } from "./navigation";
import type { CompanionSlug } from "./Tiles";

export type DownloadTab = "core" | Category | "import";
export type CoreFilter = "release" | "snapshot" | "old" | "april";

export const DOWNLOAD_TABS: readonly { id: DownloadTab; label: string; icon: string }[] = [
  {
    id: "core", label: "游戏核心",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M8 1 15 4.5 8 8 1 4.5ZM1 6.2 7.2 9.3V15L1 11.9ZM15 6.2V11.9L8.8 15V9.3Z"/></svg>',
  },
  {
    id: "mod", label: "模组",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M1 1h6v6H1ZM9 1h6v6H9ZM1 9h6v6H1ZM10.5 9H15v6h-4.5v-1.8H9V10.8h1.5Z"/></svg>',
  },
  {
    id: "shader", label: "光影包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="3.4" fill="currentColor"/><path fill="currentColor" d="M7.1 0h1.8v3H7.1ZM7.1 13h1.8v3H7.1ZM0 7.1h3v1.8H0ZM13 7.1h3v1.8h-3ZM2.1 3.4l1.3-1.3 2.1 2.1-1.3 1.3ZM10.5 11.8l1.3-1.3 2.1 2.1-1.3 1.3ZM12.6 2.1l1.3 1.3-2.1 2.1-1.3-1.3ZM4.2 10.5l1.3 1.3-2.1 2.1-1.3-1.3Z"/></svg>',
  },
  {
    id: "resourcepack", label: "资源包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M1 1h6.2v6.2H1ZM8.8 1H15v6.2H8.8ZM1 8.8h6.2V15H1Z"/><rect x="9.6" y="9.6" width="4.6" height="4.6" fill="none" stroke="currentColor" stroke-width="1.6"/></svg>',
  },
  {
    id: "datapack", label: "数据包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M2 2h12v12H2V2Zm1.7 1.7v8.6h8.6V3.7H3.7ZM6.8 5.4 4.7 8l2.1 2.6-1.1.9L3.1 8l2.6-3.5 1.1.9Zm2.4 0 1.1-.9L12.9 8l-2.6 3.5-1.1-.9L11.3 8 9.2 5.4Z"/></svg>',
  },
  {
    id: "modpack", label: "整合包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M1 2h14v3H1ZM2 6.5h12V15H2Zm3.5 2.5v1.8h5V9Z"/></svg>',
  },
  {
    id: "import", label: "导入整合包",
    icon: '<svg class="tab-ico" viewBox="0 0 16 16" aria-hidden="true"><path fill="currentColor" d="M6.5 1h3v5.5h2.8L8 11.2 3.7 6.5h2.8ZM1 11h2.2v2.8h9.6V11H15v5H1Z"/></svg>',
  },
];

export const CORE_FILTERS: readonly { id: CoreFilter; label: string }[] = [
  { id: "release", label: "正式版" },
  { id: "snapshot", label: "快照版" },
  { id: "old", label: "远古版" },
  { id: "april", label: "愚人节版" },
];

export const CORE_NOTES: Record<string, string> = {
  "26.1": "2026 最新正式版 · 需 Java 25",
  "1.21.5": "春日跃动 · 1.21 最新更新",
  "1.21.4": "苍白之园 · 1.21 稳定版",
  "1.21.1": "模组与整合包最全 · 推荐",
  "1.20.6": "1.20 收官版 · 升级至 Java 21",
  "1.20.4": "轻量插件服与光影常用版本",
  "1.20.1": "大型整合包常用版本 · 模组丰富",
  "1.19.4": "荒野更新收官 · 老牌服务器常用",
  "1.18.2": "洞穴与崖壁 · 地形大改经典版",
  "1.16.5": "下界更新经典 · 怀旧科技整合包",
  "1.12.2": "经典大型科技与魔法模组版本",
  "1.8.9": "老牌 PVP 与小游戏服务器常用",
  "b1.7.3": "早期 Beta 经典怀旧版",
  "25w14craftmine": "2025 愚人节 · 合成世界特别版",
  "24w14potato": "2024 愚人节 · 毒马铃薯维度",
  "23w13a_or_b": "2023 愚人节 · 全民投票规则版",
  "20w14infinite": "2020 愚人节 · 无限随机维度书",
};

export interface CompanionOption {
  name: string;
  slug: CompanionSlug;
  desc: string;
  requires?: CompanionSlug;
}

export interface LoaderMeta {
  id: LoaderKind;
  label: string;
  desc: string;
  companions: readonly CompanionOption[];
}

export const LOADER_LIST: readonly LoaderMeta[] = [
  {
    id: "fabric", label: "Fabric", desc: "轻量流畅 · 新版主流",
    companions: [
      { name: "Fabric API", slug: "fabric-api", desc: "必装前置" },
      { name: "Sodium", slug: "sodium", desc: "优化帧率" },
      { name: "Iris", slug: "iris", desc: "支持光影", requires: "sodium" },
    ],
  },
  {
    id: "neoforge", label: "NeoForge", desc: "新版大型模组常用",
    companions: [
      { name: "Sodium", slug: "sodium", desc: "优化帧率" },
      { name: "Iris", slug: "iris", desc: "支持光影", requires: "sodium" },
    ],
  },
  {
    id: "forge", label: "Forge", desc: "老牌经典整合包",
    companions: [
      { name: "Embeddium", slug: "embeddium", desc: "优化帧率" },
      { name: "Oculus", slug: "oculus", desc: "支持光影", requires: "embeddium" },
    ],
  },
  {
    id: "quilt", label: "Quilt", desc: "兼容部分 Fabric 模组",
    companions: [
      { name: "QSL", slug: "qsl", desc: "标准前置" },
      { name: "Sodium", slug: "sodium", desc: "优化帧率" },
      { name: "Iris", slug: "iris", desc: "支持光影", requires: "sodium" },
    ],
  },
  { id: "vanilla", label: "仅原版", desc: "不装加载器", companions: [] },
];

export function classifyCore(id: string, type: string): CoreFilter {
  if (/craftmine|potato|infinite|or_b|3d_shareware|15w14a|1\.rv-pre1/i.test(id)) return "april";
  if (type.startsWith("old_")) return "old";
  if (type === "snapshot") return "snapshot";
  return "release";
}

export { expectedJavaMajor } from "./expectedJavaMajor";
