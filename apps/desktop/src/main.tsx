/**
 * 创建 React 根节点并挂载桌面全局状态与应用壳层。
 * Copyright (C) 2026 RbOH_OvO. Licensed under GPL-3.0-only with Section 7
 * Additional Terms (see `LICENSE` and `ADDITIONAL_TERMS.md`).
 */
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { AppProvider } from "./state/store";
import { installGlobalImeGuard } from "./utils/ime";
import "./styles/index.css";

installGlobalImeGuard();

// 启动时并行预解码全部 5 个本地内嵌 .woff2 字重，消除首次切入子页时的懒加载字形闪烁。
if (typeof document !== "undefined" && "fonts" in document) {
  const faces = [
    '700 16px "Barlow Condensed"',
    '800 16px "Barlow Condensed"',
    '700 16px "IBM Plex Sans"',
    '500 16px "IBM Plex Mono"',
    '600 16px "IBM Plex Mono"',
  ];
  for (const face of faces) {
    void document.fonts.load(face, "0A").catch(() => undefined);
  }
}

const root = document.getElementById("root");
if (!root) throw new Error("桌面前端缺少根节点。");

createRoot(root).render(<StrictMode><AppProvider><App /></AppProvider></StrictMode>);
