//! Exercise snapshot sharing, virtual row identity and filtered reads at ring capacity.
import { expect, it } from "vitest";
import { appendLogLines, EMPTY_LOG, selectLogView, type LogLevel } from "@/state/logWindow";
import { createLiveStreamsHub } from "@/state/liveStreams";
import { MAX_LOG_LINES } from "@/state/types";

it("retains sealed pages and stable viewport keys when a full window advances one line", () => {
  const input = Array.from({ length: MAX_LOG_LINES }, (_, i) => `INFO message ${i}`);
  const before = appendLogLines(EMPTY_LOG, input);
  const after = appendLogLines(before, ["WARN new"]);
  expect(after.pages).toHaveLength(before.pages.length);
  for (let p = 0; p < before.pages.length - 1; p++) expect(after.pages[p]).toBe(before.pages[p]);
  const previousRows = selectLogView(before, "INFO").rows(100, 120);
  expect(selectLogView(after, "INFO").rows(99, 119)).toEqual(previousRows);
  expect(selectLogView(before, "ALL").rows(0, 1)[0].text).toBe(input[0]);
  expect(selectLogView(after, "WARN").rows(0, 1)).toEqual([{ id: MAX_LOG_LINES, text: "WARN new" }]);
  expect(appendLogLines(after, [])).toBe(after);
});

it("agrees with a flat reference across partial pages, wraparound, and oversized batches", () => {
  let current = EMPTY_LOG;
  let total = 0;
  let expected: { id: number; text: string }[] = [];
  const levels = ["INFO", "warn", "ERROR", "debug"];
  for (const size of [1, 127, 128, 999, 4088, 0, 200, 4999, 5000, 10001, 1, 199]) {
    const batch = Array.from({ length: size }, (_, i) => `[${levels[(i + total) % levels.length]}] repeat`);
    current = appendLogLines(current, batch);
    expected = expected.concat(batch.map((text, i) => ({ id: total + i, text }))).slice(-MAX_LOG_LINES);
    total += size;
    for (const level of ["ALL", "INFO", "WARN", "ERROR"] as const satisfies readonly LogLevel[]) {
      const reference = level === "ALL" ? expected : expected.filter(({ text }) => text.toUpperCase().includes(level));
      const view = selectLogView(current, level);
      expect(view.length).toBe(reference.length);
      expect(view.rows(0, view.length)).toEqual(reference);
      expect(view.rows(13, 29)).toEqual(reference.slice(13, 29));
    }
  }
});

it("notifies a viewport only when its run receives a new batch or is evicted", () => {
  const hub = createLiveStreamsHub();
  const updates: string[] = [];
  hub.subscribeLogs("a", () => updates.push("a"));
  hub.subscribeLogs("b", () => updates.push("b"));
  for (const run_id of ["a", "a", "b", "c", "d", "e", "f", "g", "h", "i"]) {
    hub.applyLogs({ run_id, lines: ["tick"], seq: 1, dropped_frames: 0 }, []);
  }
  expect(updates).toEqual(["a", "b", "a"]);
});
