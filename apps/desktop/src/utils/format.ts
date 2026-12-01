/** 全前端统一的字节容量、传输速率、GiB 与相对时间格式化工具。 */

const KIB = 1024;
const MIB = KIB * 1024;
const GIB = MIB * 1024;

export interface FormatBytesOptions {
  /** 为 true 时输出 KiB / MiB / GiB，否则输出 KB / MB / GB。 */
  iec?: boolean;
}

/** 将字节数格式化为易读容量文本（默认 B / KB / MB / GB，可选 IEC 单位）。 */
export function formatBytes(bytes: number, options?: FormatBytesOptions): string {
  const safe = Number.isFinite(bytes) && bytes > 0 ? bytes : 0;
  const iec = options?.iec === true;
  if (safe < KIB) return `${Math.round(safe)} B`;
  if (safe < MIB) return `${(safe / KIB).toFixed(1)} ${iec ? "KiB" : "KB"}`;
  if (safe < GIB) return `${(safe / MIB).toFixed(1)} ${iec ? "MiB" : "MB"}`;
  return `${(safe / GIB).toFixed(2)} ${iec ? "GiB" : "GB"}`;
}

/** 将每秒字节数格式化为下载/传输速率（非正值返回 zeroLabel）。 */
export function formatSpeed(bytesPerSec: number, zeroLabel = ""): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return zeroLabel;
  if (bytesPerSec < MIB) return `${(bytesPerSec / KIB).toFixed(0)} KB/s`;
  return `${(bytesPerSec / MIB).toFixed(2)} MB/s`;
}

export interface FormatGiBOptions {
  /** 是否附带 " GiB" 单位后缀，默认 true。 */
  unit?: boolean;
  /** 指定小数位数；省略时使用 zh-CN 千分位且最多 2 位小数。 */
  precision?: number;
}

/** [POLISH:P0-6] 统一内存格式化：≥ 1024 MB 固定显示一位小数 GB，否则显示整数 MB。 */
export function formatMemory(mb: number): string {
  const safe = Number.isFinite(mb) && mb > 0 ? Math.round(mb) : 0;
  return safe >= 1024 ? `${(safe / 1024).toFixed(1)} GB` : `${safe} MB`;
}

/** 将字节数格式化为 GiB 数值或带单位文本。 */
export function formatGiB(bytes: number, options?: FormatGiBOptions): string {
  const safe = Number.isFinite(bytes) && bytes > 0 ? bytes : 0;
  const value = safe / GIB;
  const num = options?.precision !== undefined
    ? value.toFixed(options.precision)
    : value.toLocaleString("zh-CN", { maximumFractionDigits: 2 });
  return options?.unit === false ? num : `${num} GiB`;
}

/** 将毫秒时间戳格式化为中文相对时间（compact 适合任务记录，calendar 适合会话时间）。 */
export function formatRelativeTime(tsMs: number, style: "compact" | "calendar" = "compact"): string {
  if (!Number.isFinite(tsMs) || tsMs <= 0) return style === "calendar" ? "—" : "刚刚";
  const diffSec = Math.max(0, Math.floor((Date.now() - tsMs) / 1000));
  if (diffSec < 60) return "刚刚";
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)} 分钟前`;
  if (style === "compact") return `${Math.floor(diffSec / 3600)} 小时前`;
  const date = new Date(tsMs);
  const now = new Date();
  const hhmm = date.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false });
  if (date.toDateString() === now.toDateString()) return `今天 ${hhmm}`;
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString()) return `昨天 ${hhmm}`;
  return `${date.getMonth() + 1}/${date.getDate()}`;
}
