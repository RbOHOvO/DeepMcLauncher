//! 检查预览模式中的完整指纹、受保护预览和可恢复的笔记快照。
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { dmcCall } from "@/api/dmc";
import type { MemoryReceipt, MemorySnapshot } from "@/pages/assistant/sessionTypes";

const path = ".dmc/PROJECT.md";

beforeEach(async () => {
  const { webcrypto } = await vi.importActual<{ webcrypto: Crypto }>("node:crypto");
  vi.stubGlobal("crypto", webcrypto);
});
afterEach(() => { localStorage.clear(); vi.unstubAllGlobals(); });

it("reports actual byte counts and raw hashes while masking and truncating both previews", async () => {
  const id = "04";
  const note = "记".repeat(12000) + " Bearer fixture-token";
  const global = "偏好".repeat(3000) + " <USER_HOME>";
  localStorage.setItem(`dmc.preview.inst_notes:${id}`, note);
  localStorage.setItem("dmc.preview.global_memory", global);
  const res = await dmcCall<MemorySnapshot>("ai.memory_get", { instance_id: id });
  expect(res).toMatchObject({
    instance_total_bytes: new TextEncoder().encode(note).length, instance_truncated: true,
    instance_sha256: "26a12905dff298b1c3307808cee74cb302d9469d78b499fff81864ed49d7ca53", instance_contains_redactions: true,
    global_total_bytes: new TextEncoder().encode(global).length, global_truncated: true,
    global_sha256: "72c061b1366a8b8c27666f2a34e710fb0ea529f758897704a17c9590790458d0", global_contains_redactions: true,
  });
  expect(res.instance_bytes).toBeLessThanOrEqual(32768);
  expect(res.global_bytes).toBeLessThanOrEqual(16384);
  const params = { instance_id: id, rel_path: path, max_bytes: 65536 };
  const visible = await dmcCall<string>("workspace.read", params);
  expect(visible).not.toContain("fixture-token");
  expect(visible).toContain("<REDACTED:token>");
  expect(await dmcCall("workspace.search", { ...params, query: "fixture-token" })).toEqual([]);
});

it("returns a recoverable note receipt and guards rollback against intervening workspace edits", async () => {
  const id = "03";
  const params = { scope: "instance", instance_id: id };
  const workspace = { instance_id: id, rel_path: path };
  const first = await dmcCall<MemoryReceipt>("ai.memory_set", { ...params, content: "old", expected_absent: true });
  expect(first.sha256).toBe("01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee");
  await expect(dmcCall("ai.memory_set", { ...params, content: "stale", expected_absent: true }))
    .rejects.toMatchObject({ code: "CLONE_BASE_CONFLICT" });
  const second = await dmcCall<MemoryReceipt>("ai.memory_set", { ...params, content: "new", expected_sha256: first.sha256 });
  expect(second).toMatchObject({ before_rev: first.after_rev, snapshot_id: expect.any(String), sha256: "7aa7a5359173d05b63cfd682e3c38487f3cb4f7f1d60659fe59fab1505977d4c" });
  expect(second.after_rev).toBe(second.before_rev! + 1);
  const rollback = { instance_id: id, snapshot_id: second.snapshot_id, expected_rev: second.after_rev };
  await dmcCall("snapshot.rollback", rollback);
  expect(await dmcCall("workspace.read", workspace)).toBe("old\n");

  const third = await dmcCall<MemoryReceipt>("ai.memory_set", { ...params, content: "again", expected_sha256: first.sha256 });
  await dmcCall("workspace.write", { ...workspace, text: "Bearer workspace-fixture" });
  await expect(dmcCall("snapshot.rollback", { ...rollback, snapshot_id: third.snapshot_id, expected_rev: third.after_rev }))
    .rejects.toMatchObject({ code: "CLONE_BASE_CONFLICT" });
  expect(localStorage.getItem(`dmc.preview.inst_notes:${id}`)).toBe("<REDACTED:token>");
  expect(await dmcCall("workspace.read", workspace)).toBe("<REDACTED:token>");
});
