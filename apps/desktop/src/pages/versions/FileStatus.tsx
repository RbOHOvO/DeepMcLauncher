/** 文件面板共用的进度反馈与容量格式。 */
export function FileStatus({ busy, error }: { busy?: string; error?: string }) {
  if (error) return <div className="notice bad" role="alert">{error}</div>;
  if (busy) return <p className="micro" role="status">{busy}</p>;
  return null;
}

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 ** 2) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 ** 3) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
}

export const approvalLabel = "等待桌面 L3 审批…";
