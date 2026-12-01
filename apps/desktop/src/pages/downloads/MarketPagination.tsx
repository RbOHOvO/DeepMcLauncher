/** 市场页码与翻页提示，服务端的可达结果数同时约束页码、预取与手动跳页。 */
export const PAGE_SIZE = 20;

export function marketPageCount(totalHits: number, reachableTotal?: number): number {
  // 老版本的响应和本地缓存只有总命中数，单源搜索也可能超过双源上限。
  const accessible = Math.min(totalHits, reachableTotal ?? totalHits);
  return Math.max(1, Math.ceil(accessible / PAGE_SIZE));
}

function buildPageSlots(page: number, total: number): (number | "…")[] {
  if (total <= 7) return Array.from({ length: total }, (_, i) => i + 1);
  const visible = new Set([1, total, page - 1, page, page + 1]);
  if (page <= 3) [2, 3, 4].forEach((n) => visible.add(n));
  if (page >= total - 2) [total - 1, total - 2, total - 3].forEach((n) => visible.add(n));
  const pages = Array.from(visible).filter((n) => n >= 1 && n <= total).sort((a, b) => a - b);
  const slots: (number | "…")[] = [];
  for (const [i, n] of pages.entries()) {
    if (i > 0 && n - pages[i - 1] > 1) slots.push("…");
    slots.push(n);
  }
  return slots;
}

interface Props {
  page: number;
  totalHits: number;
  reachableTotal?: number;
  totalPages: number;
  loading: boolean;
  onSelect: (page: number) => void;
}

export function MarketPagination({ page, totalHits, reachableTotal, totalPages, loading, onSelect }: Props) {
  const limited = reachableTotal !== undefined && totalHits > reachableTotal;
  return <div className="dl-pager" aria-label="分页导航">
    <span className="micro">
      共 {totalHits.toLocaleString("zh-CN")} 项 · 第 {page} / {totalPages} 页
      {limited && <><br />当前可翻阅前 {reachableTotal.toLocaleString("zh-CN")} 项，建议添加关键词或筛选缩小范围。</>}
    </span>
    <div className="dl-pager-controls">
      <button type="button" className="dl-page-btn" disabled={page <= 1 || loading}
        onClick={() => onSelect(page - 1)}>上一页</button>
      {buildPageSlots(page, totalPages).map((slot, index) => slot === "…"
        ? <span key={`ellipsis-${index}`} className="dl-page-ellipsis" aria-hidden="true">…</span>
        : <button key={slot} type="button" className={`dl-page-btn num${slot === page ? " sel" : ""}`}
          aria-current={slot === page ? "page" : undefined} disabled={loading}
          onClick={() => onSelect(slot)}>{slot}</button>)}
      <button type="button" className="dl-page-btn" disabled={page >= totalPages || loading}
        onClick={() => onSelect(page + 1)}>下一页</button>
    </div>
  </div>;
}
