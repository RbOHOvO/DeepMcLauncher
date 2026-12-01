//! 浏览器预览的记忆读取、完整文档指纹校验与写入回执。
import { textDigest } from "@/utils/textDigest";
import { safePreviewText } from "@/api/mockRedaction";
import { previewError, previewInstance, previewProjectNote, saveSnapshot, setPreviewProjectNote } from "@/api/mockData";
import type { MemoryReceipt, MemorySnapshot } from "./sessionTypes";

const encoder = new TextEncoder();
const globalLimit = 16 * 1024;
const instanceLimit = 32 * 1024;
const globalKey = "dmc.preview.global_memory";

async function digest(raw: string | null) {
  if (raw === null) return null;
  return textDigest(raw);
}

function preview(raw: string | null, limit: number) {
  const text = safePreviewText(raw ?? "");
  const bytes = encoder.encode(text);
  const total = encoder.encode(raw ?? "").length;
  // stream 模式丢弃预览边缘不完整的 UTF-8 码点。
  const content = new TextDecoder().decode(bytes.subarray(0, limit), { stream: true });
  return {
    content, bytes: encoder.encode(content).length, total, truncated: Math.max(total, bytes.length) > limit,
    containsRedactions: /<REDACTED:|<USER_HOME>/i.test(text),
  };
}

type Params = Record<string, unknown>;
const requestedId = (p: Params) => typeof p.instance_id === "string" ? p.instance_id.trim() || null : null;

export async function getPreviewMemory(p: Params): Promise<MemorySnapshot> {
  const id = requestedId(p);
  if (id) previewInstance(id);
  const globalRaw = localStorage.getItem(globalKey);
  const instanceRaw = id ? previewProjectNote(id) : null;
  const global = preview(globalRaw, globalLimit);
  const instance = preview(instanceRaw, instanceLimit);
  const [global_sha256, instance_sha256] = await Promise.all([digest(globalRaw), digest(instanceRaw)]);
  return {
    global_memory: global.content, global_bytes: global.bytes, global_total_bytes: global.total,
    global_max_bytes: globalLimit, global_truncated: global.truncated, global_sha256,
    global_contains_redactions: global.containsRedactions,
    instance_id: id, instance_notes: id ? instance.content : null, instance_bytes: instance.bytes,
    instance_total_bytes: instance.total, instance_max_bytes: instanceLimit, instance_sha256,
    instance_truncated: instance.truncated, instance_contains_redactions: instance.containsRedactions,
  };
}

export async function setPreviewMemory(p: Params): Promise<MemoryReceipt> {
  const scope = p.scope;
  const id = requestedId(p);
  if ((scope !== "instance" && scope !== "global") || (scope === "instance" && !id)) {
    throw previewError("INVALID_PARAMS", "请选择有效的记忆保存位置。");
  }
  if (p.expected_absent && p.expected_sha256 != null) {
    throw previewError("INVALID_PARAMS", "不能同时要求文件不存在并指定文件指纹。");
  }
  const instance = scope === "instance" ? previewInstance(id) : null;
  const limit = instance ? instanceLimit : globalLimit;
  const readOriginal = () => instance ? previewProjectNote(instance.id) : localStorage.getItem(globalKey);
  const original = readOriginal();
  const before = preview(original, limit);
  const text = safePreviewText(String(p.content ?? "")).trim();
  const size = encoder.encode(text).length;
  if (size > limit) throw previewError("INVALID_PARAMS", "记忆内容超出字节上限。");
  const next = text ? text + (size < limit ? "\n" : "") : null;
  const [oldHash, sha256] = await Promise.all([digest(original), digest(next)]);
  const allowed = p.expected_sha256 != null ? oldHash === p.expected_sha256
    : p.expected_absent ? original === null : !before.truncated && !before.containsRedactions;
  if (!allowed || original !== readOriginal()) {
    throw previewError("CLONE_BASE_CONFLICT", "笔记原文已更改或预览受保护，请重新读取。");
  }
  const changed = original !== next;
  const beforeRev = instance?.mutation_rev;
  const snapshot = instance && changed ? saveSnapshot(instance, "ai.memory_set") : null;
  if (instance) setPreviewProjectNote(instance.id, next);
  else if (next === null) localStorage.removeItem(globalKey);
  else localStorage.setItem(globalKey, next);
  if (instance && changed) ++instance.mutation_rev;
  return {
    saved: true, scope, instance_id: id, bytes: encoder.encode(next ?? "").length, sha256,
    ...(instance && { before_rev: beforeRev, after_rev: instance.mutation_rev, snapshot_id: snapshot?.snapshot_id ?? null }),
  };
}
