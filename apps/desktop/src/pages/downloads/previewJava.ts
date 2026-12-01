//! Apple Silicon 预览宿主的 Java 匹配与安装回执，与桌面端共享字段及可选值语义。
import { previewError } from "@/api/mockData";
import { mockJava } from "@/api/mockExtras";
import type { JavaRuntime } from "@/api/types";
import { expectedJavaMajor } from "./dlMeta";
import type { JavaMatch } from "./installPlan";

const components: Record<number, string> = {
  8: "jre-legacy", 16: "java-runtime-alpha", 17: "java-runtime-gamma",
  21: "java-runtime-delta", 25: "java-runtime-epsilon",
};

export function javaPlan(version: unknown): JavaMatch {
  const mc_version = String(version);
  const release = /^(\d+)\.(\d+)/.exec(mc_version);
  const weekly = /^(\d{2})w(\d{2})/.exec(mc_version);
  const requires_rosetta = release ? Number(release[1]) === 1 && Number(release[2]) < 19
    : !!weekly && Number(weekly[1] + weekly[2]) < 2211;
  const required_major = expectedJavaMajor(mc_version);
  const target_arch = requires_rosetta ? "x86_64" : "arm64";
  const component_name = required_major === 17 && requires_rosetta ? "java-runtime-beta" : components[required_major];
  const existing_match = mockJava.find((row) => row.major_version === required_major && row.arch === target_arch);
  return {
    mc_version, installed_count: mockJava.length,
    plan: {
      required_major, target_arch, requires_rosetta, component_name,
      ...(existing_match ? { existing_match } : { download_source: "mojang_runtime" }),
    },
    rosetta: { state: "installed", install_command: null },
  };
}

export function installJava(params: Record<string, unknown>) {
  const major_version = Number(params.major_version);
  const arch = params.arch ?? "arm64";
  if ((arch !== "arm64" && arch !== "x86_64") || !Number.isInteger(major_version) || major_version < 1 || major_version > 99) {
    throw previewError("INVALID_PARAMS", "无效的 Java 主版本或架构。");
  }
  const specified = params.component;
  if (specified != null && specified !== components[major_version] && !(specified === "java-runtime-beta" && major_version === 17)) {
    throw previewError("INVALID_PARAMS", "此 Java 组件与请求的主版本或平台不匹配。");
  }
  const component = String(specified ?? components[major_version] ?? `temurin-${major_version}`);
  const source = component.startsWith("temurin-") ? "adoptium_temurin" : "mojang_runtime";
  const install_dir = `<DataRoot>/pool/runtimes/${component.replace(/[^a-z0-9_-]/gi, "_")}-${arch}`;
  const runtime: JavaRuntime = {
    path: `${install_dir}/bin/java`, major_version, arch, full_version: `${major_version}.0.1`,
    vendor: source === "mojang_runtime" ? "Mojang" : "Eclipse Adoptium", managed_by_dmc: true,
  };
  if (!mockJava.some((item) => item.path === runtime.path)) mockJava.push(runtime);
  return { java_path: runtime.path, install_dir, major_version, arch, source, runtime };
}
