//! Verify that cold and concurrent route loads preserve the original stylesheet cascade.
import { expect, it, vi } from "vitest";
import { loadWithStyles } from "@/components/workspaceStyles";

// Vitest stubs CSS module exports. Give the tested URLs distinct asset identities.
vi.mock("@/pages/assistant/model-picker.css?url", () => ({ default: "/picker.css" }));
vi.mock("@/pages/assistant/instance-brief.css?url", () => ({ default: "/brief.css" }));
vi.mock("@/pages/assistant/tools/plugins.css?url", () => ({ default: "/tools.css" }));
vi.mock("@/pages/assistant/assistant.css?url", () => ({ default: "/assistant.css" }));
vi.mock("@/pages/versions/versions.css?url", () => ({ default: "/versions.css" }));

it("waits for route CSS, shares concurrent loads, and preserves shell precedence", async () => {
  const shell = document.createElement("style");
  document.head.append(shell);
  const commit = vi.fn();
  const open = (page: Parameters<typeof loadWithStyles>[0]) => loadWithStyles(page, async () => page).then(commit);
  try {
    const loads = [open("versions"), open("tools"), open("assistant"), open("assistant")];
    const styles = [...document.head.querySelectorAll<HTMLLinkElement>("link[data-workspace-style]")];
    expect(styles).toHaveLength(5);
    expect(styles.map((link) => link.getAttribute("href"))).toEqual([
      "/picker.css", "/brief.css", "/tools.css", "/assistant.css", "/versions.css",
    ]);
    expect(styles.at(-1)?.nextElementSibling).toBe(shell);
    await Promise.resolve();
    expect(commit).toHaveBeenCalledTimes(0);
    for (const link of styles) link.dispatchEvent(new Event("load"));
    await Promise.all(loads);
    expect(commit).toHaveBeenCalledTimes(4);
    await open("assistant");
    expect(document.head.querySelectorAll("link[data-workspace-style]")).toHaveLength(5);
  } finally {
    shell.remove();
    document.head.querySelectorAll("link[data-workspace-style]").forEach((link) => link.remove());
  }
});
