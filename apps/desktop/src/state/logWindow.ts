//! Immutable log snapshots share full pages between batches and index only the visible rows.
import { MAX_LOG_LINES } from "./types";

const PAGE_SIZE = 128;

export interface LogWindow {
  readonly pages: readonly (readonly string[])[];
  readonly head: number;
  readonly firstId: number;
  readonly length: number;
}

export const EMPTY_LOG: LogWindow = { pages: [], head: 0, firstId: 0, length: 0 };

export function appendLogLines(previous: LogWindow, batch: readonly string[]): LogWindow {
  if (!batch.length) return previous;
  const length = Math.min(MAX_LOG_LINES, previous.length + batch.length);
  const dropped = previous.length + batch.length - length;
  const firstId = previous.firstId + dropped;
  const replace = batch.length >= MAX_LOG_LINES;
  const skip = replace ? 0 : previous.head + dropped;
  const pages = replace ? [] : previous.pages.slice(Math.floor(skip / PAGE_SIZE));
  let offset = replace ? batch.length - length : 0;
  const tail = pages.at(-1);
  if (tail && tail.length < PAGE_SIZE) {
    const take = Math.min(PAGE_SIZE - tail.length, batch.length);
    pages[pages.length - 1] = tail.concat(batch.slice(0, take));
    offset += take;
  }
  while (offset < batch.length) {
    pages.push(batch.slice(offset, offset + PAGE_SIZE));
    offset += PAGE_SIZE;
  }
  return { pages, head: skip % PAGE_SIZE, length, firstId };
}

/** Disk and live frames overlap at the point the disk snapshot was taken. */
export function mergeLogHistory(saved: LogWindow, live: LogWindow): LogWindow {
  if (!live.length) return saved;
  if (!saved.length || live.length >= MAX_LOG_LINES) return live;
  const tail = live.pages.flat().slice(live.head);
  const prefix = new Array<number>(tail.length).fill(0);
  for (let i = 1, length = 0; i < tail.length; i++) {
    while (length && tail[i] !== tail[length]) length = prefix[length - 1];
    if (tail[i] === tail[length]) length++;
    prefix[i] = length;
  }

  // Follow the longest live prefix matching the end of the disk snapshot.
  // A complete match means the disk read was ahead of live delivery.
  let overlap = 0;
  for (const [index, page] of saved.pages.entries()) {
    for (let i = index === 0 ? saved.head : 0; i < page.length; i++) {
      while (overlap && page[i] !== tail[overlap]) overlap = prefix[overlap - 1];
      if (page[i] === tail[overlap]) overlap++;
      if (overlap === tail.length) return saved;
    }
  }
  return appendLogLines(saved, tail.slice(overlap));
}

export type LogLevel = "ALL" | "INFO" | "WARN" | "ERROR";
type FilteredLevel = Exclude<LogLevel, "ALL">;
const patterns = { INFO: /\bINFO\b/i, WARN: /\bWARN\b/i, ERROR: /\bERROR\b/i };
const levelIndex = new WeakMap<readonly string[], Partial<Record<FilteredLevel, number[]>>>();

function matchingOffsets(page: readonly string[], level: FilteredLevel): number[] {
  const index = levelIndex.get(page) ?? {};
  const cached = index[level];
  if (cached) return cached;
  const matches: number[] = [];
  page.forEach((line, i) => { if (patterns[level].test(line)) matches.push(i); });
  index[level] = matches;
  levelIndex.set(page, index);
  return matches;
}

interface LogRow { id: number; text: string }
export interface LogView {
  readonly length: number;
  rows: (start: number, end: number) => LogRow[];
}

export function selectLogView(log: LogWindow, level: LogLevel): LogView {
  if (level === "ALL") return {
    length: log.length,
    rows(start, end) {
      const rows: LogRow[] = [];
      for (let i = start; i < Math.min(end, log.length); i++) {
        const offset = log.head + i;
        rows.push({ id: log.firstId + i, text: log.pages[Math.floor(offset / PAGE_SIZE)][offset % PAGE_SIZE] });
      }
      return rows;
    },
  };

  let length = 0;
  const spans = log.pages.map((page, pageIndex) => {
    const matches = matchingOffsets(page, level);
    let skip = 0;
    if (pageIndex === 0) while (skip < matches.length && matches[skip] < log.head) skip++;
    const start = length;
    length += matches.length - skip;
    return { page, matches, skip, start, end: length };
  });
  return {
    length,
    rows(start, end) {
      const rows: LogRow[] = [];
      for (const [i, span] of spans.entries()) {
        if (span.start >= end) break;
        for (let j = Math.max(start, span.start); j < Math.min(end, span.end); j++) {
          const offset = span.matches[span.skip + j - span.start];
          rows.push({ id: log.firstId - log.head + i * PAGE_SIZE + offset, text: span.page[offset] });
        }
      }
      return rows;
    },
  };
}
