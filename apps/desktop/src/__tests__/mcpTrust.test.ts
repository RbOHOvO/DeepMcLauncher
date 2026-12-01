/** 验证已保存服务和未保存草稿在真正启动本地进程前给出相同的操作说明。 */
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { McpPluginsTab } from "@/pages/assistant/tools/McpPluginsTab";
import { McpEditorForm, mcpEditorFromServer } from "@/pages/assistant/tools/McpEditorForm";
import type { McpServerView, McpTransport } from "@/pages/assistant/pluginTypes";

const transports: McpTransport[] = [
  { kind: "stdio", command: "example", args: [], env_keys: [] },
  { kind: "http", url: "https://example.org/mcp", header_keys: [] },
];

it.each(transports)("在 $kind 列表与编辑表单标明检测动作及只读边界", (transport) => {
  const server: McpServerView = {
    id: "demo", name: "测试服务", description: "", transport, updated_at: 1,
    enabled: true, read_only: true, discovered_tools: [], secret_keys: [], has_secrets: false,
    last_error: null, last_status: null, last_tested_at: null,
  };
  const list = renderToStaticMarkup(createElement(McpPluginsTab, { servers: [server], onToast: () => {} }));
  const form = renderToStaticMarkup(createElement(McpEditorForm, {
    initial: mcpEditorFromServer(server), onSaved: () => {}, onCancel: () => {},
  }));
  expect(list).toContain("新会话或分叉会话");
  expect(list).toContain("立即阻断当前会话");
  for (const html of [form, list]) {
    const host = document.createElement("div");
    host.innerHTML = html;
    const buttons = [...host.querySelectorAll("button")].map((button) => button.textContent);
    expect(buttons).toContain(transport.kind === "stdio" ? "启动本地程序并检测" : "测试连接");
    expect(host.textContent).toContain("工具自报的只读标记");
    if (transport.kind === "stdio") expect(host.textContent).toContain("不受启动器文件沙箱限制");
  }
});
