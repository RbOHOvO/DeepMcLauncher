//! Persisted catalog entries and live queries must agree on canonical parameter ordering.
import { expect, it } from "vitest";
import { cmdKey } from "@/state/dataCache";

it("preserves existing cache keys for flat and nested parameters", () => {
  expect(cmdKey("list", {})).toBe("list:");
  expect(cmdKey("list", { unused: undefined })).toBe("list:{}");
  expect(cmdKey("list", { z: null, id: 'a"b', unused: undefined })).toBe('list:{"id":"a\\"b","z":null}');
  expect(cmdKey("list", { z: false, 10: 1, 2: 2 })).toBe('list:{"2":2,"10":1,"z":false}');
  expect(cmdKey("list", { z: [{ b: 1, a: true }], a: 0 })).toBe('list:{"a":0,"z":[{"a":true,"b":1}]}');
});
