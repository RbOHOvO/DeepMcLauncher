/** 校验交给 system.open_url 的市场下载页，桌面端打开前仍由 Rust 再次校验。 */
export function safeMarketDownloadUrl(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const url = value.trim();
  // 出版方可能使用外部网盘。按下载命令约束协议和凭据，拒绝会被 URL 解析器折叠的危险字符。
  if (!/^https:\/\//i.test(url) || /[\s\p{Cc}\\]/u.test(url)) return undefined;
  if (new TextEncoder().encode(url).length > 2048) return undefined;
  try {
    const parsed = new URL(url);
    if (parsed.hostname && !parsed.username && !parsed.password) return parsed.href;
  } catch {
    // 无效元数据不应阻止玩家使用另一个有效的发布页。
  }
  return undefined;
}
