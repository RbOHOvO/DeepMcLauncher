/** 固定的文件夹和维护图标；保留原始矢量坐标，在模块加载时构造一次供多次渲染复用。 */
import type { ReactNode } from "react";
import type { InstanceSubdirKind } from "@/api/types";

export const DIR_TILES: readonly [InstanceSubdirKind, string, ReactNode][] = [
  [
    "mods", "模组",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" d="M2 2h7v7H2ZM11 2h7v7h-7ZM2 11h7v7H2ZM12.5 11H18v7h-5.5v-2H11v-3h1.5Z" />
    </svg>,
  ],
  [
    "saves", "世界存档",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" d="M10 2 18 6 10 10 2 6ZM2 8.2 9.2 11.8V18L2 14.4ZM18 8.2V14.4L10.8 18V11.8Z" />
    </svg>,
  ],
  [
    "screenshots", "游戏截图",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" fillRule="evenodd" d="M2 4h16v12H2ZM4 6v8h12V6Z" />
      <circle cx="7.2" cy="8.8" r="1.4" fill="currentColor" />
      <path fill="currentColor" d="M5.2 13.2 8.5 9.8 11 12.1 13.2 9.5 15 13.2Z" />
    </svg>,
  ],
  [
    "shader_packs", "光影包",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <circle cx="10" cy="10" r="3.6" fill="currentColor" />
      <path fill="currentColor"
        d="M9.1 1.5h1.8v3.2H9.1ZM9.1 15.3h1.8v3.2H9.1ZM1.5 9.1h3.2v1.8H1.5ZM15.3 9.1h3.2v1.8
           h-3.2ZM3.4 4.7l1.3-1.3 2.2 2.2-1.3 1.3ZM13.1 14.4l1.3-1.3 2.2 2.2-1.3 1.3ZM15.3 3.4
           l1.3 1.3-2.2 2.2-1.3-1.3ZM5.6 13.1l1.3 1.3-2.2 2.2-1.3-1.3Z"
      />
    </svg>,
  ],
  [
    "resource_packs", "资源包",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" d="M2 2h7.2v7.2H2ZM10.8 2H18v7.2h-7.2ZM2 10.8h7.2V18H2Z" />
      <rect x="11.6" y="11.6" width="5.6" height="5.6" fill="none" stroke="currentColor" strokeWidth="1.8" />
    </svg>,
  ],
  [
    "logs", "运行日志",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" fillRule="evenodd" d="M2 3h16v14H2ZM4 5v10h12V5Z" />
      <path fill="currentColor" d="M6 7.5h8v1.6H6ZM6 10.5h6v1.6H6ZM6 13.3h4v1.4H6Z" />
    </svg>,
  ],
  [
    "config", "配置文件",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor"
        d="M2 5.2h4.2V3.5h3.2v1.7H18v1.6H9.4v1.7H6.2V6.8H2ZM2 13.2h8.6v-1.7h3.2v1.7H18v1.6h-4.2
           v1.7h-3.2v-1.7H2Z"
      />
    </svg>,
  ],
  [
    "crash_reports", "崩溃报告",
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" fillRule="evenodd" d="M10 2 18.5 17H1.5ZM10 5.4 4.4 15.2h11.2Z" />
      <path fill="currentColor" d="M9.1 8.5h1.8v3.6H9.1ZM9.1 13h1.8v1.6H9.1Z" />
    </svg>,
  ],
];

export const MAINTENANCE_ICONS = {
  export: (
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor"
        d="M9.1 2h1.8v8.4l2.7-2.6 1.3 1.3L10 14 5.1 9.1l1.3-1.3 2.7 2.6ZM3 14.5h14V18H3Zm1.8 1.7
           h10.4v-0.1H4.8Z"
      />
    </svg>
  ),
  repair: (
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" fillRule="evenodd"
        d="M10 1.8 17.5 4.8v5.1c0 4.2-3.1 7.4-7.5 8.6-4.4-1.2-7.5-4.4-7.5-8.6V4.8Zm0 2L4.3 6.1
           v3.8c0 3.2 2.3 5.7 5.7 6.7 3.4-1 5.7-3.5 5.7-6.7V6.1Z"
      />
      <path fill="currentColor" d="m8.8 12.7-2.5-2.5 1.3-1.3 1.2 1.2 3.4-3.4 1.3 1.3Z" />
    </svg>
  ),
  shortcut: (
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor"
        d="M3 3h6.5v1.8H4.8v10.4h10.4v-4.7H17V17H3Zm8.2 0H17v5.8h-1.8V6.1
           l-5.7 5.7-1.3-1.3 5.7-5.7h-2.7Z"
      />
    </svg>
  ),
  script: (
    <svg viewBox="0 0 20 20" aria-hidden="true">
      <path fill="currentColor" fillRule="evenodd" d="M2 3h16v14H2Zm1.8 1.8v10.4h12.4V4.8Z" />
      <path fill="currentColor" d="m5.5 7.4 3.2 2.6-3.2 2.6 1.1 1.3 4.8-3.9-4.8-3.9Zm5.5 4.4h3.5v1.6H11Z" />
    </svg>
  ),
};
