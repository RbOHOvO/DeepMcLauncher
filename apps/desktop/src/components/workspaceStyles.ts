/** 并行加载工作区组件与样式，按固定顺序插入样式以保持层叠优先级。 */
import picker from "@/pages/assistant/model-picker.css?url";
import brief from "@/pages/assistant/instance-brief.css?url";
import plugins from "@/pages/assistant/tools/plugins.css?url";
import assistant from "@/pages/assistant/assistant.css?url";
import settings from "@/pages/settings/settings.css?url";
import downloads from "@/pages/downloads/downloads.css?url";
import preflight from "@/pages/versions/preflight.css?url";
import versions from "@/pages/versions/versions.css?url";

const styles = {
  assistant: [picker, brief, assistant],
  tools: [plugins],
  settings: [settings],
  downloads: [downloads],
  preflight: [preflight],
  versions: [versions],
};
// Match the static build's cascade, independent of which panel was visited first.
const order = [picker, brief, plugins, assistant, settings, downloads, preflight, versions];
const pending = new Map<string, Promise<void>>();

function loadStyle(href: string) {
  const cached = pending.get(href);
  if (cached) return cached;
  const ready = new Promise<void>((resolve, reject) => {
    const link = document.createElement("link");
    const index = order.indexOf(href);
    link.rel = "stylesheet";
    link.href = href;
    link.dataset.workspaceStyle = String(index);
    link.onload = () => resolve();
    link.onerror = () => {
      pending.delete(href);
      link.remove();
      reject(new Error("工作区样式加载失败。"));
    };
    const next = Array.from(document.head.querySelectorAll<HTMLElement>('style, link[rel="stylesheet"]'))
      .find((sheet) => sheet.dataset.workspaceStyle === undefined || Number(sheet.dataset.workspaceStyle) > index);
    document.head.insertBefore(link, next ?? null);
  });
  pending.set(href, ready);
  return ready;
}

export async function loadWithStyles<T>(page: keyof typeof styles, load: () => Promise<T>): Promise<T> {
  const [module] = await Promise.all([load(), Promise.all(styles[page].map(loadStyle))]);
  return module;
}
