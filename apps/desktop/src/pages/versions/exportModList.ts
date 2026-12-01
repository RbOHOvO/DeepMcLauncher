/** 将当前版本的已安装模组格式化为可分享的 Markdown 清单表格。 */
import type { InstanceRecord } from "@/api/types";
import type { InstalledMod } from "./modFiles";
import { shortVersion } from "./ModListParts";

function escapeCell(raw: string): string {
  return raw.replace(/\|/g, "\\|").replace(/[\r\n]+/g, " ").trim();
}

export function formatModListMarkdown(instance: InstanceRecord, mods: InstalledMod[]): string {
  const loaderLabel = instance.game.loader === "vanilla"
    ? "Vanilla"
    : `${instance.game.loader.toUpperCase()} ${instance.game.loader_version}`.trim();
  const enabledCount = mods.filter((item) => item.enabled).length;
  const header = [
    `# ${instance.name} 模组清单`,
    "",
    `> Minecraft ${instance.game.mc_version} · ${loaderLabel} · 共 ${mods.length} 个模组（已启用 ${enabledCount} 个）`,
    "",
    "| 模组名称 | 文件名 | 版本 | 状态 | 链接 |",
    "| :--- | :--- | :--- | :--- | :--- |",
  ];
  const rows = mods.map((item) => {
    const baseFile = item.file_name.replace(/\.disabled$/i, "");
    const title = escapeCell(item.display_name || baseFile.replace(/\.jar$/i, ""));
    const ver = item.version ? `v${escapeCell(shortVersion(item.version))}` : "—";
    const status = item.enabled ? "启用" : "禁用";
    const links: string[] = [];
    if (item.mcmod_url) links.push(`[MC百科](${item.mcmod_url})`);
    if (item.modrinth_url) links.push(`[Modrinth](${item.modrinth_url})`);
    const linkCell = links.length ? links.join(" · ") : "—";
    return `| ${title} | \`${escapeCell(baseFile)}\` | ${ver} | ${status} | ${linkCell} |`;
  });
  return [...header, ...rows].join("\n");
}
