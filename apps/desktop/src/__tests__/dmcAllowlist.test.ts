//! 通过实际外链和原生文件选择入口验证受信来源、路径与预览降级。
import { invoke } from "@tauri-apps/api/core";
import { afterEach, describe, expect, it, vi } from "vitest";
import { applyPickedDataRoot, openExternalUrl, pickHostPath } from "@/api/dmc";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

afterEach(() => {
  Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  vi.clearAllMocks();
  vi.restoreAllMocks();
});

describe("openExternalUrl", () => {
  it.each([
    "https://www.mcmod.cn/class/1.html",
    "https://modrinth.com/mod/sodium",
    "https://www.curseforge.com/minecraft/mc-mods/jei",
    "https://github.com/MyNameIsZRN/DeepMcLauncher/releases",
    "https://www.microsoft.com/link",
    "https://microsoft.com/devicelogin/",
    "https://login.live.com/oauth20_remoteconnect.srf?otc=example",
  ])("opens the trusted page %s in an isolated browser tab", async (url) => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    await openExternalUrl(url);
    expect(open).toHaveBeenCalledWith(url, "_blank", "noopener,noreferrer");
  });

  it.each([
    "http://modrinth.com/mod/example",
    "https://user:pass@modrinth.com/mod/example",
    "https://modrinth.com.example.invalid/mod/example",
    "https://modrinth.com:8443/mod/example",
    "https://github.com/MyNameIsZRN/DeepMcLauncher-fork",
    "https://modrinth.com/mod/../example",
    "https://modrinth.com/mod/%2e%2e/example",
    "https://login.live.com/oauth20_remoteconnect.srf/extra",
  ])("rejects %s before opening a window", async (url) => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    await expect(openExternalUrl(url)).rejects.toMatchObject({ code: "SANDBOX_VIOLATION", retryable: false });
    expect(open).not.toHaveBeenCalled();
  });

  it("accepts only the configured update feed's exact HTTPS origin", async () => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    const allowOrigin = "https://updates.example:8443";
    const url = allowOrigin + "/release.zip";
    await openExternalUrl(url, { allowOrigin });
    await expect(openExternalUrl("https://updates.example/release.zip", { allowOrigin }))
      .rejects.toMatchObject({ code: "SANDBOX_VIOLATION" });
    expect(open).toHaveBeenCalledTimes(1);
  });
});

describe("path selection", () => {
  it("leaves selection empty in preview and rejects native tickets", async () => {
    expect(await pickHostPath("directory")).toBeNull();
    await expect(applyPickedDataRoot("preview-ticket")).rejects.toMatchObject({ code: "SANDBOX_VIOLATION" });
    expect(invoke).not.toHaveBeenCalled();
  });

  it("forwards a native directory ticket and preserves cancellation", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", { configurable: true, value: {} });
    const picked = { path: "chosen-folder", ticket_id: "native-ticket" };
    vi.mocked(invoke).mockResolvedValueOnce(picked).mockResolvedValueOnce(null);
    expect(await pickHostPath("directory")).toEqual(picked);
    expect(await pickHostPath("crash_zip_save", "report.zip")).toBeNull();
    expect(invoke).toHaveBeenCalledWith("dmc_pick_path", { kind: "crash_zip_save", defaultName: "report.zip" });
  });
});
