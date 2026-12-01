/** 统一解释模组和其他内容的安装回执，供市场抽屉决定提示、跳转和刷新时机。 */
import { safeMarketDownloadUrl } from "@/api/marketDownloadUrl";
import type { MarketInstallReceipt } from "@/api/types";

type InstallOutcome =
  | { kind: "manual"; downloadUrl?: string }
  | { kind: "partial"; skipped: number }
  | { kind: "complete" };

export function installOutcome(receipt: MarketInstallReceipt, releasePageUrl?: string): InstallOutcome {
  // 手动下载分支没有写入文件，即使回执同时带有版本 ID 或跳过数量也不能标为安装完成。
  if (receipt.requires_manual_download === true || receipt.installed === false) {
    const downloadUrl = safeMarketDownloadUrl(receipt.external_download_url) ?? safeMarketDownloadUrl(releasePageUrl);
    return { kind: "manual", downloadUrl };
  }
  const skipped = receipt.skipped_curseforge_files ?? 0;
  return skipped > 0 ? { kind: "partial", skipped } : { kind: "complete" };
}
