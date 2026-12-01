/** 文件面板共用的进度反馈与容量格式。 */
import { formatBytes } from "@/utils/format";

export function FileStatus({ busy, error }: { busy?: string; error?: string }) {
  if (error) return <div className="notice bad" role="alert">{error}</div>;
  if (busy) return <p className="micro" role="status">{busy}</p>;
  return null;
}

export function formatSize(bytes: number): string {
  return formatBytes(bytes, { iec: true });
}

export const approvalLabel = "等待桌面 L3 审批…";
