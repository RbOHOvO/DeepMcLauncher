//! 安装单只有在核心、Java、Rosetta 和全部伴生模组就绪后才可启动。
import { describe, expect, it } from "vitest";
import type { JavaRuntime } from "@/api/types";
import { completion, setMatchedJava, type InstallPlan, type JavaMatch } from "@/pages/downloads/installPlan";

const runtime: JavaRuntime = {
  path: "runtime/bin/java", major_version: 21, arch: "arm64",
  full_version: "21.0.2", vendor: "Mojang", managed_by_dmc: true,
};

function match(overrides: Partial<JavaMatch["plan"]> = {}): JavaMatch {
  return {
    mc_version: "1.21.4", installed_count: 1, rosetta: { state: "not_applicable", install_command: null },
    plan: { required_major: 21, target_arch: "arm64", requires_rosetta: false, existing_match: runtime, ...overrides },
  };
}

function completedCore(): InstallPlan {
  return {
    instanceId: "fabric-demo", versionName: "测试版本", mcVersion: "1.21.4",
    loader: "fabric", loaderVersion: "0.16.10", coreStatus: "done", coreDownloadedFiles: 5,
    javaPlan: null, javaStatus: null, companions: [],
  };
}

describe("安装单的启动条件", () => {
  it("核心安装完成后仍须取得有效 Java 匹配；重新检测失败会撤销就绪状态", () => {
    const plan = completedCore();
    expect(completion(plan)).toBe("partial");
    setMatchedJava(plan, match());
    expect(plan.javaStatus).toBe("ready");
    expect(completion(plan)).toBe("ready");
    setMatchedJava(plan, null, "检测失败");
    expect(plan.javaStatus).toBeNull();
    expect(plan.javaError).toBe("检测失败");
    expect(completion(plan)).toBe("partial");
  });

  it.each(["pending", "cancelled", "error"] as const)("核心为 %s 时，即使 Java 就绪也不能启动", (coreStatus) => {
    const plan = completedCore();
    plan.coreStatus = coreStatus;
    setMatchedJava(plan, match());
    expect(completion(plan)).toBe("partial");
  });

  it.each([
    ["没有匹配项", undefined],
    ["主版本不匹配", { ...runtime, major_version: 17 }],
    ["同主版本但架构不匹配", { ...runtime, arch: "x86_64" }],
  ] as const)("%s 时标为 missing_java", (_scenario, existing_match) => {
    const plan = completedCore();
    setMatchedJava(plan, match({ existing_match }));
    expect(plan.javaStatus).toBe("missing_java");
    expect(completion(plan)).toBe("partial");
  });

  it("Rosetta 安装后重新匹配，才放行需要转译的 x86_64 运行时", () => {
    const plan = completedCore();
    const intel = match({ requires_rosetta: true, target_arch: "x86_64", existing_match: { ...runtime, arch: "x86_64" } });
    setMatchedJava(plan, { ...intel, rosetta: { state: "missing", install_command: null } });
    expect(plan.javaStatus).toBe("missing_rosetta");
    expect(completion(plan)).toBe("partial");
    setMatchedJava(plan, { ...intel, rosetta: { state: "installed", install_command: null } });
    expect(plan.javaStatus).toBe("ready");
    expect(completion(plan)).toBe("ready");
  });

  it.each(["pending", "error", "cancelled", "unavailable"] as const)("伴生模组为 %s，须补装后才可启动", (status) => {
    const plan = completedCore();
    setMatchedJava(plan, match());
    plan.companions = [
      { slug: "fabric-api", name: "Fabric API", status: "installed" },
      { slug: "sodium", name: "Sodium", status },
    ];
    expect(completion(plan)).toBe("partial");
    plan.companions[1].status = "installed";
    expect(completion(plan)).toBe("ready");
  });
});
