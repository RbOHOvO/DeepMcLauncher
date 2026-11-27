/** 创建 React 根节点并挂载桌面全局状态与应用壳层。 */
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import { AppProvider } from "./state/store";
import "./styles/index.css";

const root = document.getElementById("root");
if (!root) throw new Error("桌面前端缺少根节点。");

createRoot(root).render(<StrictMode><AppProvider><App /></AppProvider></StrictMode>);
